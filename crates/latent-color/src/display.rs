//! The composed colour output path: scene-linear working space -> display 8-bit.
//!
//! This is the boundary between "what the sensor saw" and "what the panel shows". It is
//! kept as one small function so that every output path in Latent — the detail view, the
//! eventual export, the eventual smart preview — goes through identical colour
//! behaviour, which is what spec section 10 means by matching appearance under matched
//! profiles.

use latent_core::error::Result;
use latent_core::image::{ImageRgb8, ImageRgbF32};

use crate::cms::{IccProfile, PixelFormat, ProfileSource, RenderIntent, Transform};
use crate::exposure::{self, ExposureStats};
use crate::tone::{DisplayTransform, ToneStats};

/// The display to render against.
///
/// Wrapping the profile together with its provenance means a render cannot accidentally
/// be presented as display-calibrated when it was actually produced against the sRGB
/// fallback: the information travels with the profile.
#[derive(Clone, Debug)]
pub struct DisplayProfile {
    inner: Option<IccProfile>,
}

impl DisplayProfile {
    /// Use a real ICC profile obtained from the operating system for the display in use.
    pub fn from_display_icc(icc: Vec<u8>) -> Result<Self> {
        Ok(DisplayProfile {
            inner: Some(IccProfile::from_icc(icc, ProfileSource::Display)?),
        })
    }

    /// Use a caller-supplied profile, e.g. an export target.
    pub fn from_icc(icc: Vec<u8>, source: ProfileSource) -> Result<Self> {
        Ok(DisplayProfile {
            inner: Some(IccProfile::from_icc(icc, source)?),
        })
    }

    /// Render against lcms2's built-in sRGB because no display profile was available.
    ///
    /// This is a *fallback*, and [`DisplayOutput::profile_label`] says so. It is not a
    /// detection of the display; it is the absence of one.
    pub fn srgb_fallback() -> Self {
        DisplayProfile { inner: None }
    }

    /// The underlying profile, or `None` for the built-in sRGB fallback.
    pub fn icc(&self) -> Option<&IccProfile> {
        self.inner.as_ref()
    }

    /// Whether a render intent other than relative colorimetric can have any visible
    /// effect against this destination profile.
    ///
    /// See [`crate::cms::icc_has_lookup_tables`]. The built-in sRGB fallback and the
    /// generated working-space profile are both matrix/TRC profiles, so in the phase-1
    /// default configuration the answer is "no" — and the UI says so instead of offering a
    /// control that silently does nothing.
    pub fn intent_can_have_effect(&self) -> bool {
        match &self.inner {
            Some(p) => crate::cms::icc_has_lookup_tables(p.icc()),
            None => false,
        }
    }

    /// A sentence explaining the render-intent situation, for reports and the UI.
    pub fn intent_note(&self) -> String {
        if self.intent_can_have_effect() {
            "render intent: applied through the destination profile's lookup tables".to_string()
        } else {
            "render intent: no visible effect — the destination profile is a matrix/TRC \
             (shaper) profile, and Little CMS resolves every intent to the same matrix for \
             those. Perceptual and absolute colorimetric become distinct once a display \
             profile with AToB/BToA lookup tables is used."
                .to_string()
        }
    }

    /// What to tell the user about the profile being used.
    pub fn label(&self) -> String {
        match &self.inner {
            Some(p) => format!("{} ({})", p.description(), p.source().label()),
            None => ProfileSource::SrgbFallback.label().to_string(),
        }
    }
}

/// Everything needed to reproduce or explain a display render.
///
/// Returning this alongside the pixels is how "no fake rendering" stays checkable: the
/// caller can see which display transform ran, what reference white it chose, whether
/// that white was derived or fixed, what profile the output went through, and how many
/// samples clipped.
#[derive(Clone, Debug)]
pub struct DisplayOutput {
    /// The display-referred 8-bit image.
    pub image: ImageRgb8,
    /// The tone curve parameters that were applied.
    pub tone: DisplayTransform,
    /// Statistics from the tone curve.
    pub tone_stats: ToneStats,
    /// Exposure analysis, if auto exposure was used.
    pub exposure_stats: Option<ExposureStats>,
    /// Render intent passed to Little CMS.
    pub intent: RenderIntent,
    /// Human-readable description of the destination profile.
    pub profile_label: String,
    /// Whether the requested render intent could have any visible effect, and why.
    pub intent_note: String,
    /// The matrix chain identity, for cache invalidation and diagnostics.
    pub working_space_version: &'static str,
}

