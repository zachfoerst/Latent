//! The scene-referred -> display-referred mapping (tone curve).
//!
//! This is the step the specification insists is *not* colour management: ACEScg is a
//! scene-linear space and "is not itself a finished photographic look or a display
//! profile" (spec section 5). Something has to decide what display value corresponds to
//! a given amount of scene light, and in phase 1 that decision is a small, explicit,
//! documented curve rather than a full ACES RRT/ODT.
//!
//! ## What phase 1 actually implements
//!
//! `Latent Neutral Display Transform v1`, in order:
//!
//! 1. **Exposure gain** — `2^exposure_stops / reference_white`. The reference white
//!    normally comes from [`crate::exposure`], so a normally exposed frame lands with
//!    its 18% grey where a display expects it.
//! 2. **Luminance-based highlight roll-off** — the gain is applied by scaling RGB by a
//!    ratio derived from *luminance*, not by tone mapping each channel independently.
//!    Per-channel curves desaturate and hue-shift blown highlights; scaling by
//!    `tone(Y)/Y` preserves the channel ratios, so hue and saturation survive.
//! 3. **Soft shoulder** — above [`DisplayTransform::shoulder_start`] an exponential
//!    compression asymptotes towards 1.0. It is C1-continuous with the linear section
//!    and strictly monotonic, so there is no visible band at the knee and no overshoot.
//! 4. **Clamp to [0, 1]** — the one deliberate clip in the pipeline. Everything upstream
//!    keeps out-of-range values, as spec section 5 requires.
//!
//! After this, [`crate::cms::Transform`] does the actual colour management to the
//! display profile.
//!
//! ## What it does not do
//!
//! There is no gamut mapping (out-of-gamut colours are clipped per channel by the
//! display transform), no filmic contrast S-curve, no creative look, and no hue
//! preservation logic beyond the luminance scaling. Those belong to the ACES RRT/ODT
//! work in the backlog. Nothing here claims to match a Capture One or Lightroom look.

use latent_core::image::ImageRgbF32;

use crate::spaces::acescg_luma;

/// Identity and version of the phase-1 display transform, recorded with renders.
pub const DISPLAY_TRANSFORM_NAME: &str = "Latent Neutral Display Transform v1";

/// White balance as working-space channel gains.
///
/// `temperature` in -1..=1 moves from cool to warm by scaling red up and blue down (and
/// vice versa); `tint` moves from green to magenta by scaling green against the other two.
///
/// This is a working-space approximation of a white balance, applied after the camera
/// matrix rather than at decode time through LibRaw's `user_mul`. The decode-time form is
/// the physically correct place for it (spec section 5 puts white balance before the
/// camera->working-space transform); it is not used here because it would require
/// re-decoding the RAW for every slider move, and no decode cache exists yet. For the
/// moderate adjustments a working-space gain is a close approximation; the difference grows
/// with extreme shifts, which is recorded in the render report's edit list and tracked in
/// the backlog (P2-9).
pub fn white_balance_gains(temperature: f32, tint: f32) -> [f32; 3] {
    let t = temperature.clamp(crate::edits_params::PARAM_RANGE.0, crate::edits_params::PARAM_RANGE.1);
    let g = tint.clamp(crate::edits_params::PARAM_RANGE.0, crate::edits_params::PARAM_RANGE.1);
    let warm = crate::edits_params::TEMPERATURE_GAIN * t;
    let magenta = crate::edits_params::TINT_GAIN * g;
    [
        (1.0 + warm) * (1.0 + 0.4 * magenta),
        1.0 - magenta,
        (1.0 - warm) * (1.0 + 0.4 * magenta),
    ]
}

/// Anchor for the contrast pivot and (when enabled) any mid-tone lift: 18% grey.
const MID_ANCHOR: f32 = 0.18;

/// Luminance at which the highlight shoulder begins, in display-referred units.
///
/// 0.75 leaves the whole usable mid-tone range strictly linear and starts compressing
/// only where a display is about to run out of headroom.
pub const DEFAULT_SHOULDER_START: f32 = 0.75;

