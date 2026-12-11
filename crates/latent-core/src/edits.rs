//! The edit parameter model.
//!
//! This module is deliberately in `latent-core` and deliberately free of any rendering,
//! storage or UI concern: it is the *definition* of what an edit is. Spec section 3
//! requires the iPhone app to reuse the same parameter semantics as the desktop, and spec
//! section 10 requires both platforms to use "the same graph and parameter definitions", so
//! the single source of truth for ranges, defaults, identity and clamping lives here and is
//! consumed by `latent-color` (which applies them), `latent-catalog` (which stores them as
//! plain columns) and both shells (which present them).
//!
//! ## Semantics, precisely
//!
//! Parameters are normalised to `-1..=1` (or stops, for exposure) so that a slider position
//! means the same thing on every platform and in every stored edit, forever. The application
//! order is fixed and documented on [`EditState`]; changing it is a schema-version bump, not a
//! silent edit.
//!
//! Every parameter is *reversible and re-appliable from the original*: edits are parameters,
//! never baked pixels, which is what makes non-destructive editing and before/after viewing
//! possible (spec section 2).
//!
//! ## What these are not
//!
//! They are not a claim of equivalence to any proprietary editor's sliders. A `contrast` of
//! +0.5 here is defined by the formulae in `latent-color`, documented there, and nothing more.

/// Version of the parameter semantics below.
///
/// Bump this whenever a parameter's *meaning* changes (not merely when a parameter is added:
/// added columns default to identity, so old edits stay valid). Stored with every edit row so
/// a render can be reproduced or invalidated (spec section 5: "Record deterministic processing
/// versions with edits").
pub const EDIT_SCHEMA_VERSION: u32 = 1;

/// Inclusive range shared by every normalised slider parameter.
pub const PARAM_RANGE: (f32, f32) = (-1.0, 1.0);

/// Exposure range in stops. Wider than the normalised range because stops are meaningful
/// and photographers expect at least +/-5.
pub const EXPOSURE_RANGE_STOPS: (f32, f32) = (-5.0, 5.0);

/// Strength of the temperature gain at the ends of the slider, in working-space channel
/// multipliers. Chosen so that +1.0 is an unmistakably warm shift without leaving the
/// range where a working-space gain stays believable.
pub const TEMPERATURE_GAIN: f32 = 0.35;

/// Strength of the tint gain at the ends of the slider.
pub const TINT_GAIN: f32 = 0.25;

/// Contrast exponent swing at the ends of the slider: `gamma = 1 + CONTRAST_GAMMA_SWING * c`.
pub const CONTRAST_GAMMA_SWING: f32 = 0.75;

/// A normalised crop rectangle in image space.
///
/// Coordinates are fractions of the *uncropped* image, origin at the top-left, y down. They
/// are stored unnormalised-agnostic: [`CropRect::clamped`] is what rendering uses, so a
/// stored edit that drifted out of range can never produce an empty or inverted image.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CropRect {
    /// Left edge, as a fraction of width.
    pub x: f32,
    /// Top edge, as a fraction of height.
    pub y: f32,
    /// Width, as a fraction of width.
    pub width: f32,
    /// Height, as a fraction of height.
    pub height: f32,
}

impl CropRect {
    /// The whole image.
    pub fn full() -> Self {
        CropRect {
            x: 0.0,
            y: 0.0,
            width: 1.0,
            height: 1.0,
        }
    }

    /// True when the crop covers the whole image within epsilon.
    pub fn is_full(&self) -> bool {
        let f = CropRect::full();
        (self.x - f.x).abs() + (self.y - f.y).abs() + (self.width - f.width).abs()
            + (self.height - f.height).abs()
            < 1e-4
    }

    /// Smallest crop that will not produce a zero-pixel image.
    pub const MIN_SIZE: f32 = 1.0 / 4096.0;

