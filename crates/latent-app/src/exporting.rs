//! Full-resolution export: JPEG and TIFF with an embedded output profile and preserved
//! source metadata (unless the user explicitly opts out).
//!
//! Spec section 2: "Export a full-resolution JPEG and TIFF locally, with an embedded output
//! profile (sRGB default)."
//! Spec section 7: "EXIF/IPTC/GPS/copyright and XMP sidecar compatibility; preserve source
//! metadata unless user opts out."

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use latent_color::display::DisplayPrecision;
use latent_color::ExportProfile;
use latent_core::error::{Error, Result};
use latent_core::PhotoId;
use latent_edit::EditParams;
use latent_meta::{
    build_export_payloads, read_photo_metadata, ExportMetadataOptions, PhotoMetadata,
};
use latent_render::export::{export_image_with_metadata, ExportFormat};
use latent_render::{decode_to_working_space, DecodeOptions};

use crate::Library;

const EXPORT_SOFTWARE: &str = concat!("Latent ", env!("CARGO_PKG_VERSION"));

/// What an export produced, for the UI and for logs.
#[derive(Clone, Debug, PartialEq)]
pub struct ExportReport {
    /// Where the file was written.
    pub path: PathBuf,
    /// Bytes written.
    pub bytes: u64,
    /// Container and settings, in words.
    pub format: String,
    /// Pixel dimensions of the exported image, after any crop.
    pub width: u32,
    /// Pixel dimensions of the exported image, after any crop.
    pub height: u32,
    /// The edit state that was applied.
    pub edits: EditParams,
    /// Description of the profile embedded in the file.
    pub embedded_profile: String,
    /// Output profile that was rendered against and embedded.
    pub export_profile: ExportProfile,
    /// Precision the display transform ran at.
    pub precision: &'static str,
    /// Which metadata categories were embedded or stripped.
    pub metadata_policy: String,
}

impl ExportReport {
    /// One-line summary for the status bar.
    pub fn summary(&self) -> String {
        format!(
            "{}x{} {} -> {} ({} bytes, {}, embedded {}, {})",
            self.width,
            self.height,
            self.format,
            self.path.display(),
            self.bytes,
            self.precision,
            self.embedded_profile,
            self.metadata_policy,
        )
    }
}

impl Library {
    /// Export a catalogued photo at full resolution with its stored edits applied and all
    /// source/catalog metadata preserved (the default policy per spec §7).
    pub fn export_photo(
        &self,
        photo_id: &PhotoId,
        dest: &Path,
        format: ExportFormat,
    ) -> Result<ExportReport> {
        self.export_photo_with_profile(
            photo_id,
            dest,
            format,
            ExportProfile::Srgb,
            ExportMetadataOptions::default(),
        )
    }

    /// Export a catalogued photo with explicit metadata preservation / opt-out options.
    pub fn export_photo_with_options(
        &self,
        photo_id: &PhotoId,
        dest: &Path,
        format: ExportFormat,
        metadata_options: ExportMetadataOptions,
    ) -> Result<ExportReport> {
        self.export_photo_with_profile(
            photo_id,
            dest,
            format,
            ExportProfile::Srgb,
            metadata_options,
        )
    }

    /// Export a catalogued photo with an explicit output colour profile.
    pub fn export_photo_with_profile(
        &self,
        photo_id: &PhotoId,
        dest: &Path,
        format: ExportFormat,
        profile: ExportProfile,
        metadata_options: ExportMetadataOptions,
    ) -> Result<ExportReport> {
        let record = self
            .catalog
            .photo(photo_id)?
            .ok_or_else(|| Error::NotFound(format!("no photo with id {photo_id} in this catalog")))?;
        let edits = self.edit(photo_id)?;
        let metadata = self.metadata(photo_id)?;
        self.export_file_with_profile(
            &record.file_path,
            dest,
            format,
            &edits,
            Some(&metadata),
            profile,
            metadata_options,
        )
    }

    /// Export any file, with an explicit edit state and default metadata preservation.
    /// Used by the CLI and by tests.
    pub fn export_file(
        &self,
        source: &Path,
        dest: &Path,
        format: ExportFormat,
        edits: &EditParams,
    ) -> Result<ExportReport> {
        self.export_file_with_profile(
            source,
            dest,
            format,
            edits,
            None,
            ExportProfile::Srgb,
            ExportMetadataOptions::default(),
        )
    }

