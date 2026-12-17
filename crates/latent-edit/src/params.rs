//! The edit parameter model, schema `latent-edit/v2` (backward-compatible reader for `v1`).
//!
//! This is the single definition of what an edit *means*, shared by the iPhone app, the
//! Mac sync endpoint and the desktop renderer (`docs/decisions/0005-edit-params-v1.md`).
//! Every field has:
//!
//! * a stable wire name (used in sync operations and stored JSON),
//! * a documented unit and range (values outside it are clamped, never rejected silently:
//!   [`EditParams::set_field`] reports the clamped value it actually stored),
//! * a neutral default that renders identically to "no edit".
//!
//! Parameters are *values*, not a history: the order in which a photographer touched the
//! controls has no effect on the result (spec §5, "edit in ANY order"). The fixed
//! application order lives in [`crate::render`].

use crate::curves::{Levels, ToneCurve};
use crate::hsl::HslAdjustments;
use crate::optics::OpticsParams;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Previous schema identifier still accepted on read (v2 fields default to neutral).
pub const EDIT_SCHEMA_V1: &str = "latent-edit/v1";
/// Schema identifier written into every serialised parameter set.
pub const EDIT_SCHEMA: &str = "latent-edit/v2";

/// Exposure range in stops.
pub const EXPOSURE_RANGE: (f32, f32) = (-5.0, 5.0);
/// Temperature / tint / contrast / highlights / shadows / whites / blacks / saturation / clarity slider range.
pub const SLIDER_RANGE: (f32, f32) = (-100.0, 100.0);
/// Sharpening amount range (`0..150`).
pub const SHARPEN_AMOUNT_RANGE: (f32, f32) = (0.0, 150.0);
/// Sharpening radius range in pixels (`0.5..3.0`).
pub const SHARPEN_RADIUS_RANGE: (f32, f32) = (0.5, 3.0);
/// Sharpening threshold range (`0..50`).
pub const SHARPEN_THRESHOLD_RANGE: (f32, f32) = (0.0, 50.0);
/// Noise reduction slider range (`0..100`).
pub const NR_RANGE: (f32, f32) = (0.0, 100.0);
/// Smallest crop edge, as a fraction of the full frame.
pub const MIN_CROP: f32 = 0.02;

/// Built-in photographic look (applied as part of the scene-linear edit kernel).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Look {
    /// Identity look: zero colour or tonal bias (matches `latent-edit/v1` bit-for-bit).
    #[default]
    Neutral,
    /// Everyday photographic look: gentle midtone punch and clean saturation lift.
    Standard,
    /// Flattering portrait look: softer highlight roll-off, gentler contrast, subtle warm balance.
    Portrait,
    /// Punchy landscape/travel look: stronger contrast, deeper blacks, richer chroma.
    Vivid,
}

/// Deterministic scene-linear parameters for a [`Look`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LookProfile {
    /// Neutral-preserving 3×3 colour matrix in AP1 (each row sums to 1.0).
    pub matrix: [[f32; 3]; 3],
    /// Multiplier applied to the contrast power curve.
    pub contrast_scale: f32,
    /// Multiplier applied to the saturation factor.
    pub saturation_scale: f32,
    /// Tonal bias added to highlights (in normalised slider units, `-1..1`).
    pub highlights_bias: f32,
    /// Tonal bias added to shadows (in normalised slider units, `-1..1`).
    pub shadows_bias: f32,
    /// Tonal bias added to whites (in normalised slider units, `-1..1`).
    pub whites_bias: f32,
    /// Tonal bias added to blacks (in normalised slider units, `-1..1`).
    pub blacks_bias: f32,
}

impl Look {
    /// Every built-in look, in UI display order.
    pub const ALL: [Look; 4] = [Look::Neutral, Look::Standard, Look::Portrait, Look::Vivid];