/// Below this, a reference white is treated as "no signal" and the gain is clamped so a
/// near-black frame cannot produce an absurd multiplier.
const MIN_REFERENCE_WHITE: f32 = 1e-4;

/// Scene-referred to display-referred mapping parameters.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DisplayTransform {
    /// User-facing exposure offset in stops. Phase 1 defaults to 0; the control arrives
    /// with the editing milestone.
    pub exposure_stops: f32,
    /// Working-space luminance that should map to display white. 1.0 means "no
    /// normalisation" — sensor saturation is display white.
    pub reference_white: f32,
    /// Display-referred level at which the highlight shoulder starts.
    pub shoulder_start: f32,
    /// Contrast, -1..=1, as a pivot gamma about 18% display-linear applied between the
    /// exposure gain and the highlight shoulder. Positive darkens below the pivot and
    /// brightens above it; negative flattens. The exponent is
    /// `1 + CONTRAST_GAMMA_SWING * contrast`.
    pub contrast: f32,
}

impl Default for DisplayTransform {
    fn default() -> Self {
        DisplayTransform {
            exposure_stops: 0.0,
            reference_white: 1.0,
            shoulder_start: DEFAULT_SHOULDER_START,
            contrast: 0.0,
        }
    }
}

/// What happened during [`DisplayTransform::apply`], for diagnostics and tests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ToneStats {
    /// Samples that were clamped at the top because they exceeded display white.
    pub clipped_high: usize,
    /// Samples that were clamped at zero (negative scene light, e.g. demosaic ringing).
    pub clipped_low: usize,
    /// Total samples processed (`pixels * 3`).
    pub total_samples: usize,
}

impl ToneStats {
    /// Fraction of samples that clipped, as a percentage.
    pub fn clipped_percent(&self) -> f64 {
        if self.total_samples == 0 {
            return 0.0;
        }
        100.0 * (self.clipped_high + self.clipped_low) as f64 / self.total_samples as f64
    }
}

impl DisplayTransform {
    /// Build a transform that normalises `reference_white` to display white.
    pub fn with_reference_white(reference_white: f32) -> Self {
        DisplayTransform {
            reference_white,
            ..Default::default()
        }
    }

    /// The linear gain applied before the shoulder.
    pub fn gain(&self) -> f32 {
        2f32.powf(self.exposure_stops) / self.reference_white.max(MIN_REFERENCE_WHITE)
    }

    /// The contrast pivot gamma, in isolation: display-referred in, display-referred out.
    ///
    /// `MID * (x / MID)^gamma` above a small floor, and a linear segment through the origin
    /// below it, so a gamma above 1 cannot give an infinite slope at zero and amplify sensor
    /// noise. Fixes black exactly; values above the pivot rise, below it fall, which is what
    /// "contrast" means here.
    pub fn contrast_curve(&self, x: f32) -> f32 {
        let gamma =
            1.0 + crate::edits_params::CONTRAST_GAMMA_SWING * self.contrast.clamp(-1.0, 1.0);
        if !(x > 0.0) || (gamma - 1.0).abs() < 1e-6 {
            return x;
        }
        const FLOOR: f32 = 0.004;
        if x < FLOOR {
            let at_floor = MID_ANCHOR * (FLOOR / MID_ANCHOR).powf(gamma);
            return x * (at_floor / FLOOR);
        }
        MID_ANCHOR * (x / MID_ANCHOR).powf(gamma)
    }

    /// The highlight roll-off, in isolation.
    ///
    /// `x` is display-referred luminance *after* the exposure gain. The curve is the
    /// identity up to [`DisplayTransform::shoulder_start`], then
    /// `s + k(1 - e^(-(x-s)/k))` with `k = 1 - s`, which is C1 at the knee and
    /// asymptotes to 1.0 without ever exceeding it.
    pub fn shoulder(&self, x: f32) -> f32 {
        if !x.is_finite() {
            return if x.is_nan() { 0.0 } else if x > 0.0 { 1.0 } else { 0.0 };
        }
        let s = self.shoulder_start.clamp(0.0, 1.0);
        if x <= s {
            return x;
        }
        let k = 1.0 - s;
        if k <= f32::EPSILON {
            return 1.0;
        }
        s + k * (1.0 - (-(x - s) / k).exp())
    }