    /// Export any file with explicit edit state, optional preloaded metadata, and explicit
    /// metadata preservation / opt-out policy.
    pub fn export_file_with_options(
        &self,
        source: &Path,
        dest: &Path,
        format: ExportFormat,
        edits: &EditParams,
        metadata: Option<&PhotoMetadata>,
        metadata_options: ExportMetadataOptions,
    ) -> Result<ExportReport> {
        self.export_file_with_profile(
            source,
            dest,
            format,
            edits,
            metadata,
            ExportProfile::Srgb,
            metadata_options,
        )
    }

    /// Export any file with an explicit output colour profile.
    pub fn export_file_with_profile(
        &self,
        source: &Path,
        dest: &Path,
        format: ExportFormat,
        edits: &EditParams,
        metadata: Option<&PhotoMetadata>,
        profile: ExportProfile,
        metadata_options: ExportMetadataOptions,
    ) -> Result<ExportReport> {
        // Reject an existing RAW even when a different catalog photo was selected or a
        // symlink names the destination. Identification only reads the file header.
        if dest.exists() && latent_render::identify(dest).is_ok() {
            return Err(Error::io(dest, "the export destination is an original image"));
        }
        let working = decode_to_working_space(source, &DecodeOptions::full_quality())?;

        // The profile embedded in the file is the same bytes the transform renders against.
        let icc = profile.icc_bytes()?;
        let display = profile.display_profile()?;

        let options = latent_render::RenderOptions {
            edits: edits.sanitised(),
            precision: DisplayPrecision::High,
            ..Default::default()
        };
        let result = latent_render::render_working(working, &display, &options, source)?;

        let payloads = if metadata_options.is_strip_all() {
            None
        } else {
            let owned_meta;
            let meta_ref = match metadata {
                Some(m) => m,
                None => {
                    owned_meta = read_photo_metadata(source)
                        .map(|l| l.metadata)
                        .unwrap_or_default();
                    &owned_meta
                }
            };
            let now_exif = exif_utc_now();
            let p = build_export_payloads(
                meta_ref,
                metadata_options,
                EXPORT_SOFTWARE,
                result.image.width(),
                result.image.height(),
                Some(&now_exif),
            );
            if p.is_empty() { None } else { Some(p) }
        };

        let bytes = export_image_with_metadata(&result.image, format, &icc, payloads.as_ref())?;
        if let Some(parent) = dest.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)
                    .map_err(|e| Error::io(parent, format!("cannot create export directory: {e}")))?;
            }
        }
        let temporary = dest.with_file_name(format!(
            ".latent-export-{}.tmp",
            latent_sync::client::random_id()
        ));
        let mut file =
            fs::File::create_new(&temporary).map_err(|e| Error::io(&temporary, e.to_string()))?;
        let written = file.write_all(&bytes).and_then(|_| file.sync_all());
        drop(file);
        if let Err(err) = written.and_then(|_| fs::rename(&temporary, dest)) {
            let _ = fs::remove_file(&temporary);
            return Err(Error::io(dest, format!("cannot publish export: {err}")));
        }

        Ok(ExportReport {
            path: dest.to_path_buf(),
            bytes: bytes.len() as u64,
            format: format.describe(),
            width: result.image.width(),
            height: result.image.height(),
            edits: edits.sanitised(),
            embedded_profile: display.label(),
            export_profile: profile,
            precision: "High (16-bit linear into Little CMS)",
            metadata_policy: metadata_options.describe().to_string(),
        })
    }
}

/// Format current UTC time as EXIF `YYYY:MM:DD HH:MM:SS` without external date crates.
fn exif_utc_now() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let h = rem / 3600;
    let m = (rem % 3600) / 60;
    let s = rem % 60;
    // Howard Hinnant's civil-from-days algorithm (Gregorian calendar).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let yr = if mo <= 2 { y + 1 } else { y };
    format!("{yr:04}:{mo:02}:{d:02} {h:02}:{m:02}:{s:02}")
}