    /// Stable lowercase wire name.
    pub fn name(self) -> &'static str {
        match self {
            Look::Neutral => "neutral",
            Look::Standard => "standard",
            Look::Portrait => "portrait",
            Look::Vivid => "vivid",
        }
    }

    /// Display label for desktop and mobile UI.
    pub fn label(self) -> &'static str {
        match self {
            Look::Neutral => "Neutral",
            Look::Standard => "Standard",
            Look::Portrait => "Portrait",
            Look::Vivid => "Vivid",
        }
    }

    /// Parse a look name (case-insensitive).
    pub fn parse(name: &str) -> Option<Look> {
        match name.trim().to_ascii_lowercase().as_str() {
            "neutral" => Some(Look::Neutral),
            "standard" => Some(Look::Standard),
            "portrait" => Some(Look::Portrait),
            "vivid" => Some(Look::Vivid),
            _ => None,
        }
    }

    /// Integer index matching [`Look::ALL`] for C ABI and UI pickers.
    pub fn to_index(self) -> u8 {
        match self {
            Look::Neutral => 0,
            Look::Standard => 1,
            Look::Portrait => 2,
            Look::Vivid => 3,
        }
    }

    /// Convert an index back to a [`Look`] (out-of-range defaults to [`Look::Neutral`]).
    pub fn from_index(idx: u8) -> Look {
        Look::ALL.get(idx as usize).copied().unwrap_or(Look::Neutral)
    }

    /// Scene-linear profile parameters for this look.
    pub fn profile(self) -> LookProfile {
        match self {
            Look::Neutral => LookProfile {
                matrix: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
                contrast_scale: 1.0,
                saturation_scale: 1.0,
                highlights_bias: 0.0,
                shadows_bias: 0.0,
                whites_bias: 0.0,
                blacks_bias: 0.0,
            },
            Look::Standard => LookProfile {
                matrix: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
                contrast_scale: 1.08,
                saturation_scale: 1.10,
                highlights_bias: -0.04,
                shadows_bias: -0.04,
                whites_bias: 0.03,
                blacks_bias: -0.03,
            },
            Look::Portrait => LookProfile {
                matrix: [
                    [1.02, -0.01, -0.01],
                    [0.005, 1.00, -0.005],
                    [-0.015, 0.01, 1.005],
                ],
                contrast_scale: 0.94,
                saturation_scale: 1.02,
                highlights_bias: -0.10,
                shadows_bias: 0.08,
                whites_bias: -0.04,
                blacks_bias: 0.04,
            },
            Look::Vivid => LookProfile {
                matrix: [
                    [1.05, -0.03, -0.02],
                    [-0.02, 1.04, -0.02],
                    [-0.02, -0.03, 1.05],
                ],
                contrast_scale: 1.16,
                saturation_scale: 1.26,
                highlights_bias: 0.05,
                shadows_bias: -0.08,
                whites_bias: 0.06,
                blacks_bias: -0.06,
            },
        }
    }
}

/// Normalised crop rectangle in the oriented (as displayed) full frame. `(0,0,1,1)` is
/// uncropped.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Crop {
    /// Left edge, 0..1.
    pub x: f32,
    /// Top edge, 0..1.
    pub y: f32,
    /// Width, MIN_CROP..1.
    pub w: f32,
    /// Height, MIN_CROP..1.
    pub h: f32,
}

impl Default for Crop {
    fn default() -> Self {
        Crop { x: 0.0, y: 0.0, w: 1.0, h: 1.0 }
    }
}

impl Crop {
    /// Clamp into the frame and to the minimum size. Non-finite input becomes uncropped.
    pub fn sanitised(self) -> Crop {
        if ![self.x, self.y, self.w, self.h].iter().all(|v| v.is_finite()) {
            return Crop::default();
        }
        let w = self.w.clamp(MIN_CROP, 1.0);
        let h = self.h.clamp(MIN_CROP, 1.0);
        let x = self.x.clamp(0.0, 1.0 - w);
        let y = self.y.clamp(0.0, 1.0 - h);
        Crop { x: q(x), y: q(y), w: q(w), h: q(h) }
    }

