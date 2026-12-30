//! The scene-referred -> display-referred mapping (tone curve).
//!
//! This is the step the specification insists is *not* colour management: ACEScg is a
//! scene-linear space and "is not itself a finished photographic look or a display
//! profile" (spec section 5). Something has to decide what display value corresponds
//! to a given amount of scene light.
//!
//! ## What phase 1 implemented (replaced)
//!
//! `Latent Neutral Display Transform v1` was a luminance-based exponential shoulder
//! with a per-channel clamp: honest, colorimetric, and deliberately look-free. Its
//! measured shortcomings (saturated primaries clipping per channel, mid-tones sitting
//! below the camera's own rendering, no filmic highlight behaviour) are what backlog
//! P2-4 tracked.
//!
//! ## What this implements now
//!
//! `Latent ACES Display Transform v2`, in order:
//!
//! 1. **Exposure gain** — `2^exposure_stops / reference_white`, applied to the scene
//!    channels before anything non-linear, which is where exposure belongs in ACES.
//!    The reference white normally comes from [`crate::exposure`], so a normally
//!    exposed frame lands with its diffuse white at scene 1.0.
//! 2. **The Academy's RRT and ODT front end** — [`crate::aces`] ports
//!    `RRT.a1.0.3` (glow module, red modifier, global desaturation, the c5 filmic
//!    spline) and the front of `ODT.Academy.RGBmonitor_100nits_dim.a1.0.3` (the c9
//!    output spline, cinema white/black scaling, dim-surround gamma, ODT
//!    desaturation), both from the published CTL. This is the stage that makes the
//!    render photographic: highlight roll-off with hue and saturation behaviour the
//!    Academy measured, instead of a per-channel clip.
//! 3. **Clamp to [0, 1]** with honest counting. After the ACES gamut handling,
//!    clipping is rare: it takes scene light roughly 50x above the reference white
//!    (or a channel far outside the AP1 gamut) to exceed display white now.
//!
//! After this, [`crate::cms::Transform`] does the actual colour management to the
//! display profile, which also performs the official ODT's final steps (output
//! matrix, D60→D65 adaptation, transfer function) against the *real* display rather
//! than an assumed one.
//!
//! ## Known characteristics, by design
//!
//! * The ACES mid-grey anchor: scene 0.18 renders to ~10.4% display luminance
//!   (sRGB code ~91), darker than v1's colorimetric 118. This is the Academy's
//!   design point, not a regression; the exposure control moves it.
//! * Diffuse white (scene 1.0 at the reference white) lands at ~62% display
//!   luminance, leaving headroom for highlights above it.
//! * The per-channel splines do not preserve channel ratios exactly (v1's luminance
//!   scaling did); the resulting hue/saturation behaviour in highlights is the
//!   measured ACES look, and the red modifier is part of it.
//! * The RRT's glow module is per-pixel exactly as the distributed CTL defines it.
//!   The older ten-tap *spatial* glow belongs to the pre-1.0 film look and is not
//!   part of RRT.a1.0.3.

use latent_core::image::ImageRgbF32;

use crate::aces::{AcesRrtOdt, HALF_MAX};

/// Identity and version of the display transform, recorded with renders.
pub const DISPLAY_TRANSFORM_NAME: &str = "Latent ACES Display Transform v2 (RRT.a1.0.3 + sRGB ODT front)";

/// Below this, a reference white is treated as "no signal" and the gain is clamped so a
/// near-black frame cannot produce an absurd multiplier.
const MIN_REFERENCE_WHITE: f32 = 1e-4;

/// Scene-referred to display-referred mapping parameters.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DisplayTransform {
    /// User-facing exposure offset in stops.
    pub exposure_stops: f32,
    /// Working-space luminance that should map to display white. 1.0 means "no
    /// normalisation" — sensor saturation is display white.
    pub reference_white: f32,
    /// Strength of the extra scene-linear highlight roll-off ahead of the ACES curve,
    /// `0..=1`. 0 (the default) leaves the transform exactly as it was. Experimental.
    pub highlight_rolloff: f32,
}

