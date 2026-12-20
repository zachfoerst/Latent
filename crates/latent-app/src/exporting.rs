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
use latent_render::recipe::{
    apply_recipe_postprocess, ExportConflictPolicy, ExportRecipe,
};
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
        let lut = self.loaded_lut(photo_id)?;
        self.export_file_with_profile_and_lut(
            &record.file_path,
            dest,
            format,
            &edits,
            Some(&metadata),
            profile,
            metadata_options,
            lut.as_ref().map(|(l, i)| (l, *i)),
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
        self.export_file_with_profile_and_lut(
            source,
            dest,
            format,
            edits,
            metadata,
            profile,
            metadata_options,
            None,
        )
    }

    fn export_file_with_profile_and_lut(
        &self,
        source: &Path,
        dest: &Path,
        format: ExportFormat,
        edits: &EditParams,
        metadata: Option<&PhotoMetadata>,
        profile: ExportProfile,
        metadata_options: ExportMetadataOptions,
        lut: Option<(&latent_edit::Lut, f32)>,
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
        let result = latent_render::render_working_with_lut(&working, &display, &options, source, lut)?;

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

    /// Export a single file using a full [`ExportRecipe`] (output profile, container/depth,
    /// resize, output sharpening, optional watermark, metadata policy, atomic publish).
    pub fn export_file_with_recipe(
        &self,
        source: &Path,
        dest: &Path,
        edits: &EditParams,
        metadata: Option<&PhotoMetadata>,
        recipe: &ExportRecipe,
    ) -> Result<ExportReport> {
        self.export_file_with_recipe_lut(source, dest, edits, metadata, recipe, None)
    }

    pub(crate) fn export_file_with_recipe_lut(
        &self,
        source: &Path,
        dest: &Path,
        edits: &EditParams,
        metadata: Option<&PhotoMetadata>,
        recipe: &ExportRecipe,
        lut: Option<(&latent_edit::Lut, f32)>,
    ) -> Result<ExportReport> {
        if dest.exists() && latent_render::identify(dest).is_ok() {
            return Err(Error::io(dest, "the export destination is an original image"));
        }
        let working = decode_to_working_space(source, &DecodeOptions::full_quality())?;

        let profile = recipe.profile.to_export_profile();
        let format = recipe.container.to_export_format();
        let metadata_options = recipe.metadata_policy.to_metadata_options();
        let icc = profile.icc_bytes()?;
        let display = profile.display_profile()?;

        let options = latent_render::RenderOptions {
            edits: edits.sanitised(),
            precision: DisplayPrecision::High,
            ..Default::default()
        };
        let result =
            latent_render::render_working_with_lut(&working, &display, &options, source, lut)?;
        let delivered = apply_recipe_postprocess(&result.image, recipe)?;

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
                delivered.width(),
                delivered.height(),
                Some(&now_exif),
            );
            if p.is_empty() { None } else { Some(p) }
        };

        let bytes = export_image_with_metadata(&delivered, format, &icc, payloads.as_ref())?;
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
            width: delivered.width(),
            height: delivered.height(),
            edits: edits.sanitised(),
            embedded_profile: display.label(),
            export_profile: profile,
            precision: "High (16-bit linear into Little CMS)",
            metadata_policy: metadata_options.describe().to_string(),
        })
    }

    /// Run a batch export queue over `photo_ids` into `dest_dir` using `recipe`.
    ///
    /// Processes every queued item deterministically in order, enforcing the recipe's naming
    /// template and [`ExportConflictPolicy`], and records per-item outcomes so a single bad
    /// file or collision never loses track of the rest of the batch.
    pub fn batch_export(
        &self,
        photo_ids: &[PhotoId],
        dest_dir: &Path,
        recipe: &ExportRecipe,
        seq_start: u32,
    ) -> Result<BatchExportReport> {
        fs::create_dir_all(dest_dir)
            .map_err(|e| Error::io(dest_dir, format!("cannot create batch export directory: {e}")))?;

        let mut items = Vec::with_capacity(photo_ids.len());
        let mut exported = 0usize;
        let mut skipped = 0usize;
        let mut failed = 0usize;

        for (idx, photo_id) in photo_ids.iter().enumerate() {
            let seq = seq_start.saturating_add(idx as u32);
            let record = match self.catalog.photo(photo_id) {
                Ok(Some(r)) => r,
                Ok(None) => {
                    failed += 1;
                    items.push(BatchExportItem {
                        photo_id: *photo_id,
                        file_name: photo_id.to_hex(),
                        outcome: BatchExportOutcome::Failed(format!(
                            "no photo with id {photo_id} in catalog"
                        )),
                    });
                    continue;
                }
                Err(e) => {
                    failed += 1;
                    items.push(BatchExportItem {
                        photo_id: *photo_id,
                        file_name: photo_id.to_hex(),
                        outcome: BatchExportOutcome::Failed(e.to_string()),
                    });
                    continue;
                }
            };

            let orig_stem = Path::new(&record.file_name)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("photo");
            let filename = recipe.render_filename(
                orig_stem,
                &record.metadata.make,
                &record.metadata.model,
                seq,
            );
            let dest = match resolve_export_dest(dest_dir, &filename, recipe.conflict_policy) {
                Ok(Some(p)) => p,
                Ok(None) => {
                    skipped += 1;
                    items.push(BatchExportItem {
                        photo_id: *photo_id,
                        file_name: record.file_name,
                        outcome: BatchExportOutcome::SkippedConflict(dest_dir.join(&filename)),
                    });
                    continue;
                }
                Err(e) => {
                    failed += 1;
                    items.push(BatchExportItem {
                        photo_id: *photo_id,
                        file_name: record.file_name,
                        outcome: BatchExportOutcome::Failed(e.to_string()),
                    });
                    continue;
                }
            };

            let edits = match self.edit(photo_id) {
                Ok(e) => e,
                Err(e) => {
                    failed += 1;
                    items.push(BatchExportItem {
                        photo_id: *photo_id,
                        file_name: record.file_name,
                        outcome: BatchExportOutcome::Failed(e.to_string()),
                    });
                    continue;
                }
            };
            let meta = self.metadata(photo_id).ok();
            match self.export_file_with_recipe_and_lut(
                photo_id,
                &record.file_path,
                &dest,
                &edits,
                meta.as_ref(),
                recipe,
            ) {
                Ok(report) => {
                    exported += 1;
                    items.push(BatchExportItem {
                        photo_id: *photo_id,
                        file_name: record.file_name,
                        outcome: BatchExportOutcome::Exported(report),
                    });
                }
                Err(e) => {
                    failed += 1;
                    items.push(BatchExportItem {
                        photo_id: *photo_id,
                        file_name: record.file_name,
                        outcome: BatchExportOutcome::Failed(e.to_string()),
                    });
                }
            }
        }

        Ok(BatchExportReport {
            recipe_id: recipe.id.clone(),
            total: photo_ids.len(),
            exported,
            skipped,
            failed,
            items,
        })
    }
}