    /// True when this is the full frame.
    pub fn is_full(&self) -> bool {
        *self == Crop::default()
    }
}

/// Quantise a parameter to 1e-4 so that values survive JSON and f32/f64 round trips
/// bit-identically on every platform. Equality of field values is what the sync layer uses
/// to tell "the same edit arrived twice" from "a different edit", so this matters.
fn q(v: f32) -> f32 {
    ((v as f64 * 10_000.0).round() / 10_000.0) as f32
}

/// One editable field. The string form is the wire name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Field {
    /// Built-in photographic look (`neutral`, `standard`, `portrait`, `vivid`).
    Look,
    /// Exposure in stops, applied as a linear gain of 2^ev on scene-linear light.
    Exposure,
    /// White balance temperature, -100..100. +1 = the assumed illuminant moved one mired
    /// bluer, so the image renders warmer (same direction as a Kelvin slider).
    Temperature,
    /// White balance tint, -100..100. Positive renders more magenta.
    Tint,
    /// Contrast, -100..100, a luminance power curve pivoting at 18% grey.
    Contrast,
    /// Highlights recovery/boost, -100..100, scene-linear EV adjustment above mid-grey.
    Highlights,
    /// Shadows lift/deepen, -100..100, scene-linear EV adjustment below mid-grey.
    Shadows,
    /// Whites point adjustment, -100..100, scene-linear EV adjustment in the bright shoulder.
    Whites,
    /// Blacks point adjustment, -100..100, scene-linear EV adjustment in the deep toe.
    Blacks,
    /// Input levels (black, gamma, white) in perceptual log-tone space.
    Levels,
    /// Luma and RGB monotone cubic tone curves.
    Curves,
    /// 8-band Hue / Saturation / Luminance adjustments.
    Hsl,
    /// Saturation, -100..100; -100 is monochrome.
    Saturation,
    /// Midtone local contrast, -100..100.
    Clarity,
    /// Unsharp mask amount, 0..150.
    SharpenAmount,
    /// Unsharp mask radius in pixels, 0.5..3.0.
    SharpenRadius,
    /// Unsharp mask threshold, 0..50.
    SharpenThreshold,
    /// Edge-preserving luminance noise reduction, 0..100.
    LumaNr,
    /// Chroma noise reduction, 0..100.
    ChromaNr,
    /// Lens optical corrections (distortion, vignetting, lateral CA, axial defringe).
    Optics,
    /// Crop rectangle (one atomic field: x/y/w/h never merge independently).
    Crop,
}

impl Field {
    /// Every field, in wire order.
    pub const ALL: [Field; 21] = [
        Field::Look,
        Field::Exposure,
        Field::Temperature,
        Field::Tint,
        Field::Contrast,
        Field::Highlights,
        Field::Shadows,
        Field::Whites,
        Field::Blacks,
        Field::Levels,
        Field::Curves,
        Field::Hsl,
        Field::Saturation,
        Field::Clarity,
        Field::SharpenAmount,
        Field::SharpenRadius,
        Field::SharpenThreshold,
        Field::LumaNr,
        Field::ChromaNr,
        Field::Optics,
        Field::Crop,
    ];

    /// Stable wire name.
    pub fn name(self) -> &'static str {
        match self {
            Field::Look => "look",
            Field::Exposure => "exposure",
            Field::Temperature => "temperature",
            Field::Tint => "tint",
            Field::Contrast => "contrast",
            Field::Highlights => "highlights",
            Field::Shadows => "shadows",
            Field::Whites => "whites",
            Field::Blacks => "blacks",
            Field::Levels => "levels",
            Field::Curves => "curves",
            Field::Hsl => "hsl",
            Field::Saturation => "saturation",
            Field::Clarity => "clarity",
            Field::SharpenAmount => "sharpen_amount",
            Field::SharpenRadius => "sharpen_radius",
            Field::SharpenThreshold => "sharpen_threshold",
            Field::LumaNr => "luma_nr",
            Field::ChromaNr => "chroma_nr",
            Field::Optics => "optics",
            Field::Crop => "crop",
        }
    }

    /// Parse a wire name.
    pub fn parse(name: &str) -> Option<Field> {
        Field::ALL.into_iter().find(|f| f.name() == name)
    }
}