    /// Map a scene-linear working-space image to display-referred linear values in place.
    ///
    /// The buffer is overwritten: the caller keeps the scene-linear master separately if
    /// it needs to re-render with different parameters.
    pub fn apply(&self, img: &mut ImageRgbF32) -> ToneStats {
        self.apply_adjusted(img.data_mut(), [1.0; 3], 1.0)
    }

    /// Tone map in place with white-balance gains and a saturation factor applied.
    pub fn apply_adjusted(&self, data: &mut [f32], gains: [f32; 3], saturation: f32) -> ToneStats {
        let mut stats = ToneStats::default();
        for px in data.chunks_exact_mut(3) {
            self.tone_pixel(px, gains, saturation, &mut stats);
        }
        stats
    }

    /// Tone map `src` into `dst`, both tightly packed RGB float triplets of equal length.
    ///
    /// This exists so the display path can work in bands: a full-size scene-linear copy is
    /// about 576 MB at 48 MP, and banding keeps the extra allocation at a few tens of
    /// megabytes regardless of image size (spec section 6). `src` and `dst` must not
    /// overlap; use [`DisplayTransform::apply`] for the in-place case.
    ///
    /// The per-pixel maths is shared with [`DisplayTransform::apply`] via
    /// [`DisplayTransform::tone_pixel`], so banded and whole-image rendering cannot drift.
    pub fn apply_slice(
        &self,
        src: &[f32],
        dst: &mut [f32],
        gains: [f32; 3],
        saturation: f32,
    ) -> ToneStats {
        let mut stats = ToneStats::default();
        for (s, d) in src.chunks_exact(3).zip(dst.chunks_exact_mut(3)) {
            d.copy_from_slice(s);
            self.tone_pixel(d, gains, saturation, &mut stats);
        }
        stats
    }