impl DisplayOutput {
    /// One-line summary suitable for a status bar or a test failure message.
    pub fn summary(&self) -> String {
        format!(
            "{w} {wv} | tone: {tn} ref_white={rw:.5} ({rws}) exposure={ev:+.2} stops shoulder={sh:.2} | {cl} clipped ({clp:.3}%) | intent: {int:?} | display: {prof}",
            w = crate::spaces::WORKING_SPACE_NAME,
            wv = crate::spaces::WORKING_SPACE_VERSION,
            tn = crate::tone::DISPLAY_TRANSFORM_NAME,
            rw = self.tone.reference_white,
            rws = if self.exposure_stats.is_some() {
                "auto"
            } else {
                "fixed"
            },
            ev = self.tone.exposure_stops,
            sh = self.tone.shoulder_start,
            cl = self.tone_stats.clipped_high + self.tone_stats.clipped_low,
            clp = self.tone_stats.clipped_percent(),
            int = self.intent,
            prof = self.profile_label,
        )
    }
}

/// How to choose the reference white.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ExposureMode {
    /// Derive the reference white from the image at [`exposure::DEFAULT_PERCENTILE`].
    Auto,
    /// Derive it from the image at a specific percentile.
    AutoAtPercentile(f64),
    /// Sensor saturation is display white; no normalisation. Deterministic and content
    /// independent, which is what tests and benchmarks use.
    Fixed(f32),
}

impl Default for ExposureMode {
    fn default() -> Self {
        ExposureMode::Auto
    }
}

/// Resolve the reference white for a render.
///
/// Split out from [`render_to_display`] so a caller (the render crate) can time the
/// analysis separately from the pixel work without duplicating either.
pub fn resolve_reference_white(
    scene_linear: &ImageRgbF32,
    mode: ExposureMode,
) -> (Option<ExposureStats>, f32) {
    match mode {
        ExposureMode::Auto => {
            let s = exposure::analyse_default(scene_linear);
            (Some(s), s.reference_white)
        }
        ExposureMode::AutoAtPercentile(p) => {
            let s = exposure::analyse(scene_linear, p);
            (Some(s), s.reference_white)
        }
        ExposureMode::Fixed(rw) => (None, rw),
    }
}

/// Rows processed per band.
///
/// Banding bounds the extra allocation to a few tens of megabytes whatever the image size,
/// instead of the full-size scene-linear copy a single-pass implementation would need (about
/// 576 MB at 48 MP). 256 rows on an 8000-pixel-wide frame is roughly 25 MB of float working
/// space, which stays comfortably inside cache-friendly limits without making the Little CMS
/// call per band so small that call overhead dominates.
pub const BAND_ROWS: u32 = 256;

/// Tone map and colour-manage a scene-linear image to display-referred 8-bit RGB.
///
/// Works in horizontal bands: each band is tone mapped into a reused float buffer,
/// quantised to 16-bit, and transformed by Little CMS straight into the output rows. Two
/// consequences that both matter at 44+ MP:
///
/// * no full-size copy of the scene-linear image is ever made;
/// * Little CMS runs its optimised 16-bit integer path rather than the float path, which on
///   the reference Mac measured roughly an order of magnitude faster (3.07 s -> ~0.3 s for
///   48 MP).
///
/// Quantising display-*referred* values to 16 bits before the profile transform costs about
/// 1.5e-5 relative precision, which is 256 times finer than the 8-bit output it feeds, so it
/// is not a visible loss. Scene-linear data is never quantised.
pub fn render_with_tone(
    scene_linear: &ImageRgbF32,
    display: &DisplayProfile,
    tone: DisplayTransform,
    intent: RenderIntent,
) -> Result<(ImageRgb8, ToneStats)> {
    let width = scene_linear.width();
    let height = scene_linear.height();
    let mut image = ImageRgb8::new(width, height);
    if width == 0 || height == 0 {
        return Ok((image, ToneStats::default()));
    }

    // 16-bit input, 8-bit output: see the doc comment for why this pair.
    let xform = Transform::new(
        None, // source is the built-in linear ACEScg working space
        display.icc(),
        intent,
        PixelFormat::U16,
        PixelFormat::U8,
    )?;

    let row_pixels = width as usize;
    let band_pixels = (BAND_ROWS as usize) * row_pixels;
    let mut f32_band: Vec<f32> = vec![0.0; band_pixels * 3];
    let mut u16_band: Vec<u16> = vec![0; band_pixels * 3];
    let mut stats = ToneStats::default();
    let src = scene_linear.data();

    for y0 in (0..height).step_by(BAND_ROWS as usize) {
        let rows = BAND_ROWS.min(height - y0) as usize;
        let pixels = rows * row_pixels;
        let src_start = (y0 as usize) * row_pixels * 3;
        let src_end = src_start + pixels * 3;
        let dst_start = (y0 as usize) * row_pixels * 3;

        let band_stats = tone.apply_slice(&src[src_start..src_end], &mut f32_band[..pixels * 3]);
        stats.total_samples += band_stats.total_samples;
        stats.clipped_high += band_stats.clipped_high;
        stats.clipped_low += band_stats.clipped_low;

        // Quantise display-linear floats to 16-bit samples. `TYPE_RGB_16` is used without
        // lcms2's byte-swap flag, so the samples are handed over in the host's native byte
        // order — see the byte-order test in `cms.rs`, which pins this against the real
        // library. Byte-swapping here instead would not fail loudly; it would render 18%
        // grey as roughly 30% and look like a broken tone curve.
        for (out, value) in u16_band[..pixels * 3].iter_mut().zip(f32_band[..pixels * 3].iter()) {
            let scaled = (*value * 65535.0).round();
            *out = scaled.clamp(0.0, 65535.0) as u16;
        }

        xform.apply_u16_to_rgb8(
            &u16_band[..pixels * 3],
            &mut image.data_mut()[dst_start..dst_start + pixels * 3],
            pixels as u32,
        )?;
    }

    Ok((image, stats))
}

