//! The edit parameter model, schema `latent-edit/v1`.
//!
//! This is the single definition of what an edit *means*, shared by the iPhone app, the
//! Mac sync endpoint and (after reconciliation, see
//! `docs/decisions/0005-edit-params-v1.md`) the desktop renderer. Every field has:
//!
//! * a stable wire name (used in sync operations and stored JSON),
//! * a documented unit and range (values outside it are clamped, never rejected silently:
//!   [`EditParams::set_field`] reports the clamped value it actually stored),
//! * a neutral default that renders identically to "no edit".
//!
//! Parameters are *values*, not a history: the order in which a photographer touched the
//! controls has no effect on the result (spec §5, "edit in ANY order"). The fixed
//! application order lives in [`crate::render`].

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Schema identifier written into every serialised parameter set.
pub const EDIT_SCHEMA: &str = "latent-edit/v1";

/// Exposure range in stops.
pub const EXPOSURE_RANGE: (f32, f32) = (-5.0, 5.0);
/// Temperature / tint / contrast / saturation slider range.
pub const SLIDER_RANGE: (f32, f32) = (-100.0, 100.0);
/// Smallest crop edge, as a fraction of the full frame.
pub const MIN_CROP: f32 = 0.02;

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
    /// Exposure in stops, applied as a linear gain of 2^ev on scene-linear light.
    Exposure,
    /// White balance temperature, -100..100. +1 = the assumed illuminant moved one mired
    /// bluer, so the image renders warmer (same direction as a Kelvin slider).
    Temperature,
    /// White balance tint, -100..100. Positive renders more magenta.
    Tint,
    /// Contrast, -100..100, a luminance power curve pivoting at 18% grey.
    Contrast,
    /// Saturation, -100..100; -100 is monochrome.
    Saturation,
    /// Crop rectangle (one atomic field: x/y/w/h never merge independently).
    Crop,
}

impl Field {
    /// Every field, in wire order.
    pub const ALL: [Field; 6] = [
        Field::Exposure,
        Field::Temperature,
        Field::Tint,
        Field::Contrast,
        Field::Saturation,
        Field::Crop,
    ];

    /// Stable wire name.
    pub fn name(self) -> &'static str {
        match self {
            Field::Exposure => "exposure",
            Field::Temperature => "temperature",
            Field::Tint => "tint",
            Field::Contrast => "contrast",
            Field::Saturation => "saturation",
            Field::Crop => "crop",
        }
    }

    /// Parse a wire name.
    pub fn parse(name: &str) -> Option<Field> {
        Field::ALL.into_iter().find(|f| f.name() == name)
    }
}

/// A complete `latent-edit/v1` parameter set.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EditParams {
    /// Stops.
    pub exposure: f32,
    /// See [`Field::Temperature`].
    pub temperature: f32,
    /// See [`Field::Tint`].
    pub tint: f32,
    /// See [`Field::Contrast`].
    pub contrast: f32,
    /// See [`Field::Saturation`].
    pub saturation: f32,
    /// See [`Crop`].
    pub crop: Crop,
}

impl Default for EditParams {
    fn default() -> Self {
        EditParams {
            exposure: 0.0,
            temperature: 0.0,
            tint: 0.0,
            contrast: 0.0,
            saturation: 0.0,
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
        let s = |v: f32, r: (f32, f32)| if v.is_finite() { q(v.clamp(r.0, r.1)) } else { 0.0 };
        EditParams {
            exposure: s(self.exposure, EXPOSURE_RANGE),
            temperature: s(self.temperature, SLIDER_RANGE),
            tint: s(self.tint, SLIDER_RANGE),
            contrast: s(self.contrast, SLIDER_RANGE),
            saturation: s(self.saturation, SLIDER_RANGE),
            crop: self.crop.sanitised(),
        }
    }

    /// The value of one field as JSON (the sync wire representation).
    pub fn get_field(&self, field: Field) -> Value {
        match field {
            Field::Exposure => num(self.exposure),
            Field::Temperature => num(self.temperature),
            Field::Tint => num(self.tint),
            Field::Contrast => num(self.contrast),
            Field::Saturation => num(self.saturation),
            Field::Crop => serde_json::to_value(self.crop).expect("crop serialises"),
        }
    }

    /// Set one field from its JSON value, clamping into range. Returns the value actually
    /// stored, which differs from the input when it was clamped or quantised.
    pub fn set_field(&mut self, field: Field, value: &Value) -> Result<Value, ParamError> {
        let bad = |detail: &str| ParamError::BadValue { field: field.name().into(), detail: detail.into() };
        match field {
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
                    Field::Saturation => self.saturation = v,
                    Field::Crop => unreachable!(),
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

    /// Parse a versioned JSON document. Unknown schemas are refused rather than guessed.
    pub fn from_json(text: &str) -> Result<EditParams, ParamError> {
        let doc: Document = serde_json::from_str(text).map_err(|e| ParamError::BadValue {
            field: "(document)".into(),
            detail: e.to_string(),
        })?;
        if doc.schema != EDIT_SCHEMA {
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
        p.set_field(Field::Exposure, &json!(0.1)).unwrap();
        p.set_field(Field::Temperature, &json!(-12.345678)).unwrap();
        p.set_field(Field::Crop, &json!({"x":0.1,"y":0.2,"w":0.5,"h":0.6})).unwrap();
        let text = p.to_json();
        assert!(text.contains("\"schema\":\"latent-edit/v1\""), "{text}");
        let back = EditParams::from_json(&text).unwrap();
        assert_eq!(back, p);
        assert_eq!(back.get_field(Field::Exposure), json!(0.1));
        assert_eq!(back.get_field(Field::Temperature), json!(-12.3457));
    }

    #[test]
    fn out_of_range_values_are_clamped_and_reported() {
        let mut p = EditParams::default();
        assert_eq!(p.set_field(Field::Exposure, &json!(9.0)).unwrap(), json!(5.0));
        assert_eq!(p.set_field(Field::Saturation, &json!(-400)).unwrap(), json!(-100.0));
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
        b.contrast = 20.0;
        b.crop.w = 0.5;
        assert_eq!(a.diff(&b), vec![Field::Contrast, Field::Crop]);
    }
}
