//! Reusable edit presets (`latent-preset/v1`) with selective field application (P4-4).
//!
//! A preset captures a curated subset of [`Field`] values (never clobbering exposure, white
//! balance, optics, or crop unless explicitly included) so applying a look or colour preset
//! preserves the photographer's exposure and framing.

use serde::{Deserialize, Serialize};

use crate::curves::CurveChannel;
use crate::hsl::{HslBand, HslColor};
use crate::params::{EditParams, Field, Look};

/// Schema identifier written into every serialised `.latentpreset` file.
pub const PRESET_SCHEMA: &str = "latent-preset/v1";

/// A named, shareable edit preset with explicit field-level merge semantics.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EditPreset {
    /// Schema version (`latent-preset/v1`).
    #[serde(default = "default_preset_schema")]
    pub schema: String,
    /// Stable slug identifier (e.g. `"clean-daylight"`).
    pub id: String,
    /// Human-readable preset name.
    pub name: String,
    /// Category label (e.g. `"Built-in"`, `"Film"`, `"B&W"`, `"User"`).
    #[serde(default)]
    pub category: String,
    /// Short description of what the preset does.
    #[serde(default)]
    pub description: String,
    /// Wire names of fields this preset applies. When empty, applies every non-neutral field
    /// except `crop` and `optics`.
    #[serde(default)]
    pub fields: Vec<String>,
    /// Stored edit parameters carrying the preset's values.
    #[serde(default)]
    pub params: EditParams,
}

fn default_preset_schema() -> String {
    PRESET_SCHEMA.to_string()
}

impl EditPreset {
    /// Build a preset from the fields that differ between neutral and `source`.
    ///
    /// Excludes `crop` unless `include_crop` is true, and excludes `optics` unless
    /// `include_optics` is true.
    pub fn from_params(
        id: impl Into<String>,
        name: impl Into<String>,
        category: impl Into<String>,
        description: impl Into<String>,
        source: &EditParams,
        include_crop: bool,
        include_optics: bool,
    ) -> Self {
        let clean = source.sanitised();
        let neutral = EditParams::default();
        let mut fields = Vec::new();
        for f in neutral.diff(&clean) {
            if f == Field::Crop && !include_crop {
                continue;
            }
            if f == Field::Optics && !include_optics {
                continue;
            }
            fields.push(f.name().to_string());
        }
        EditPreset {
            schema: PRESET_SCHEMA.to_string(),
            id: id.into(),
            name: name.into(),
            category: category.into(),
            description: description.into(),
            fields,
            params: clean,
        }
    }

    /// Parse and validate a preset from JSON text.
    pub fn from_json(text: &str) -> Result<Self, String> {
        let mut preset: EditPreset =
            serde_json::from_str(text).map_err(|e| format!("invalid preset JSON: {e}"))?;
        if preset.schema != PRESET_SCHEMA {
            return Err(format!(
                "unsupported preset schema `{}` (expected `{PRESET_SCHEMA}`)",
                preset.schema
            ));
        }
        if preset.id.trim().is_empty() || preset.name.trim().is_empty() {
            return Err("preset must have non-empty `id` and `name`".into());
        }
        for fname in &preset.fields {
            if Field::parse(fname).is_none() {
                return Err(format!("preset references unknown edit field `{fname}`"));
            }
        }
        preset.params = preset.params.sanitised();
        Ok(preset)
    }

    /// Serialise this preset to pretty JSON.
    pub fn to_json_pretty(&self) -> Result<String, String> {
        serde_json::to_string_pretty(self).map_err(|e| format!("preset serialisation failed: {e}"))
    }

    /// Apply this preset onto `base`, overwriting ONLY the preset's declared fields.
    pub fn apply_to(&self, base: &EditParams) -> EditParams {
        let mut out = base.sanitised();
        let src = self.params.sanitised();
        if self.fields.is_empty() {
            for f in EditParams::default().diff(&src) {
                if f != Field::Crop && f != Field::Optics {
                    let v = src.get_field(f);
                    let _ = out.set_field(f, &v);
                }
            }
        } else {
            for name in &self.fields {
                if let Some(f) = Field::parse(name) {
                    let v = src.get_field(f);
                    let _ = out.set_field(f, &v);
                }
            }
        }
        out.sanitised()
    }
}

/// Convert a free-form preset name into a clean filesystem-safe slug.
pub fn slugify_preset_id(name: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in name.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "preset".to_string()
    } else {
        trimmed
    }
}