/// Render a scene-linear ACEScg image to display-referred 8-bit RGB.
///
/// `scene_linear` is not modified; the caller keeps the scene-linear master so it can be
/// re-rendered against a different exposure or profile without decoding again.
pub fn render_to_display(
    scene_linear: &ImageRgbF32,
    display: &DisplayProfile,
    mode: ExposureMode,
    exposure_stops: f32,
    intent: RenderIntent,
) -> Result<DisplayOutput> {
    let (exposure_stats, reference_white) = resolve_reference_white(scene_linear, mode);
    let tone = DisplayTransform {
        exposure_stops,
        reference_white,
        ..Default::default()
    };
    let (image, tone_stats) = render_with_tone(scene_linear, display, tone, intent)?;

    Ok(DisplayOutput {
        image,
        tone,
        tone_stats,
        exposure_stats,
        intent,
        profile_label: display.label(),
        intent_note: display.intent_note(),
        working_space_version: crate::spaces::WORKING_SPACE_VERSION,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gradient(w: u32, h: u32) -> ImageRgbF32 {
        let mut img = ImageRgbF32::new(w, h);
        for (i, px) in img.data_mut().chunks_exact_mut(3).enumerate() {
            let v = (i as f32 % 256.0) / 255.0 * 0.9;
            px.copy_from_slice(&[v, v * 0.8, v * 0.6]);
        }
        img
    }

    #[test]
    fn the_fallback_profile_says_it_is_a_fallback() {
        let d = DisplayProfile::srgb_fallback();
        assert!(d.icc().is_none());
        assert!(
            d.label().contains("fallback"),
            "a fallback must be labelled as one, got: {}",
            d.label()
        );
        assert!(
            d.label().contains("no display profile"),
            "the label should explain why, got: {}",
            d.label()
        );
    }

    #[test]
    fn a_real_working_space_profile_is_accepted_as_a_destination() {
        // Using the ACEScg profile bytes as an explicit destination proves arbitrary
        // ICC input works, not just the built-in path.
        let icc = crate::cms::working_space_profile().unwrap().icc().to_vec();
        let d = DisplayProfile::from_icc(icc, ProfileSource::Explicit).unwrap();
        assert!(d.icc().is_some());
        assert!(d.label().contains("explicit output profile"));
    }

    #[test]
    fn a_render_produces_a_full_image_and_reports_what_it_did() {
        let scene = gradient(32, 24);
        let display = DisplayProfile::srgb_fallback();
        let out = render_to_display(
            &scene,
            &display,
            ExposureMode::Auto,
            0.0,
            RenderIntent::RelativeColorimetric,
        )
        .unwrap();

        assert_eq!(out.image.width(), 32);
        assert_eq!(out.image.height(), 24);
        assert_eq!(out.image.data().len(), 32 * 24 * 3);
        assert!(out.exposure_stats.is_some());
        assert!(out.tone.reference_white > 0.0);
        assert!(out.summary().contains("ACEScg"));
        assert!(out.summary().contains("fallback"));

        // The source must be untouched: the caller keeps the scene-linear master.
        assert_eq!(scene.width(), 32);
        assert!((scene.data()[0] - 0.0).abs() < 1e-9);
    }

    #[test]
    fn fixed_and_auto_exposure_differ_and_fixed_is_reproducible() {
        let scene = gradient(16, 16);
        let display = DisplayProfile::srgb_fallback();
        let fixed = render_to_display(
            &scene,
            &display,
            ExposureMode::Fixed(1.0),
            0.0,
            RenderIntent::RelativeColorimetric,
        )
        .unwrap();
        let auto = render_to_display(
            &scene,
            &display,
            ExposureMode::Auto,
            0.0,
            RenderIntent::RelativeColorimetric,
        )
        .unwrap();
        assert!(
            fixed.image != auto.image,
            "auto exposure should visibly differ from the un-normalised fixed path"
        );
        assert!(fixed.exposure_stats.is_none());
        assert!(auto.exposure_stats.is_some());

        let fixed_again = render_to_display(
            &scene,
            &display,
            ExposureMode::Fixed(1.0),
            0.0,
            RenderIntent::RelativeColorimetric,
        )
        .unwrap();
        assert_eq!(
            fixed.image, fixed_again.image,
            "the same inputs must produce byte-identical output"
        );
    }

    #[test]
    fn banding_produces_the_same_image_as_a_single_pass_would() {
        // Build an image whose height is not a multiple of BAND_ROWS, so the last band is
        // short. If the band loop got the tail wrong, the bottom rows would be wrong or the
        // call would be out of range.
        let rows = BAND_ROWS * 2 + 37;
        let mut scene = ImageRgbF32::new(13, rows);
        for (i, px) in scene.data_mut().chunks_exact_mut(3).enumerate() {
            let v = ((i * 7) % 1000) as f32 / 1000.0;
            px.copy_from_slice(&[v, v * 0.8, v * 0.6]);
        }
        let display = DisplayProfile::srgb_fallback();
        let tone = DisplayTransform::with_reference_white(0.9);
        let (banded, stats) =
            render_with_tone(&scene, &display, tone, RenderIntent::RelativeColorimetric).unwrap();

        assert_eq!(banded.height(), rows);
        assert_eq!(banded.width(), 13);
        assert_eq!(stats.total_samples, (13 * rows * 3) as usize, "every sample must be processed");

        // Tone map the whole thing in one go and push it through the same transform, then
        // compare. This is the check that banding changed the memory profile, not the pixels.
        let mut whole = scene.clone();
        let _ = tone.apply(&mut whole);
        let xform = crate::cms::Transform::new(
            None,
            display.icc(),
            RenderIntent::RelativeColorimetric,
            crate::cms::PixelFormat::F32,
            crate::cms::PixelFormat::U8,
        )
        .unwrap();
        let mut direct = ImageRgb8::new(13, rows);
        xform
            .apply_f32_to_rgb8(whole.data(), direct.data_mut(), whole.pixel_count() as u32)
            .unwrap();

        // The banded path quantises to 16 bits first, so allow one level of slack.
        let max_diff = banded
            .data()
            .iter()
            .zip(direct.data().iter())
            .map(|(a, b)| (i32::from(*a) - i32::from(*b)).abs())
            .max()
            .unwrap();
        assert!(
            max_diff <= 1,
            "banded rendering differed from the single-pass result by {max_diff} levels"
        );
    }

    #[test]
    fn an_empty_image_renders_without_touching_little_cms_per_band() {
        let scene = ImageRgbF32::new(0, 0);
        let out = render_to_display(
            &scene,
            &DisplayProfile::srgb_fallback(),
            ExposureMode::Auto,
            0.0,
            RenderIntent::RelativeColorimetric,
        )
        .unwrap();
        assert_eq!(out.image.data().len(), 0);
    }

    #[test]
    fn one_stop_of_exposure_brightens_the_render() {
        let scene = gradient(16, 16);
        let display = DisplayProfile::srgb_fallback();
        let base = render_to_display(
            &scene,
            &display,
            ExposureMode::Fixed(1.0),
            0.0,
            RenderIntent::RelativeColorimetric,
        )
        .unwrap();
        let brighter = render_to_display(
            &scene,
            &display,
            ExposureMode::Fixed(1.0),
            1.0,
            RenderIntent::RelativeColorimetric,
        )
        .unwrap();
        let mean = |img: &ImageRgb8| {
            img.data().iter().map(|&b| u64::from(b)).sum::<u64>() as f64
                / img.data().len() as f64
        };
        assert!(
            mean(&brighter.image) > mean(&base.image),
            "+1 stop did not brighten the image: {} vs {}",
            mean(&brighter.image),
            mean(&base.image)
        );
    }
}