    /// Clamp into the image and enforce a minimum size, keeping the top-left fixed where
    /// possible. Never returns an empty or inverted rectangle.
    pub fn clamped(&self) -> CropRect {
        // Non-finite input (a corrupt row, a buggy client) becomes "no crop" rather than
        // propagating NaN into pixel arithmetic, where it would surface as an empty image.
        let sane = |v: f32, fallback: f32| if v.is_finite() { v } else { fallback };
        // Size first, then position: clamping the size into [MIN, 1] guarantees there is
        // always room to place the top-left, so the position clamp can never collapse the
        // rectangle back to zero (which is what happened when a stored crop sat exactly on
        // the bottom-right corner).
        let width = sane(self.width, 1.0).clamp(CropRect::MIN_SIZE, 1.0);
        let height = sane(self.height, 1.0).clamp(CropRect::MIN_SIZE, 1.0);
        let x = sane(self.x, 0.0).clamp(0.0, 1.0 - width);
        let y = sane(self.y, 0.0).clamp(0.0, 1.0 - height);
        CropRect {
            x,
            y,
            width,
            height,
        }
    }

    /// Pixel rectangle for an image of `width` x `height`, inclusive-exclusive and clamped,
    /// with both dimensions at least 1.
    pub fn pixel_rect(&self, width: u32, height: u32) -> (u32, u32, u32, u32) {
        let c = self.clamped();
        let x0 = (c.x * width as f32).floor() as u32;
        let y0 = (c.y * height as f32).floor() as u32;
        let x1 = ((c.x + c.width) * width as f32).ceil() as u32;
        let y1 = ((c.y + c.height) * height as f32).ceil() as u32;
        let x0 = x0.min(width.saturating_sub(1));
        let y0 = y0.min(height.saturating_sub(1));
        let x1 = x1.max(x0 + 1).min(width);
        let y1 = y1.max(y0 + 1).min(height);
        (x0, y0, x1 - x0, y1 - y0)
    }
}

impl Default for CropRect {
    fn default() -> Self {
        CropRect::full()
    }
}

/// A complete, storable, reproducible edit state.
///
/// Application order, fixed by this struct's documentation and relied upon by stored edits:
///
/// 1. crop (geometry; commutes with the per-pixel stages, applied first so downstream work
///    is only done on pixels that will be kept),
/// 2. `exposure_stops` as a scene-linear gain,
/// 3. `temperature` / `tint` as working-space channel gains (a documented approximation of a
///    decode-time white balance; see `latent-color::apply_white_balance`),
/// 4. reference-white normalisation and the tone curve, with `contrast` as a pivot gamma,
/// 5. `saturation` about luminance in display-linear light,
/// 6. the colour-managed transform to the output profile.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EditState {
    /// Semantics version this state was written under.
    pub schema_version: u32,
    /// Exposure offset in stops, applied as `2^stops` in scene-linear light.
    pub exposure_stops: f32,
    /// White balance temperature, -1 (cool) .. +1 (warm).
    pub temperature: f32,
    /// White balance tint, -1 (green) .. +1 (magenta).
    pub tint: f32,
    /// Contrast, -1 .. +1, as a pivot gamma about 18% display-linear.
    pub contrast: f32,
    /// Saturation, -1 .. +1, as a chroma scale about luminance.
    pub saturation: f32,
    /// Crop rectangle in image space.
    pub crop: CropRect,
    /// Whether the crop applies. Kept separate from the rectangle so a user can park a
    /// crop, switch it off to compare, and switch it back without losing it.
    pub crop_enabled: bool,
}

impl Default for EditState {
    fn default() -> Self {
        EditState::identity()
    }
}

impl EditState {
    /// The no-op edit.
    pub fn identity() -> Self {
        EditState {
            schema_version: EDIT_SCHEMA_VERSION,
            exposure_stops: 0.0,
            temperature: 0.0,
            tint: 0.0,
            contrast: 0.0,
            saturation: 0.0,
            crop: CropRect::full(),
            crop_enabled: false,
        }
    }