/// A complete `latent-edit/v2` parameter set.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EditParams {
    /// Built-in photographic look.
    pub look: Look,
    /// Stops.
    pub exposure: f32,
    /// See [`Field::Temperature`].
    pub temperature: f32,
    /// See [`Field::Tint`].
    pub tint: f32,
    /// See [`Field::Contrast`].
    pub contrast: f32,
    /// See [`Field::Highlights`].
    pub highlights: f32,
    /// See [`Field::Shadows`].
    pub shadows: f32,
    /// See [`Field::Whites`].
    pub whites: f32,
    /// See [`Field::Blacks`].
    pub blacks: f32,
    /// See [`Levels`].
    pub levels: Levels,
    /// See [`ToneCurve`].
    pub curves: ToneCurve,
    /// See [`HslAdjustments`].
    pub hsl: HslAdjustments,
    /// See [`Field::Saturation`].
    pub saturation: f32,
    /// See [`Field::Clarity`].
    pub clarity: f32,
    /// See [`Field::SharpenAmount`].
    pub sharpen_amount: f32,
    /// See [`Field::SharpenRadius`].
    pub sharpen_radius: f32,
    /// See [`Field::SharpenThreshold`].
    pub sharpen_threshold: f32,
    /// See [`Field::LumaNr`].
    pub luma_nr: f32,
    /// See [`Field::ChromaNr`].
    pub chroma_nr: f32,
    /// See [`OpticsParams`].
    pub optics: OpticsParams,
    /// See [`Crop`].
    pub crop: Crop,
}

impl Default for EditParams {
    fn default() -> Self {
        EditParams {
            look: Look::Neutral,
            exposure: 0.0,
            temperature: 0.0,
            tint: 0.0,
            contrast: 0.0,
            highlights: 0.0,
            shadows: 0.0,
            whites: 0.0,
            blacks: 0.0,
            levels: Levels::default(),
            curves: ToneCurve::default(),
            hsl: HslAdjustments::default(),
            saturation: 0.0,
            clarity: 0.0,
            sharpen_amount: 0.0,
            sharpen_radius: 1.0,
            sharpen_threshold: 0.0,
            luma_nr: 0.0,
            chroma_nr: 0.0,
            optics: OpticsParams::default(),
            crop: Crop::default(),
        }
    }
}

/// Errors from parameter parsing.
#[derive(Debug, Clone, PartialEq)]
pub enum ParamError {
    /// Field name not in this schema.
    UnknownField(String),
    /// Value of the wrong JSON shape for the field.
    BadValue {
        /// Field name.
        field: String,
        /// What was wrong.
        detail: String,
    },
    /// The document declared a schema this build does not understand.
    UnsupportedSchema(String),
}

impl std::fmt::Display for ParamError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ParamError::UnknownField(n) => write!(f, "unknown edit field `{n}`"),
            ParamError::BadValue { field, detail } => write!(f, "bad value for `{field}`: {detail}"),
            ParamError::UnsupportedSchema(s) => write!(f, "unsupported edit schema `{s}` (this build reads {EDIT_SCHEMA})"),
        }
    }
}

impl std::error::Error for ParamError {}

#[derive(Serialize, Deserialize)]
struct Document {
    schema: String,
    #[serde(flatten)]
    params: EditParams,
}

impl EditParams {
    /// True when every field is at its neutral default.
    pub fn is_neutral(&self) -> bool {
        *self == EditParams::default()
    }

