//! Desktop workflow: presets, LUTs, recipes, compare, virtual copies and snapshots.
//!
//! These operations sit on [`Library`] so the Qt shell, CLI and C ABI share one
//! implementation. Preset and recipe libraries live on disk under the default Latent
//! data directory; LUT bindings, virtual copies and snapshots live in the catalog.

use std::path::{Path, PathBuf};

use latent_catalog::{PhotoLut, PhotoSnapshot};
use latent_core::error::{Error, Result};
use latent_core::PhotoId;
use latent_edit::{EditParams, EditPreset, LutColorSpace};
use latent_render::{
    compare_images, load_lut_file, load_png_rgb8, render_diff_heatmap, render_side_by_side,
    ComparisonTolerance, ExportRecipe, ImageMetrics, PresetLibrary, RecipeLibrary, RenderMode,
};

use crate::{default_data_dir, Library, RenderRequest};

/// One row of a named snapshot as the UI needs it.
#[derive(Clone, Debug, PartialEq)]
pub struct SnapshotSummary {
    /// Stable snapshot id.
    pub snapshot_id: String,
    /// User-visible name.
    pub name: String,
    /// Creation time in Unix seconds.
    pub created_at_unix: i64,
}

/// Numeric comparison plus the side-by-side and heatmap images the UI can display.
#[derive(Clone, Debug)]
pub struct CompareView {
    /// Metrics between the two images.
    pub metrics: ImageMetrics,
    /// Horizontally joined `[left | right]` pixels.
    pub side_by_side: latent_core::image::ImageRgb8,
    /// Amplified difference heatmap.
    pub heatmap: latent_core::image::ImageRgb8,
}

fn preset_library() -> PresetLibrary {
    PresetLibrary::new(latent_render::default_presets_dir())
}

fn recipe_library() -> RecipeLibrary {
    RecipeLibrary::new(latent_render::default_recipes_dir())
}

impl Library {
    /// Built-in and user presets, user first.
    pub fn list_presets(&self) -> Result<Vec<EditPreset>> {
        preset_library().list()
    }

    /// Apply a preset onto the photo's stored edits and commit a new revision.
    pub fn apply_preset(&mut self, photo_id: &PhotoId, preset_id: &str) -> Result<i64> {
        let preset = preset_library().resolve(preset_id)?;
        let base = self.edit(photo_id)?;
        let merged = preset.apply_to(&base);
        self.set_edit_from(photo_id, Some(&base), &merged)
    }

    /// Save the photo's current edits as a user preset.
    pub fn save_preset_from_photo(
        &self,
        photo_id: &PhotoId,
        name: &str,
        include_crop: bool,
        include_optics: bool,
    ) -> Result<EditPreset> {
        let params = self.edit(photo_id)?;
        let id = latent_edit::slugify_preset_id(name);
        let preset = EditPreset::from_params(
            id,
            name,
            "User",
            "",
            &params,
            include_crop,
            include_optics,
        );
        preset_library().save(&preset)?;
        Ok(preset)
    }

    /// Import a `.latentpreset` file into the user library.
    pub fn import_preset(&self, path: &Path) -> Result<EditPreset> {
        Ok(preset_library().import(path)?.0)
    }

    /// Delete a user preset. Built-ins cannot be deleted.
    pub fn delete_preset(&self, id: &str) -> Result<()> {
        preset_library().delete(id)
    }

    /// Built-in and user export recipes.
    pub fn list_recipes(&self) -> Result<Vec<ExportRecipe>> {
        recipe_library().list()
    }

    /// Resolve a recipe by id or JSON path.
    pub fn resolve_recipe(&self, id_or_path: &str) -> Result<ExportRecipe> {
        recipe_library().resolve(id_or_path)
    }

    /// Current LUT assignment for a photo, if any.
    pub fn photo_lut(&self, photo_id: &PhotoId) -> Result<Option<PhotoLut>> {
        self.catalog.photo_lut(photo_id)
    }

    /// Validate a LUT file and bind it to the photo.
    pub fn set_photo_lut(
        &mut self,
        photo_id: &PhotoId,
        path: &Path,
        intensity: f32,
        color_space: &str,
    ) -> Result<PhotoLut> {
        let space = LutColorSpace::parse(color_space).ok_or_else(|| {
            Error::InvalidArgument(format!(
                "unknown LUT colour space {color_space:?} (try srgb, ap1-display, ap1-scene)"
            ))
        })?;
        let _lut = load_lut_file(path, space)?;
        let binding = PhotoLut {
            path: path.to_path_buf(),
            intensity: intensity.clamp(0.0, 1.0),
            color_space: space.name().to_string(),
        };
        self.catalog.set_photo_lut(photo_id, &binding)?;
        self.clear_render_cache();
        Ok(binding)
    }