/// Scene luminance (after the exposure gain) where [`DisplayTransform::highlight_rolloff`]
/// starts to act: one stop below reference white, above skin and mid-tones.
pub const ROLLOFF_KNEE: f32 = 0.5;

/// Compress scene light above [`ROLLOFF_KNEE`], keeping channel ratios.
///
/// With `e` stops above the knee, the result is `e / (1 + a e)` stops: slope 1 at the knee
/// (no visible join), strictly increasing, and never more than `1 / a` stops over it. At
/// full strength `a = 0.5`, so any highlight lands within two stops of the knee.
#[inline]
pub fn roll_off_highlights(scene: &mut [f32; 3], amount: f32) {
    let l = crate::acescg_luma();
    let y = l[0] * scene[0] + l[1] * scene[1] + l[2] * scene[2];
    if amount <= 0.0 || !y.is_finite() || y <= ROLLOFF_KNEE {
        return;
    }
    let stops = (y / ROLLOFF_KNEE).log2();
    let scale = (stops / (1.0 + 0.5 * amount * stops) - stops).exp2();
    for c in scene.iter_mut() {
        *c *= scale;
    }
}

impl Default for DisplayTransform {
    fn default() -> Self {
        DisplayTransform {
            exposure_stops: 0.0,
            reference_white: 1.0,
            highlight_rolloff: 0.0,
        }
    }
}