    /// Clamp every field into range and quantise it (see [`Field`] for ranges).
    pub fn sanitised(self) -> EditParams {
        let s = |v: f32, r: (f32, f32), fallback: f32| {
            if v.is_finite() { q(v.clamp(r.0, r.1)) } else { fallback }
        };
        EditParams {
            look: self.look,
            exposure: s(self.exposure, EXPOSURE_RANGE, 0.0),
            temperature: s(self.temperature, SLIDER_RANGE, 0.0),
            tint: s(self.tint, SLIDER_RANGE, 0.0),
            contrast: s(self.contrast, SLIDER_RANGE, 0.0),
            highlights: s(self.highlights, SLIDER_RANGE, 0.0),
            shadows: s(self.shadows, SLIDER_RANGE, 0.0),
            whites: s(self.whites, SLIDER_RANGE, 0.0),
            blacks: s(self.blacks, SLIDER_RANGE, 0.0),
            levels: self.levels.sanitised(),
            curves: self.curves.sanitised(),
            hsl: self.hsl.sanitised(),
            saturation: s(self.saturation, SLIDER_RANGE, 0.0),
            clarity: s(self.clarity, SLIDER_RANGE, 0.0),
            sharpen_amount: s(self.sharpen_amount, SHARPEN_AMOUNT_RANGE, 0.0),
            sharpen_radius: s(self.sharpen_radius, SHARPEN_RADIUS_RANGE, 1.0),
            sharpen_threshold: s(self.sharpen_threshold, SHARPEN_THRESHOLD_RANGE, 0.0),
            luma_nr: s(self.luma_nr, NR_RANGE, 0.0),
            chroma_nr: s(self.chroma_nr, NR_RANGE, 0.0),
            optics: self.optics.sanitised(),
            crop: self.crop.sanitised(),
        }
    }

    /// The value of one field as JSON (the sync wire representation).
    pub fn get_field(&self, field: Field) -> Value {
        match field {
            Field::Look => Value::String(self.look.name().to_string()),
            Field::Exposure => num(self.exposure),
            Field::Temperature => num(self.temperature),
            Field::Tint => num(self.tint),
            Field::Contrast => num(self.contrast),
            Field::Highlights => num(self.highlights),
            Field::Shadows => num(self.shadows),
            Field::Whites => num(self.whites),
            Field::Blacks => num(self.blacks),
            Field::Levels => serde_json::to_value(self.levels).expect("levels serialise"),
            Field::Curves => serde_json::to_value(self.curves).expect("curves serialise"),
            Field::Hsl => serde_json::to_value(self.hsl).expect("hsl serialises"),
            Field::Saturation => num(self.saturation),
            Field::Clarity => num(self.clarity),
            Field::SharpenAmount => num(self.sharpen_amount),
            Field::SharpenRadius => num(self.sharpen_radius),
            Field::SharpenThreshold => num(self.sharpen_threshold),
            Field::LumaNr => num(self.luma_nr),
            Field::ChromaNr => num(self.chroma_nr),
            Field::Optics => serde_json::to_value(self.optics).expect("optics serialises"),
            Field::Crop => serde_json::to_value(self.crop).expect("crop serialises"),
        }
    }