    /// Remove a photo's LUT assignment.
    pub fn clear_photo_lut(&mut self, photo_id: &PhotoId) -> Result<()> {
        self.catalog.clear_photo_lut(photo_id)?;
        self.clear_render_cache();
        Ok(())
    }

    /// Load the bound LUT for render/export, if one is assigned and still readable.
    pub(crate) fn loaded_lut(
        &self,
        photo_id: &PhotoId,
    ) -> Result<Option<(latent_edit::Lut, f32)>> {
        let Some(binding) = self.catalog.photo_lut(photo_id)? else {
            return Ok(None);
        };
        let space = LutColorSpace::parse(&binding.color_space).unwrap_or_default();
        let lut = load_lut_file(&binding.path, space)?;
        Ok(Some((lut, binding.intensity)))
    }

    /// Export one catalogued photo with a named or file recipe.
    pub fn export_photo_with_recipe(
        &self,
        photo_id: &PhotoId,
        dest: &Path,
        recipe_id: &str,
    ) -> Result<crate::ExportReport> {
        let recipe = self.resolve_recipe(recipe_id)?;
        let record = self
            .catalog
            .photo(photo_id)?
            .ok_or_else(|| Error::NotFound(format!("no photo with id {photo_id}")))?;
        let edits = self.edit(photo_id)?;
        let metadata = self.metadata(photo_id).ok();
        self.export_file_with_recipe_and_lut(
            photo_id,
            &record.file_path,
            dest,
            &edits,
            metadata.as_ref(),
            &recipe,
        )
    }

    /// Recipe export that honours a photo's bound LUT.
    pub(crate) fn export_file_with_recipe_and_lut(
        &self,
        photo_id: &PhotoId,
        source: &Path,
        dest: &Path,
        edits: &EditParams,
        metadata: Option<&latent_meta::PhotoMetadata>,
        recipe: &ExportRecipe,
    ) -> Result<crate::ExportReport> {
        let lut = self.loaded_lut(photo_id)?;
        self.export_file_with_recipe_lut(
            source,
            dest,
            edits,
            metadata,
            recipe,
            lut.as_ref().map(|(l, i)| (l, *i)),
        )
    }

    /// Create a virtual copy that shares the original RAW and starts from the source edits.
    pub fn create_virtual_copy(&mut self, photo_id: &PhotoId) -> Result<PhotoId> {
        let copy_id = self.catalog.insert_virtual_copy(photo_id)?;
        let edits = self.edit(photo_id)?;
        self.set_edit(&copy_id, &edits)?;
        if let Some(lut) = self.catalog.photo_lut(photo_id)? {
            self.catalog.set_photo_lut(&copy_id, &lut)?;
        }
        Ok(copy_id)
    }

    /// Save the current edit state (and LUT) as a named snapshot.
    pub fn save_snapshot(&mut self, photo_id: &PhotoId, name: &str) -> Result<SnapshotSummary> {
        let params = self.edit(photo_id)?;
        let snap = self
            .catalog
            .save_snapshot(photo_id, name, &params.to_json())?;
        Ok(SnapshotSummary {
            snapshot_id: snap.snapshot_id,
            name: snap.name,
            created_at_unix: snap.created_at_unix,
        })
    }

    /// Snapshots for a photo, newest first.
    pub fn snapshots(&self, photo_id: &PhotoId) -> Result<Vec<SnapshotSummary>> {
        Ok(self
            .catalog
            .snapshots(photo_id)?
            .into_iter()
            .map(|s| SnapshotSummary {
                snapshot_id: s.snapshot_id,
                name: s.name,
                created_at_unix: s.created_at_unix,
            })
            .collect())
    }

    /// Restore a snapshot as a new committed revision.
    pub fn restore_snapshot(&mut self, photo_id: &PhotoId, snapshot_id: &str) -> Result<i64> {
        let snap = self
            .catalog
            .snapshot(snapshot_id)?
            .ok_or_else(|| Error::NotFound(format!("no snapshot {snapshot_id}")))?;
        if snap.photo_id != *photo_id {
            return Err(Error::InvalidArgument(
                "snapshot does not belong to this photo".into(),
            ));
        }
        let params = EditParams::from_json(&snap.params_json)
            .map_err(|e| Error::UnreadableEdit(e.to_string()))?;
        let rev = self.set_edit(photo_id, &params)?;
        match snap.lut {
            Some(lut) => {
                self.catalog.set_photo_lut(photo_id, &lut)?;
            }
            None => self.catalog.clear_photo_lut(photo_id)?,
        }
        self.clear_render_cache();
        Ok(rev)
    }

