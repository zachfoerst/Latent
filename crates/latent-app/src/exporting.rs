//! Full-resolution export: JPEG and TIFF with an embedded output profile.
//!
//! Spec section 2: "Export a full-resolution JPEG and TIFF locally, with an embedded output
//! profile (sRGB default)." Three rules follow from that and from the rest of the spec:
//!
//! * **Full resolution, full quality.** Export decodes the original again at full size with
//!   the AHD demosaic and evaluates the display transform at [`DisplayPrecision::High`]. An
//!   export is never an upscaled preview or a re-encode of a thumbnail; the report states the
//!   precision used so a downgraded export could not pass as a full one.
//! * **The stored edits are applied.** Export is a view of the same non-destructive edit
//!   state the detail view shows, so what you adjusted is what you get (spec section 2,
//!   acceptance step 6).
//! * **The profile travels with the file.** The bytes embedded are the exact sRGB profile
//!   the transform rendered against, read back from Little CMS, not a nominal claim.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use latent_color::display::DisplayProfile;
use latent_color::display::DisplayPrecision;
use latent_color::srgb_profile_bytes;
use latent_edit::EditParams;
use latent_core::error::{Error, Result};
use latent_core::PhotoId;
use latent_render::export::{export_image, ExportFormat};
use latent_render::{decode_to_working_space, DecodeOptions};

use crate::Library;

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
    /// Precision the display transform ran at.
    pub precision: &'static str,
}

impl ExportReport {
    /// One-line summary for the status bar.
    pub fn summary(&self) -> String {
        format!(
            "{}x{} {} -> {} ({} bytes, {}, embedded {})",
            self.width,
            self.height,
            self.format,
            self.path.display(),
            self.bytes,
            self.precision,
            self.embedded_profile,
        )
    }
}

impl Library {
    /// Export a catalogued photo at full resolution with its stored edits applied.
    ///
    /// `dest` is the exact file to write; the caller chooses the name and extension. Nothing
    /// is written unless encoding succeeds, so a failed export cannot leave a half-file
    /// behind that a user might mistake for a good one.
    pub fn export_photo(
        &self,
        photo_id: &PhotoId,
        dest: &Path,
        format: ExportFormat,
    ) -> Result<ExportReport> {
        let record = self
            .catalog
            .photo(photo_id)?
            .ok_or_else(|| Error::NotFound(format!("no photo with id {photo_id} in this catalog")))?;
        let edits = self.edit(photo_id)?;
        self.export_file(&record.file_path, dest, format, &edits)
    }

    /// Export any file, with an explicit edit state. Used by the CLI and by tests.
    pub fn export_file(
        &self,
        source: &Path,
        dest: &Path,
        format: ExportFormat,
        edits: &EditParams,
    ) -> Result<ExportReport> {
        // Reject an existing RAW even when a different catalog photo was selected or a
        // symlink names the destination. Identification only reads the file header.
        if dest.exists() && latent_render::identify(dest).is_ok() {
            return Err(Error::io(dest, "the export destination is an original image"));
        }
        let working = decode_to_working_space(source, &DecodeOptions::full_quality())?;

        // sRGB is the default output space (spec section 2). The profile embedded in the
        // file is the same bytes the transform renders against.
        let icc = srgb_profile_bytes()?;
        let display = DisplayProfile::from_icc(
            icc.clone(),
            latent_color::ProfileSource::Explicit,
        )?;

        let options = latent_render::RenderOptions {
            edits: edits.sanitised(),
            precision: DisplayPrecision::High,
            ..Default::default()
        };
        let result = latent_render::render_working(working, &display, &options, source)?;

        let bytes = export_image(&result.image, format, &icc)?;
        if let Some(parent) = dest.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)
                    .map_err(|e| Error::io(parent, format!("cannot create export directory: {e}")))?;
            }
        }
        let temporary = dest.with_file_name(format!(".latent-export-{}.tmp", latent_sync::client::random_id()));
        let mut file = fs::File::create_new(&temporary).map_err(|e| Error::io(&temporary, e.to_string()))?;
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
            precision: "High (16-bit linear into Little CMS)",
        })
    }
}