/// Built-in starter presets shipped with Latent.
pub fn builtin_presets() -> Vec<EditPreset> {
    let mut presets = Vec::new();

    // 1. Clean Daylight
    let daylight = EditParams {
        look: Look::Standard,
        highlights: -20.0,
        shadows: 12.0,
        clarity: 10.0,
        sharpen_amount: 30.0,
        ..EditParams::default()
    };
    presets.push(EditPreset::from_params(
        "clean-daylight",
        "Clean Daylight",
        "Built-in",
        "Balanced Standard look with gentle highlight recovery and light micro-contrast.",
        &daylight,
        false,
        false,
    ));

    // 2. Soft Portrait
    let mut portrait = EditParams {
        look: Look::Portrait,
        contrast: -8.0,
        highlights: -15.0,
        shadows: 22.0,
        clarity: -10.0,
        sharpen_amount: 20.0,
        sharpen_threshold: 6.0,
        ..EditParams::default()
    };
    portrait.curves.luma =
        CurveChannel::from_points(&[[0.0, 0.02], [0.25, 0.24], [0.75, 0.77], [1.0, 0.98]]);
    presets.push(EditPreset::from_params(
        "soft-portrait",
        "Soft Portrait",
        "Built-in",
        "Portrait look with gentle skin-friendly roll-off, lifted shadows, and thresholded sharpening.",
        &portrait,
        false,
        false,
    ));

    // 3. Vivid Landscape
    let mut landscape = EditParams {
        look: Look::Vivid,
        highlights: -30.0,
        shadows: 18.0,
        whites: 10.0,
        clarity: 22.0,
        sharpen_amount: 45.0,
        ..EditParams::default()
    };
    *landscape.hsl.band_mut(HslColor::Blue) = HslBand {
        hue: 0.0,
        saturation: 12.0,
        luminance: -15.0,
    };
    presets.push(EditPreset::from_params(
        "vivid-landscape",
        "Vivid Landscape",
        "Built-in",
        "Punchy Vivid look with deeper skies, highlight protection, and crisp clarity.",
        &landscape,
        false,
        false,
    ));

    // 4. Monochrome Classic
    let mut mono = EditParams {
        look: Look::Standard,
        contrast: 24.0,
        highlights: -15.0,
        shadows: 10.0,
        whites: 15.0,
        blacks: -12.0,
        saturation: -100.0,
        clarity: 18.0,
        sharpen_amount: 35.0,
        ..EditParams::default()
    };
    mono.curves.luma =
        CurveChannel::from_points(&[[0.0, 0.0], [0.22, 0.17], [0.78, 0.84], [1.0, 1.0]]);
    presets.push(EditPreset::from_params(
        "monochrome-classic",
        "Monochrome Classic",
        "B&W",
        "High-acutance neutral black-and-white conversion with an S-curve toe and shoulder.",
        &mono,
        false,
        false,
    ));

    // 5. Matte Film
    let mut matte = EditParams {
        look: Look::Portrait,
        contrast: 8.0,
        highlights: -25.0,
        shadows: 15.0,
        saturation: -12.0,
        ..EditParams::default()
    };
    matte.curves.luma =
        CurveChannel::from_points(&[[0.0, 0.07], [0.25, 0.24], [0.75, 0.78], [1.0, 0.95]]);
    presets.push(EditPreset::from_params(
        "matte-film",
        "Matte Film",
        "Film",
        "Lifted matte blacks, rolled-off paper whites, and restrained colour saturation.",
        &matte,
        false,
        false,
    ));

    presets
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::params::Crop;

    #[test]
    fn preset_apply_preserves_exposure_wb_crop_and_optics() {
        let base = EditParams {
            exposure: 1.25,
            temperature: 15.0,
            crop: Crop { x: 0.1, y: 0.1, w: 0.8, h: 0.8 },
            ..EditParams::default()
        };
        let mono = builtin_presets()
            .into_iter()
            .find(|p| p.id == "monochrome-classic")
            .unwrap();
        let merged = mono.apply_to(&base);
        assert_eq!(merged.saturation, -100.0);
        assert_eq!(merged.contrast, 24.0);
        // Untouched base fields must survive!
        assert_eq!(merged.exposure, 1.25);
        assert_eq!(merged.temperature, 15.0);
        assert_eq!(merged.crop, base.crop);
    }

    #[test]
    fn preset_json_round_trip_and_invalid_schema_rejection() {
        let p = builtin_presets().remove(0);
        let json = p.to_json_pretty().unwrap();
        let back = EditPreset::from_json(&json).unwrap();
        assert_eq!(back, p);

        let bad = json.replace(PRESET_SCHEMA, "latent-preset/v99");
        assert!(EditPreset::from_json(&bad).is_err());
    }
}