    /// Delete a named snapshot.
    pub fn delete_snapshot(&mut self, snapshot_id: &str) -> Result<()> {
        self.catalog.delete_snapshot(snapshot_id)
    }

    /// Paste `params` onto a photo as a committed edit. Crop is preserved unless
    /// `include_crop` is true.
    pub fn paste_adjustments(
        &mut self,
        photo_id: &PhotoId,
        params: &EditParams,
        include_crop: bool,
    ) -> Result<i64> {
        let mut next = params.sanitised();
        if !include_crop {
            next.crop = self.edit(photo_id)?.crop;
        }
        self.set_edit(photo_id, &next)
    }

    /// A full-quality request with this library's highlight mode, so comparisons show what an
    /// export would contain.
    fn output_request(&self) -> RenderRequest {
        RenderRequest::default().with_highlight(self.highlight_mode())
    }

    /// Compare the current edited render against the unedited "before" render.
    pub fn compare_before_after(&self, photo_id: &PhotoId) -> Result<CompareView> {
        let before = self.render(
            photo_id,
            &RenderRequest {
                edits_override: Some(EditParams::default()),
                mode: RenderMode::Cpu,
                ..self.output_request()
            },
        )?;
        let after = self.render(photo_id, &self.output_request())?;
        compare_pair(&before.image, &after.image)
    }

    /// Compare the photo's current render against a reference PNG.
    pub fn compare_to_reference_png(&self, photo_id: &PhotoId, png: &Path) -> Result<CompareView> {
        let reference = load_png_rgb8(png)?;
        let current = self.render(photo_id, &self.output_request())?;
        compare_pair(&reference, &current.image)
    }

    /// Compare two catalogued photos at the current display profile.
    pub fn compare_photos(&self, left: &PhotoId, right: &PhotoId) -> Result<CompareView> {
        let a = self.render(left, &self.output_request())?;
        let b = self.render(right, &self.output_request())?;
        compare_pair(&a.image, &b.image)
    }

    /// Strict GPU/CPU parity check used by the compare tool.
    pub fn compare_cpu_gpu(&self, photo_id: &PhotoId) -> Result<CompareView> {
        let cpu = self.render(
            photo_id,
            &RenderRequest {
                mode: RenderMode::Cpu,
                ..self.output_request()
            },
        )?;
        let gpu = self.render(
            photo_id,
            &RenderRequest {
                mode: RenderMode::Gpu,
                ..self.output_request()
            },
        )?;
        compare_pair(&cpu.image, &gpu.image)
    }

    /// Directory used for user presets (for diagnostics / UI).
    pub fn presets_dir(&self) -> PathBuf {
        default_data_dir().join("Presets")
    }

    /// Full snapshot rows, including stored documents, for JSON export.
    pub fn snapshot_records(&self, photo_id: &PhotoId) -> Result<Vec<PhotoSnapshot>> {
        self.catalog.snapshots(photo_id)
    }
}

impl CompareView {
    /// Write the side-by-side PNG to `path`.
    pub fn write_side_by_side(&self, path: &Path) -> Result<()> {
        latent_render::write_png_rgb8(&self.side_by_side, path)
    }
}

fn compare_pair(
    left: &latent_core::image::ImageRgb8,
    right: &latent_core::image::ImageRgb8,
) -> Result<CompareView> {
    let metrics = compare_images(left, right)?;
    let _ = ComparisonTolerance::strict_parity().check(&metrics);
    Ok(CompareView {
        metrics,
        side_by_side: render_side_by_side(left, right, 2)?,
        heatmap: render_diff_heatmap(left, right, 8.0)?,
    })
}

/// Snapshot document used by JSON C ABI callers.
pub fn snapshots_json(snaps: &[PhotoSnapshot]) -> String {
    let rows: Vec<serde_json::Value> = snaps
        .iter()
        .map(|s| {
            serde_json::json!({
                "snapshot_id": s.snapshot_id,
                "photo_id": s.photo_id.to_hex(),
                "name": s.name,
                "created_at_unix": s.created_at_unix,
            })
        })
        .collect();
    serde_json::to_string(&rows).unwrap_or_else(|_| "[]".into())
}