/// Outcome of one photo inside a [`BatchExportReport`].
#[derive(Clone, Debug)]
pub enum BatchExportOutcome {
    /// Export succeeded and wrote the output file atomically.
    Exported(ExportReport),
    /// Destination already existed and the recipe's conflict policy was `Skip`.
    SkippedConflict(PathBuf),
    /// Export failed (e.g., collision under `Fail` policy, missing source, decode error).
    Failed(String),
}

/// Per-item entry in a [`BatchExportReport`].
#[derive(Clone, Debug)]
pub struct BatchExportItem {
    /// Catalog photo ID processed.
    pub photo_id: PhotoId,
    /// Original filename from the catalog.
    pub file_name: String,
    /// Result of processing this item.
    pub outcome: BatchExportOutcome,
}

/// Aggregate result of running [`Library::batch_export`].
#[derive(Clone, Debug)]
pub struct BatchExportReport {
    /// Recipe ID used for the batch.
    pub recipe_id: String,
    /// Total queued items.
    pub total: usize,
    /// Count of files written.
    pub exported: usize,
    /// Count skipped due to `ExportConflictPolicy::Skip`.
    pub skipped: usize,
    /// Count of failed items.
    pub failed: usize,
    /// Individual item outcomes in queue order.
    pub items: Vec<BatchExportItem>,
}

/// Resolve an export destination path according to `policy`, never allowing a source RAW
/// to be overwritten.
fn resolve_export_dest(
    dest_dir: &Path,
    filename: &str,
    policy: ExportConflictPolicy,
) -> Result<Option<PathBuf>> {
    let candidate = dest_dir.join(filename);
    if !candidate.exists() {
        return Ok(Some(candidate));
    }
    if latent_render::identify(&candidate).is_ok() {
        return Err(Error::io(
            &candidate,
            "refusing to overwrite an original RAW image",
        ));
    }
    match policy {
        ExportConflictPolicy::Fail => Err(Error::io(
            &candidate,
            "destination already exists (conflict policy = fail)",
        )),
        ExportConflictPolicy::Skip => Ok(None),
        ExportConflictPolicy::Overwrite => Ok(Some(candidate)),
        ExportConflictPolicy::AutoSuffix => {
            let stem = Path::new(filename)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("export");
            let ext = Path::new(filename)
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("jpg");
            for n in 1..=9999u32 {
                let next = dest_dir.join(format!("{stem}_{n:03}.{ext}"));
                if !next.exists() {
                    return Ok(Some(next));
                }
            }
            Err(Error::io(
                &candidate,
                "could not find a free auto-suffixed destination filename after 9999 attempts",
            ))
        }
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