    /// True when applying this state is a no-op.
    pub fn is_identity(&self) -> bool {
        let i = EditState::identity();
        (self.exposure_stops - i.exposure_stops).abs() < 1e-6
            && (self.temperature - i.temperature).abs() < 1e-6
            && (self.tint - i.tint).abs() < 1e-6
            && (self.contrast - i.contrast).abs() < 1e-6
            && (self.saturation - i.saturation).abs() < 1e-6
            && (!self.crop_enabled || self.crop.is_full())
    }

    /// Clamp every parameter into its documented range.
    ///
    /// Applied on every write path, so a corrupt row or a buggy client cannot store a value
    /// the renderer has not been designed for.
    pub fn clamped(&self) -> EditState {
        let c = |v: f32| v.clamp(PARAM_RANGE.0, PARAM_RANGE.1);
        EditState {
            schema_version: self.schema_version,
            exposure_stops: self
                .exposure_stops
                .clamp(EXPOSURE_RANGE_STOPS.0, EXPOSURE_RANGE_STOPS.1),
            temperature: c(self.temperature),
            tint: c(self.tint),
            contrast: c(self.contrast),
            saturation: c(self.saturation),
            crop: self.crop,
            crop_enabled: self.crop_enabled,
        }
    }

    /// The contrast exponent this state implies, exposed so tests and diagnostics can name
    /// the actual curve rather than the slider position.
    pub fn contrast_gamma(&self) -> f32 {
        1.0 + CONTRAST_GAMMA_SWING * self.contrast.clamp(PARAM_RANGE.0, PARAM_RANGE.1)
    }

    /// Saturation as a chroma multiplier in 0..=2.
    pub fn saturation_factor(&self) -> f32 {
        1.0 + self.saturation.clamp(PARAM_RANGE.0, PARAM_RANGE.1)
    }