    /// Set one field from its JSON value, clamping into range. Returns the value actually
    /// stored, which differs from the input when it was clamped or quantised.
    pub fn set_field(&mut self, field: Field, value: &Value) -> Result<Value, ParamError> {
        let bad = |detail: &str| ParamError::BadValue { field: field.name().into(), detail: detail.into() };
        match field {
            Field::Look => {
                let s = value.as_str().ok_or_else(|| bad("expected a look name string"))?;
                self.look = Look::parse(s)
                    .ok_or_else(|| bad("expected one of: neutral, standard, portrait, vivid"))?;
            }
            Field::Levels => {
                let lv: Levels = serde_json::from_value(value.clone()).map_err(|e| bad(&e.to_string()))?;
                self.levels = lv.sanitised();
            }
            Field::Curves => {
                let cv: ToneCurve = serde_json::from_value(value.clone()).map_err(|e| bad(&e.to_string()))?;
                self.curves = cv.sanitised();
            }
            Field::Hsl => {
                let h: HslAdjustments = serde_json::from_value(value.clone()).map_err(|e| bad(&e.to_string()))?;
                self.hsl = h.sanitised();
            }
            Field::Optics => {
                let o: OpticsParams = serde_json::from_value(value.clone()).map_err(|e| bad(&e.to_string()))?;
                self.optics = o.sanitised();
            }
            Field::Crop => {
                let c: Crop = serde_json::from_value(value.clone()).map_err(|e| bad(&e.to_string()))?;
                self.crop = c.sanitised();
            }
            _ => {
                let v = value.as_f64().ok_or_else(|| bad("expected a number"))? as f32;
                if !v.is_finite() {
                    return Err(bad("not finite"));
                }
                match field {
                    Field::Exposure => self.exposure = v,
                    Field::Temperature => self.temperature = v,
                    Field::Tint => self.tint = v,
                    Field::Contrast => self.contrast = v,
                    Field::Highlights => self.highlights = v,
                    Field::Shadows => self.shadows = v,
                    Field::Whites => self.whites = v,
                    Field::Blacks => self.blacks = v,
                    Field::Saturation => self.saturation = v,
                    Field::Clarity => self.clarity = v,
                    Field::SharpenAmount => self.sharpen_amount = v,
                    Field::SharpenRadius => self.sharpen_radius = v,
                    Field::SharpenThreshold => self.sharpen_threshold = v,
                    Field::LumaNr => self.luma_nr = v,
                    Field::ChromaNr => self.chroma_nr = v,
                    Field::Look | Field::Levels | Field::Curves | Field::Hsl | Field::Optics | Field::Crop => unreachable!(),
                }
            }
        }
        *self = self.sanitised();
        Ok(self.get_field(field))
    }

    /// Serialise as a versioned JSON document.
    pub fn to_json(&self) -> String {
        serde_json::to_string(&Document { schema: EDIT_SCHEMA.into(), params: self.sanitised() })
            .expect("params serialise")
    }

    /// Parse a versioned JSON document. Accepts both `latent-edit/v1` (with v2 fields
    /// defaulting to neutral) and `latent-edit/v2`; unknown schemas are refused.
    pub fn from_json(text: &str) -> Result<EditParams, ParamError> {
        let doc: Document = serde_json::from_str(text).map_err(|e| ParamError::BadValue {
            field: "(document)".into(),
            detail: e.to_string(),
        })?;
        if doc.schema != EDIT_SCHEMA && doc.schema != EDIT_SCHEMA_V1 {
            return Err(ParamError::UnsupportedSchema(doc.schema));
        }
        Ok(doc.params.sanitised())
    }

    /// Fields whose values differ between `self` and `other`.
    pub fn diff(&self, other: &EditParams) -> Vec<Field> {
        Field::ALL.into_iter().filter(|f| self.get_field(*f) != other.get_field(*f)).collect()
    }
}