    /// The tone curve for one pixel, in place.
    ///
    /// The output must end up with luminance `shoulder(y * gain)` while keeping the channel
    /// ratios, so the multiplier is `gain * (shoulder(yn) / yn)`. Dropping the `gain` factor
    /// is a subtle bug that was actually made here once: below the knee `shoulder(yn)/yn` is
    /// exactly 1.0, so the exposure would silently not be applied at all.
    fn tone_pixel(
        &self,
        px: &mut [f32],
        gains: [f32; 3],
        saturation: f32,
        stats: &mut ToneStats,
    ) {
        let luma = acescg_luma();
        let gain = self.gain();
        stats.total_samples += 3;
        px[0] *= gains[0];
        px[1] *= gains[1];
        px[2] *= gains[2];
        let y = luma[0] * px[0] + luma[1] * px[1] + luma[2] * px[2];
        let yn = y * gain;
        // For yn at or below zero the shoulder is the identity, so plain gain is correct
        // (and avoids dividing by zero).
        let scale = if yn > 1e-6 {
            gain * (self.shoulder(self.contrast_curve(yn)) / yn)
        } else {
            gain
        };
        let v0 = px[0] * scale;
        let v1 = px[1] * scale;
        let v2 = px[2] * scale;
        // Saturation scales chroma about the pixel's own display luminance, after the tone
        // curve, so it acts on display-referred light the way a photographer expects a
        // saturation slider to. A factor of 0 collapses onto the luminance (monochrome).
        let yl = luma[0] * v0 + luma[1] * v1 + luma[2] * v2;
        for (c, v) in px.iter_mut().zip([v0, v1, v2]) {
            let v = yl + (v - yl) * saturation;
            if v > 1.0 {
                stats.clipped_high += 1;
                *c = 1.0;
            } else if !(v > 0.0) {
                // Catches negatives and NaN alike; both are "at or below black".
                if v < 0.0 {
                    stats.clipped_low += 1;
                }
                *c = 0.0;
            } else {
                *c = v;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flat(w: u32, h: u32, rgb: [f32; 3]) -> ImageRgbF32 {
        let mut img = ImageRgbF32::new(w, h);
        for px in img.data_mut().chunks_exact_mut(3) {
            px.copy_from_slice(&rgb);
        }
        img
    }

    #[test]
    fn shoulder_is_the_identity_below_the_knee() {
        let t = DisplayTransform::default();
        for x in [0.0f32, 0.1, 0.5, 0.75] {
            assert_eq!(t.shoulder(x), x, "x = {x} should pass through unchanged");
        }
    }

    #[test]
    fn shoulder_is_c1_continuous_at_the_knee() {
        let t = DisplayTransform::default();
        let s = t.shoulder_start;
        let h = 1e-4;
        let slope_below = (t.shoulder(s) - t.shoulder(s - h)) / h;
        let slope_above = (t.shoulder(s + h) - t.shoulder(s)) / h;
        assert!(
            (slope_below - 1.0).abs() < 1e-2,
            "slope below the knee is {slope_below}, expected 1"
        );
        assert!(
            (slope_above - 1.0).abs() < 1e-2,
            "slope above the knee is {slope_above}, expected ~1 (a visible band would show here)"
        );
    }

    #[test]
    fn shoulder_is_monotonic_and_bounded_by_one() {
        let t = DisplayTransform::default();
        let mut prev = f32::NEG_INFINITY;
        let mut x = 0.0f32;
        while x < 64.0 {
            let y = t.shoulder(x);
            assert!(
                y >= prev,
                "shoulder is not monotonic at x = {x}: {y} < {prev}"
            );
            // Strictly increasing until f32 precision runs out at display white. Beyond
            // that the curve is flat at 1.0, which is correct: there is nothing left to
            // encode. Asserting strictness there would be testing float rounding, not
            // the curve.
            if prev < 1.0 - 1e-5 {
                assert!(y > prev, "shoulder stalled below white at x = {x}: {prev} -> {y}");
            }
            assert!(y <= 1.0, "shoulder exceeded display white at x = {x}: {y}");
            assert!(y >= 0.0);
            prev = y;
            x += 0.01;
        }
        // Far above the knee it must get arbitrarily close to white without exceeding it.
        assert!(t.shoulder(1000.0) > 0.999);
        assert!(t.shoulder(1000.0) <= 1.0);
    }

    #[test]
    fn shoulder_handles_a_fully_closed_knee_and_non_finite_input() {
        let closed = DisplayTransform {
            shoulder_start: 1.0,
            ..Default::default()
        };
        assert_eq!(closed.shoulder(0.5), 0.5);
        assert_eq!(closed.shoulder(1.0), 1.0);
        assert_eq!(closed.shoulder(5.0), 1.0);

        let t = DisplayTransform::default();
        assert_eq!(t.shoulder(f32::NAN), 0.0);
        assert_eq!(t.shoulder(f32::INFINITY), 1.0);
        assert_eq!(t.shoulder(f32::NEG_INFINITY), 0.0);
    }

    #[test]
    fn gain_honours_stops_and_reference_white() {
        let mut t = DisplayTransform::default();
        assert!((t.gain() - 1.0).abs() < 1e-6);
        t.exposure_stops = 1.0;
        assert!((t.gain() - 2.0).abs() < 1e-5, "one stop must double");
        t.exposure_stops = -2.0;
        assert!((t.gain() - 0.25).abs() < 1e-5);

        t = DisplayTransform::with_reference_white(0.25);
        assert!((t.gain() - 4.0).abs() < 1e-5);

        // A degenerate reference white must not divide by zero.
        t = DisplayTransform::with_reference_white(0.0);
        assert!(t.gain().is_finite() && t.gain() > 0.0);
    }

    #[test]
    fn banded_and_in_place_tone_mapping_agree_exactly() {
        // `apply` and `apply_slice` share `tone_pixel`; this pins that they cannot drift,
        // because the banded path is what the display renderer actually uses.
        let mut src = ImageRgbF32::new(8, 5);
        for (i, v) in src.data_mut().iter_mut().enumerate() {
            *v = ((i % 37) as f32) / 10.0 - 0.4; // spans negative, mid and over-range values
        }
        let tone = DisplayTransform::with_reference_white(0.42);

        let mut in_place = src.clone();
        let stats_a = tone.apply(&mut in_place);

        let mut banded = ImageRgbF32::new(src.width(), src.height());
        let stats_b = tone.apply_slice(src.data(), banded.data_mut(), [1.0; 3], 1.0);

        assert_eq!(in_place.data(), banded.data(), "banded and in-place tone mapping disagree");
        assert_eq!(stats_a, stats_b, "the two paths counted clipping differently");
        // The source must be untouched by the banded path.
        assert_eq!(src.data()[0], -0.4);
    }

    #[test]
    fn a_linear_region_is_scaled_without_distortion() {
        let mut img = flat(4, 4, [0.18, 0.18, 0.18]);
        let t = DisplayTransform::with_reference_white(0.5); // gain = 2
        let stats = t.apply(&mut img);
        assert_eq!(stats.clipped_high + stats.clipped_low, 0);
        assert_eq!(stats.total_samples, 48);
        for v in img.data() {
            assert!((*v - 0.36).abs() < 1e-6, "expected 0.36, got {v}");
        }
    }

    #[test]
    fn hue_is_preserved_through_the_roll_off() {
        // Scaling by a luminance-derived ratio must keep channel proportions, which is
        // the whole reason the curve is not applied per channel.
        let mut img = flat(2, 2, [0.9, 0.45, 0.2]);
        let t = DisplayTransform::default();
        t.apply(&mut img);
        let d = img.data();
        let r0 = 0.9 / 0.45;
        let r1 = f64::from(d[0]) / f64::from(d[1]);
        assert!(
            (r1 - r0).abs() < 1e-5,
            "R:G ratio changed from {r0} to {r1} through the tone curve"
        );
    }

    #[test]
    fn a_neutral_highlight_rolls_off_without_clipping() {
        // The exponential shoulder asymptotes to 1.0 and never exceeds it, so a *neutral*
        // over-bright value must come out just below white with no clipping counted. That
        // is the point of a roll-off: it preserves ordering in the highlights instead of
        // flattening them all onto 255.
        let mut img = flat(1, 1, [3.0, 3.0, 3.0]);
        let stats = DisplayTransform::default().apply(&mut img);
        assert_eq!(stats.clipped_high, 0, "a neutral highlight should roll off, not clip");
        let v = img.data()[0];
        assert!(v > 0.99 && v <= 1.0, "expected just under white, got {v}");
    }

    #[test]
    fn out_of_gamut_channels_are_counted_when_they_clip() {
        // A saturated blue well above display white cannot be rolled off by a luminance
        // curve, because its luminance is low while its blue channel is huge. This is the
        // case the counter exists for, and it is the gamut-mapping work the backlog
        // tracks: phase 1 clips it and says so.
        let mut img = flat(2, 1, [0.0, 0.0, 2.0]);
        img.data_mut()[3..6].copy_from_slice(&[-0.5, 0.2, 0.2]);
        let t = DisplayTransform::default();
        let stats = t.apply(&mut img);
        assert_eq!(stats.clipped_high, 1, "the over-range blue channel");
        assert_eq!(stats.clipped_low, 1, "the negative red channel");
        assert_eq!(stats.total_samples, 6);
        assert!(stats.clipped_percent() > 30.0);
        // Nothing may survive outside [0, 1] after the display transform.
        for v in img.data() {
            assert!((0.0..=1.0).contains(v), "value {v} escaped the clamp");
        }
    }

    #[test]
    fn white_balance_gains_are_identity_at_zero_and_move_in_the_right_directions() {
        assert_eq!(white_balance_gains(0.0, 0.0), [1.0, 1.0, 1.0]);
        let warm = white_balance_gains(1.0, 0.0);
        assert!(warm[0] > 1.0 && warm[2] < 1.0, "warm must raise red and lower blue: {warm:?}");
        assert_eq!(warm[1], 1.0, "temperature must not touch green");
        let cool = white_balance_gains(-1.0, 0.0);
        assert!(cool[0] < 1.0 && cool[2] > 1.0, "cool must do the opposite: {cool:?}");
        let magenta = white_balance_gains(0.0, 1.0);
        assert!(magenta[1] < 1.0, "magenta tint must reduce green: {magenta:?}");
        let green = white_balance_gains(0.0, -1.0);
        assert!(green[1] > 1.0, "negative tint must raise green: {green:?}");
        // Gains must stay positive and finite at the extremes, or a slider at full travel
        // would produce NaN pixels.
        for t in [-1.0f32, 1.0] {
            for g in [-1.0f32, 1.0] {
                for v in white_balance_gains(t, g) {
                    assert!(v.is_finite() && v > 0.0, "gain {v} at t={t} g={g}");
                }
            }
        }
    }

    #[test]
    fn contrast_pivots_about_mid_grey_and_stays_monotonic() {
        let flat = |c: f32| DisplayTransform {
            contrast: c,
            ..Default::default()
        };
        let below = 0.05f32;
        let above = 0.5f32;
        let more = flat(0.6);
        let less = flat(-0.6);
        let none = flat(0.0);
        assert!(more.contrast_curve(below) < none.contrast_curve(below), "contrast+ must darken below the pivot");
        assert!(more.contrast_curve(above) > none.contrast_curve(above), "contrast+ must brighten above the pivot");
        assert!(less.contrast_curve(below) > none.contrast_curve(below), "contrast- must lift below the pivot");
        assert!(less.contrast_curve(above) < none.contrast_curve(above), "contrast- must pull down above the pivot");
        assert_eq!(none.contrast_curve(0.3), 0.3, "zero contrast must be the identity");
        assert_eq!(more.contrast_curve(0.0), 0.0, "black must stay black");

        for c in [-0.8f32, 0.0, 0.8] {
            let t = flat(c);
            let mut prev = -1.0f32;
            let mut x = 0.0f32;
            while x <= 1.2 {
                let y = t.contrast_curve(x);
                assert!(y >= prev, "contrast {c} not monotonic at {x}");
                prev = y;
                x += 0.01;
            }
        }
    }

    #[test]
    fn saturation_minus_one_is_monochrome_and_zero_is_identity() {
        let coloured = [0.6f32, 0.2, 0.1];
        let mut mono = coloured;
        let t = DisplayTransform {
            reference_white: 1.0,
            ..Default::default()
        };
        let gains = [1.0; 3];
        let mut stats = ToneStats::default();
        t.tone_pixel(&mut mono, gains, 0.0, &mut stats);
        assert!(
            (mono[0] - mono[1]).abs() < 1e-6 && (mono[1] - mono[2]).abs() < 1e-6,
            "saturation -1 must produce a neutral, got {mono:?}"
        );

        let mut unchanged = coloured;
        t.tone_pixel(&mut unchanged, gains, 1.0, &mut stats);
        let mut reference = coloured;
        t.tone_pixel(&mut reference, gains, 1.0, &mut stats);
        assert_eq!(unchanged, reference);
        // And with saturation 1.0 the chroma must survive: channels still differ.
        assert!(unchanged[0] > unchanged[1] && unchanged[1] > unchanged[2], "{unchanged:?}");

        // Doubling saturation must push chroma further from the luminance.
        let mut boosted = coloured;
        t.tone_pixel(&mut boosted, gains, 2.0, &mut stats);
        let spread = |p: &[f32; 3]| p.iter().fold(f32::MIN, |a, &v| a.max(v)) - p.iter().fold(f32::MAX, |a, &v| a.min(v));
        assert!(spread(&boosted) > spread(&unchanged), "saturation 2 must widen the channel spread");
    }

    #[test]
    fn negative_scene_light_is_not_amplified_into_a_cast() {
        let mut img = flat(1, 1, [-0.02, 0.3, 0.3]);
        DisplayTransform::default().apply(&mut img);
        assert_eq!(img.data()[0], 0.0, "negative light must clamp to black");
    }
}