    /// One-line description for logs, reports and the UI's reset confirmation.
    pub fn describe(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if self.exposure_stops.abs() > 1e-6 {
            parts.push(format!("exposure {:+.2} stops", self.exposure_stops));
        }
        if self.temperature.abs() > 1e-6 {
            parts.push(format!("temperature {:+.2}", self.temperature));
        }
        if self.tint.abs() > 1e-6 {
            parts.push(format!("tint {:+.2}", self.tint));
        }
        if self.contrast.abs() > 1e-6 {
            parts.push(format!("contrast {:+.2}", self.contrast));
        }
        if self.saturation.abs() > 1e-6 {
            parts.push(format!("saturation {:+.2}", self.saturation));
        }
        if self.crop_enabled && !self.crop.is_full() {
            let (x, y, w, h) = (self.crop.x, self.crop.y, self.crop.width, self.crop.height);
            parts.push(format!("crop ({x:.3}, {y:.3}, {w:.3}x{h:.3})"));
        }
        if parts.is_empty() {
            "no adjustments".to_string()
        } else {
            parts.join(", ")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_is_a_no_op_and_says_so() {
        let e = EditState::identity();
        assert!(e.is_identity());
        assert_eq!(e.clamped(), e);
        assert_eq!(e.describe(), "no adjustments");
        assert_eq!(e.schema_version, EDIT_SCHEMA_VERSION);
    }

    #[test]
    fn a_full_image_crop_counts_as_identity() {
        let e = EditState {
            crop: CropRect::full(),
            crop_enabled: true,
            ..EditState::identity()
        };
        assert!(e.is_identity(), "a full-frame crop changes nothing");
    }

    #[test]
    fn parameters_are_clamped_into_their_documented_ranges() {
        let wild = EditState {
            exposure_stops: 42.0,
            temperature: -7.0,
            tint: 3.0,
            contrast: 99.0,
            saturation: -12.0,
            ..EditState::identity()
        };
        let c = wild.clamped();
        assert_eq!(c.exposure_stops, EXPOSURE_RANGE_STOPS.1);
        assert_eq!(c.temperature, PARAM_RANGE.0);
        assert_eq!(c.tint, PARAM_RANGE.1);
        assert_eq!(c.contrast, PARAM_RANGE.1);
        assert_eq!(c.saturation, PARAM_RANGE.0);
        // Clamping is idempotent.
        assert_eq!(c.clamped(), c);
    }

    #[test]
    fn derived_curve_values_follow_the_slider_monotonically() {
        let mut prev_gamma = 0.0;
        let mut prev_sat = 0.0;
        for i in 0..=20 {
            let v = -1.0 + i as f32 / 10.0;
            let e = EditState {
                contrast: v,
                saturation: v,
                ..EditState::identity()
            };
            let g = e.contrast_gamma();
            let s = e.saturation_factor();
            assert!(g > prev_gamma, "contrast gamma not monotonic at {v}");
            assert!(s > prev_sat || i == 0, "saturation factor not monotonic at {v}");
            prev_gamma = g;
            prev_sat = s;
        }
        // Endpoints are the documented swing.
        assert_eq!(
            EditState {
                contrast: 1.0,
                ..EditState::identity()
            }
            .contrast_gamma(),
            1.0 + CONTRAST_GAMMA_SWING
        );
        assert_eq!(
            EditState {
                saturation: -1.0,
                ..EditState::identity()
            }
            .saturation_factor(),
            0.0,
            "saturation -1 must be full monochrome"
        );
    }

    #[test]
    fn crop_clamping_never_produces_an_empty_or_inverted_rectangle() {
        let cases = [
            CropRect { x: -0.5, y: -0.5, width: 3.0, height: 3.0 },
            CropRect { x: 0.9, y: 0.9, width: 0.5, height: 0.5 },
            CropRect { x: 1.0, y: 1.0, width: 0.0, height: 0.0 },
            CropRect { x: 0.5, y: 0.5, width: -0.2, height: -0.2 },
            CropRect { x: f32::NAN, y: 0.2, width: 0.5, height: 0.5 },
        ];
        for c in cases {
            let cl = c.clamped();
            assert!(cl.width > 0.0 && cl.height > 0.0, "{c:?} clamped to {cl:?}");
            assert!(cl.x >= 0.0 && cl.y >= 0.0);
            assert!(cl.x + cl.width <= 1.0 + 1e-6, "{cl:?} exceeds the right edge");
            assert!(cl.y + cl.height <= 1.0 + 1e-6, "{cl:?} exceeds the bottom edge");
            let (px, py, pw, ph) = cl.pixel_rect(8152, 5432);
            assert!(pw >= 1 && ph >= 1, "{cl:?} produced an empty pixel rect");
            assert!(px + pw <= 8152 && py + ph <= 5432);
        }
    }

    #[test]
    fn pixel_rects_cover_the_expected_area() {
        let half = CropRect { x: 0.25, y: 0.25, width: 0.5, height: 0.5 };
        assert_eq!(half.pixel_rect(100, 100), (25, 25, 50, 50));
        assert_eq!(CropRect::full().pixel_rect(100, 100), (0, 0, 100, 100));
        // Rounding must never drop the last row or column.
        let odd = CropRect { x: 0.0, y: 0.0, width: 1.0, height: 1.0 };
        assert_eq!(odd.pixel_rect(33, 17), (0, 0, 33, 17));
    }

    #[test]
    fn describe_names_every_non_default_parameter() {
        let e = EditState {
            exposure_stops: 1.5,
            temperature: -0.25,
            tint: 0.0,
            contrast: 0.5,
            saturation: 0.0,
            crop: CropRect { x: 0.1, y: 0.2, width: 0.8, height: 0.6 },
            crop_enabled: true,
            ..EditState::identity()
        };
        let d = e.describe();
        assert!(d.contains("exposure +1.50 stops"), "{d}");
        assert!(d.contains("temperature -0.25"), "{d}");
        assert!(d.contains("contrast +0.50"), "{d}");
        assert!(d.contains("crop"), "{d}");
        assert!(!d.contains("tint"), "a zero tint must not be listed: {d}");
        assert!(!d.contains("saturation"), "a zero saturation must not be listed: {d}");
    }
}