fn num(v: f32) -> Value {
    // Through f64 with the same quantisation, so 0.1f32 serialises as 0.1, not
    // 0.10000000149011612, on every platform.
    let v = (v as f64 * 10_000.0).round() / 10_000.0;
    serde_json::Number::from_f64(v).map(Value::Number).unwrap_or(Value::from(0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn json_round_trip_is_exact() {
        let mut p = EditParams::default();
        p.set_field(Field::Look, &json!("portrait")).unwrap();
        p.set_field(Field::Exposure, &json!(0.1)).unwrap();
        p.set_field(Field::Temperature, &json!(-12.345678)).unwrap();
        p.set_field(Field::Highlights, &json!(-45.5)).unwrap();
        p.set_field(Field::Shadows, &json!(32.25)).unwrap();
        p.set_field(Field::Whites, &json!(15.0)).unwrap();
        p.set_field(Field::Blacks, &json!(-10.0)).unwrap();
        p.set_field(Field::Crop, &json!({"x":0.1,"y":0.2,"w":0.5,"h":0.6})).unwrap();
        let text = p.to_json();
        assert!(text.contains("\"schema\":\"latent-edit/v2\""), "{text}");
        let back = EditParams::from_json(&text).unwrap();
        assert_eq!(back, p);
        assert_eq!(back.get_field(Field::Look), json!("portrait"));
        assert_eq!(back.get_field(Field::Exposure), json!(0.1));
        assert_eq!(back.get_field(Field::Temperature), json!(-12.3457));
        assert_eq!(back.get_field(Field::Highlights), json!(-45.5));
        assert_eq!(back.get_field(Field::Shadows), json!(32.25));
    }

    #[test]
    fn v1_documents_read_cleanly_with_neutral_v2_defaults() {
        let v1 = r#"{"schema":"latent-edit/v1","exposure":0.5,"temperature":10,"tint":0,"contrast":15,"saturation":-5,"crop":{"x":0,"y":0,"w":1,"h":1}}"#;
        let p = EditParams::from_json(v1).unwrap();
        assert_eq!(p.look, Look::Neutral);
        assert_eq!(p.exposure, 0.5);
        assert_eq!(p.temperature, 10.0);
        assert_eq!(p.contrast, 15.0);
        assert_eq!(p.highlights, 0.0);
        assert_eq!(p.shadows, 0.0);
        assert_eq!(p.whites, 0.0);
        assert_eq!(p.blacks, 0.0);
        assert_eq!(p.saturation, -5.0);
    }

    #[test]
    fn out_of_range_values_are_clamped_and_reported() {
        let mut p = EditParams::default();
        assert_eq!(p.set_field(Field::Exposure, &json!(9.0)).unwrap(), json!(5.0));
        assert_eq!(p.set_field(Field::Saturation, &json!(-400)).unwrap(), json!(-100.0));
        assert_eq!(p.set_field(Field::Highlights, &json!(250)).unwrap(), json!(100.0));
        assert_eq!(p.set_field(Field::Blacks, &json!(-250)).unwrap(), json!(-100.0));
        assert!(p.set_field(Field::Look, &json!("cinematic")).is_err());
        let c = p.set_field(Field::Crop, &json!({"x":0.9,"y":0.0,"w":0.5,"h":0.001})).unwrap();
        let c: Crop = serde_json::from_value(c).unwrap();
        assert!(c.x + c.w <= 1.0 + 1e-6 && c.h >= MIN_CROP);
        assert!(p.set_field(Field::Tint, &json!("warm")).is_err());
    }

    #[test]
    fn unknown_schema_is_refused() {
        assert!(matches!(
            EditParams::from_json(r#"{"schema":"latent-edit/v9","exposure":1}"#),
            Err(ParamError::UnsupportedSchema(_))
        ));
    }

    #[test]
    fn field_names_round_trip_and_diff_reports_changed_fields() {
        for f in Field::ALL {
            assert_eq!(Field::parse(f.name()), Some(f));
        }
        let a = EditParams::default();
        let mut b = a;
        b.look = Look::Vivid;
        b.contrast = 20.0;
        b.highlights = -30.0;
        b.crop.w = 0.5;
        assert_eq!(
            a.diff(&b),
            vec![Field::Look, Field::Contrast, Field::Highlights, Field::Crop]
        );
    }

    #[test]
    fn every_look_matrix_preserves_neutral_greys() {
        for look in Look::ALL {
            let m = look.profile().matrix;
            for (r, row) in m.iter().enumerate() {
                let sum: f32 = row.iter().sum();
                assert!((sum - 1.0).abs() < 1e-5, "{look:?} row {r} sums to {sum}");
            }
        }
    }
}