/// What happened during [`DisplayTransform::apply`], for diagnostics and tests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ToneStats {
    /// Samples that were clamped at the top because they exceeded display white.
    pub clipped_high: usize,
    /// Samples that were clamped at zero (values below display black after the
    /// transform, e.g. the RRT toe or matrix undershoot at the gamut edge).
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

    /// The linear gain applied before the ACES transform.
    pub fn gain(&self) -> f32 {
        2f32.powf(self.exposure_stops) / self.reference_white.max(MIN_REFERENCE_WHITE)
    }

    /// Map a scene-linear working-space image to display-referred linear values in place.
    ///
    /// The buffer is overwritten: the caller keeps the scene-linear master separately if
    /// it needs to re-render with different parameters.
    pub fn apply(&self, img: &mut ImageRgbF32) -> ToneStats {
        let mut stats = ToneStats::default();
        for px in img.data_mut().chunks_exact_mut(3) {
            self.tone_pixel(px, &mut stats);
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
    pub fn apply_slice(&self, src: &[f32], dst: &mut [f32]) -> ToneStats {
        let mut stats = ToneStats::default();
        for (s, d) in src.chunks_exact(3).zip(dst.chunks_exact_mut(3)) {
            d.copy_from_slice(s);
            self.tone_pixel(d, &mut stats);
        }
        stats
    }

    /// The display transform for one pixel, in place: exposure gain, then the ACES
    /// RRT + ODT front end ([`crate::aces`]), then the counted clamp.
    fn tone_pixel(&self, px: &mut [f32], stats: &mut ToneStats) {
        let aces = AcesRrtOdt::shared();
        let gain = self.gain();

        let mut scene = [px[0] * gain, px[1] * gain, px[2] * gain];
        // CTL leaves non-finite input undefined; sanitise once, here, so the port can
        // assume finite values. NaN and negatives become black, +inf becomes the
        // brightest scene value the transform can represent (display white after the
        // splines, matching v1's behaviour).
        for c in scene.iter_mut() {
            if !c.is_finite() {
                *c = if c.is_nan() || *c < 0.0 { 0.0 } else { HALF_MAX };
            }
        }

        roll_off_highlights(&mut scene, self.highlight_rolloff);
        let display = aces.scene_ap1_to_display_ap1(scene);
        px.copy_from_slice(&display);
        Self::clamp_display(px, stats);
    }

    /// Count and clamp display-linear samples after either CPU or GPU ACES.
    pub fn clamp_display(samples: &mut [f32], stats: &mut ToneStats) {
        stats.total_samples += samples.len();
        for slot in samples {
            let v = *slot;
            if v > 1.0 {
                stats.clipped_high += 1;
                *slot = 1.0;
            } else if !(v > 0.0) {
                // Catches negatives and NaN alike; both are "at or below black".
                if v < 0.0 {
                    stats.clipped_low += 1;
                }
                *slot = 0.0;
            } else {
                *slot = v;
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
    fn highlight_rolloff_is_smooth_monotonic_and_keeps_ratios() {
        for amount in [0.25, 0.6, 1.0] {
            let at = |y: f32| {
                let mut px = [y, y, y];
                roll_off_highlights(&mut px, amount);
                px[0]
            };
            assert_eq!(at(0.18), 0.18, "mid-grey must not move");
            let mut last = 0.0;
            for i in 1..4000 {
                let y = i as f32 * 0.005;
                let v = at(y);
                assert!(v > last && v <= y * 1.00001, "amount {amount}: {y} -> {v} after {last}");
                last = v;
            }
            let slope = (at(ROLLOFF_KNEE * 1.002) - ROLLOFF_KNEE) / (ROLLOFF_KNEE * 0.002);
            assert!((slope - 1.0).abs() < 0.01, "slope {slope} at the knee");
        }
        let mut px = [4.0, 2.0, 1.0];
        roll_off_highlights(&mut px, 1.0);
        assert!((px[0] / px[1] - 2.0).abs() < 1e-4 && (px[1] / px[2] - 2.0).abs() < 1e-4);
        assert!(px[0] < 4.0);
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
        let stats_b = tone.apply_slice(src.data(), banded.data_mut());

        assert_eq!(in_place.data(), banded.data(), "banded and in-place tone mapping disagree");
        assert_eq!(stats_a, stats_b, "the two paths counted clipping differently");
        // The source must be untouched by the banded path.
        assert_eq!(src.data()[0], -0.4);
    }

    /// The ACES mid-grey design point, end to end through the public API: scene 0.18 at
    /// reference white 1.0 renders to ~10.4% display luminance. The phase-1 transform
    /// mapped this to 0.18 exactly (sRGB 118); v2 follows the Academy's filmic curve
    /// (sRGB ~91). Pinned here so a port drift cannot silently change the look.
    #[test]
    fn middle_grey_lands_on_the_aces_anchor() {
        let mut img = flat(2, 2, [0.18, 0.18, 0.18]);
        let stats = DisplayTransform::default().apply(&mut img);
        assert_eq!(stats.clipped_high + stats.clipped_low, 0);
        let v = img.data()[0];
        assert!(
            (v - 0.10406).abs() < 1e-3,
            "18% grey rendered to display-linear {v}, expected ~0.10406"
        );
    }

    #[test]
    fn exposure_gain_scales_scene_light_before_the_curve() {
        // +1 stop on 0.09 must equal 0 at 0.18: the gain is applied to scene light,
        // ahead of every non-linear stage.
        let mut a = flat(1, 1, [0.09, 0.09, 0.09]);
        DisplayTransform { exposure_stops: 1.0, ..Default::default() }.apply(&mut a);
        let mut b = flat(1, 1, [0.18, 0.18, 0.18]);
        DisplayTransform::default().apply(&mut b);
        for (x, y) in a.data().iter().zip(b.data().iter()) {
            assert!((x - y).abs() < 1e-6, "{x} vs {y}: exposure did not fold into scene gain");
        }
    }

    #[test]
    fn a_neutral_highlight_rolls_off_without_clipping() {
        // Scene light 3x above the reference white must come out below display white
        // with ordering preserved and nothing counted as clipped: the c9 spline caps at
        // CINEMA_WHITE and the linear extension above it has slope 0.04, so even this
        // is far from the clamp.
        let mut img = flat(1, 1, [3.0, 3.0, 3.0]);
        let stats = DisplayTransform::default().apply(&mut img);
        assert_eq!(stats.clipped_high, 0, "a neutral highlight should roll off, not clip");
        let v = img.data()[0];
        assert!(v > 0.8 && v < 1.0, "expected a rolled-off highlight, got {v}");
    }

    #[test]
    fn the_tone_curve_is_monotonic_for_neutrals() {
        let t = DisplayTransform::default();
        let mut prev = -1.0f32;
        let mut e = -6.0f32;
        while e <= 2.5 {
            let x = 10f32.powf(e);
            let mut img = flat(1, 1, [x, x, x]);
            t.apply(&mut img);
            let y = img.data()[0];
            assert!(y >= prev, "tone curve not monotonic at 1e{e}: {y} < {prev}");
            assert!((0.0..=1.0).contains(&y), "value {y} escaped the clamp at 1e{e}");
            prev = y;
            e += 0.05;
        }
    }

    /// The phase-1 curve clipped this pixel per channel (its blue channel exceeds
    /// display white while its luminance does not). The ACES gamut handling —
    /// desaturation matrices plus the per-channel splines — brings it back in range,
    /// which is exactly the P2-4 improvement, pinned so it cannot regress.
    #[test]
    fn saturated_colours_that_phase_1_clipped_now_survive() {
        let mut img = flat(1, 1, [0.0, 0.0, 2.0]);
        let stats = DisplayTransform::default().apply(&mut img);
        assert_eq!(stats.clipped_high, 0, "scene blue at 2x saturation must not clip any more");
        let d = img.data();
        assert!(d[2] > 0.5, "the blue survived as {d:?}");
        assert!(d[2] <= 1.0);
        // And it stays blue: the hue-dominant channel remains dominant.
        assert!(d[2] > d[0] && d[2] > d[1]);
    }

    #[test]
    fn out_of_range_channels_are_counted_when_they_clip() {
        // Scene light ~4000x above the reference: even the ACES roll-off cannot fit
        // this under display white, so the clamp fires and the report says so.
        let mut img = flat(1, 1, [4096.0, 0.0, 0.0]);
        let stats = DisplayTransform::default().apply(&mut img);
        assert!(stats.clipped_high >= 1, "an extreme highlight must be counted, got {stats:?}");
        assert_eq!(img.data()[0], 1.0);
        assert!(stats.clipped_percent() > 0.0);
        for v in img.data() {
            assert!((0.0..=1.0).contains(v), "value {v} escaped the clamp");
        }
    }

    #[test]
    fn negative_scene_light_becomes_black_without_a_cast() {
        // Demosaic ringing produces small negatives; the RRT clamps them to zero before
        // its matrices see them, so they cannot be amplified into a colour cast.
        let mut img = flat(1, 1, [-0.02, 0.3, 0.3]);
        DisplayTransform::default().apply(&mut img);
        let d = img.data();
        assert!(d[0] >= 0.0 && d[0] < d[1], "negative light became {d:?}");
        assert!((d[1] - d[2]).abs() < 1e-6, "the neutral pair must stay neutral: {d:?}");
    }

    #[test]
    fn non_finite_input_is_sanitised_not_propagated() {
        // NaN must behave exactly like scene black in the same channel, and +inf must
        // saturate to display white. (The NaN channel does not come out as literal 0.0:
        // the ODT desaturation mixes ~7% of the pixel's luminance into every channel —
        // comparing against a reference pixel with 0.0 in that channel is the exact
        // statement of "sanitised to black".)
        let mut img = flat(2, 1, [f32::NAN, 0.5, 0.5]);
        img.data_mut()[3..6].copy_from_slice(&[f32::INFINITY, 0.5, 0.5]);
        DisplayTransform::default().apply(&mut img);
        let mut reference = flat(1, 1, [0.0, 0.5, 0.5]);
        DisplayTransform::default().apply(&mut reference);
        let d = img.data();
        for i in 0..3 {
            assert!(
                (d[i] - reference.data()[i]).abs() < 1e-6,
                "NaN channel {i} rendered as {} but scene black renders as {}",
                d[i],
                reference.data()[i]
            );
        }
        assert!(d[3].is_finite() && d[3] >= 0.99 && d[3] <= 1.0, "+inf must saturate, got {}", d[3]);
    }
}
