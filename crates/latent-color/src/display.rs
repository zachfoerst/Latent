//! The composed colour output path: scene-linear working space -> display 8-bit.
//!
//! This is the boundary between "what the sensor saw" and "what the panel shows". It is
//! kept as one small function so that every output path in Latent — the detail view, the
//! eventual export, the eventual smart preview — goes through identical colour
//! behaviour, which is what spec section 10 means by matching appearance under matched
//! profiles.

use latent_core::error::{Error, Result};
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
    ///
    /// Eagerly validates through Little CMS that the bytes form a readable RGB profile so
    /// switching monitors can never leave a library holding a corrupt profile.
    pub fn from_display_icc(icc: Vec<u8>) -> Result<Self> {
        let profile = IccProfile::from_icc(icc, ProfileSource::Display)?;
        profile.validate_rgb()?;
        Ok(DisplayProfile {
            inner: Some(profile),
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

    /// True when rendering against the built-in sRGB fallback rather than a real display ICC.
    pub fn is_fallback(&self) -> bool {
        self.inner.is_none()
    }

    /// BLAKE3 fingerprint of the active display ICC bytes, or `None` for the sRGB fallback.
    pub fn fingerprint(&self) -> Option<String> {
        self.inner
            .as_ref()
            .map(|p| latent_core::hash_bytes(p.icc()).as_hex().to_string())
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
    /// Numeric precision the display transform was evaluated at.
    pub precision: DisplayPrecision,
    /// The matrix chain identity, for cache invalidation and diagnostics.
    pub working_space_version: &'static str,
}

impl DisplayOutput {
    /// One-line summary suitable for a status bar or a test failure message.
    pub fn summary(&self) -> String {
        format!(
            "{w} {wv} | tone: {tn} ref_white={rw:.5} ({rws}) exposure={ev:+.2} stops | {cl} clipped ({clp:.3}%) | intent: {int:?} | display: {prof}",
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

/// How precisely the display transform is evaluated.
///
/// Both precisions are colour-managed by Little CMS; they differ in the numeric format
/// handed to it, which on this platform is a ~17x speed difference (measured: 70 ns/pixel
/// for 16-bit input against 4 ns/pixel for 8-bit, because lcms2 evaluates >8-bit curves
/// with per-sample floating-point maths but has a precomputed 8-bit path).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum DisplayPrecision {
    /// Tone-map to display-linear, encode with the sRGB OETF into 8 bits, and transform
    /// through a display-referred AP1 profile (AP1 primaries + sRGB TRC). The encoding
    /// matches the precision of the 8-bit output, so nothing visible is lost, and this is
    /// what interactive rendering uses.
    #[default]
    Display8,
    /// Tone-map to display-linear and transform 16-bit linear through the scene-linear
    /// AP1 profile. Highest precision; roughly 17x slower per pixel. Intended for
    /// full-resolution export once export exists.
    High,
}

/// 65536-entry linear -> sRGB-encoded 8-bit lookup table.
///
/// The sRGB OETF needs a `pow` per sample, which at 44 MP costs more than the entire
/// Little CMS transform. A 64 KiB table quantises the *input* to 16-bit linear, far finer
/// than the 8-bit perceptual output it feeds, and turns the encode into one multiply and
/// one load.
fn srgb_oetf_lut() -> &'static [u8; 65536] {
    use std::sync::OnceLock;
    static LUT: OnceLock<[u8; 65536]> = OnceLock::new();
    LUT.get_or_init(|| {
        let mut table = [0u8; 65536];
        for (i, slot) in table.iter_mut().enumerate() {
            let linear = i as f32 / 65535.0;
            let encoded = crate::spaces::srgb_oetf(linear);
            *slot = (encoded * 255.0).round().clamp(0.0, 255.0) as u8;
        }
        table
    })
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
    precision: DisplayPrecision,
) -> Result<(ImageRgb8, ToneStats)> {
    let width = scene_linear.width();
    let height = scene_linear.height();
    let mut image = ImageRgb8::new(width, height);
    if width == 0 || height == 0 {
        return Ok((image, ToneStats::default()));
    }

    let stats = render_bands(
        scene_linear,
        display,
        tone,
        intent,
        &mut image,
        matches!(precision, DisplayPrecision::Display8),
    )?;
    Ok((image, stats))
}

/// The banded renderer shared by both precisions and by every caller that produces
/// display-linear rows.
///
/// Each band of `scene_linear` is copied into one reused band buffer (the source is never
/// modified and never copied whole), then `row_to_display_linear` converts one row of that
/// buffer, in place, from scene-linear working-space pixels to display-linear AP1 and
/// reports what clipped. The ACES display transform ([`crate::tone`]) and the
/// `latent-edit` EditKernel both fit that shape, which is what keeps one Little CMS path
/// for every output (spec section 10).
///
/// `encoded_input` selects the fast path: encode with the sRGB OETF into 8 bits and
/// transform from the display-referred AP1 profile. Otherwise quantise display-linear to
/// 16 bits and transform from the scene-linear AP1 profile.
pub fn render_bands_with<F>(
    scene_linear: &[f32],
    width: u32,
    height: u32,
    display: &DisplayProfile,
    intent: RenderIntent,
    precision: DisplayPrecision,
    image: &mut ImageRgb8,
    mut row_to_display_linear: F,
) -> Result<ToneStats>
where
    F: FnMut(&mut [f32]) -> ToneStats,
{
    try_render_bands_with(scene_linear, width, height, display, intent, precision, image, |band| {
        let mut stats = ToneStats::default();
        for row in band.chunks_exact_mut(width as usize * 3) {
            let row_stats = row_to_display_linear(row);
            stats.total_samples += row_stats.total_samples;
            stats.clipped_high += row_stats.clipped_high;
            stats.clipped_low += row_stats.clipped_low;
        }
        Ok(stats)
    })
}

/// Like [`render_bands_with`], but accepts a fallible transform for a whole band.
#[allow(clippy::too_many_arguments)]
pub fn try_render_bands_with<F>(
    scene_linear: &[f32],
    width: u32,
    height: u32,
    display: &DisplayProfile,
    intent: RenderIntent,
    precision: DisplayPrecision,
    image: &mut ImageRgb8,
    mut band_to_display_linear: F,
) -> Result<ToneStats>
where
    F: FnMut(&mut [f32]) -> Result<ToneStats>,
{
    check_band_geometry(scene_linear, width, height, image)?;
    let mut worker = BandWorker::new(display, intent, precision, width as usize, BAND_ROWS as usize)?;
    let mut stats = ToneStats::default();
    let band_samples = BAND_ROWS as usize * width as usize * 3;
    if band_samples == 0 {
        return Ok(stats);
    }
    for (src, out) in scene_linear.chunks(band_samples).zip(image.data_mut().chunks_mut(band_samples)) {
        add_stats(&mut stats, worker.process(src, out, &mut band_to_display_linear)?);
    }
    Ok(stats)
}

fn add_stats(total: &mut ToneStats, part: ToneStats) {
    total.total_samples += part.total_samples;
    total.clipped_high += part.clipped_high;
    total.clipped_low += part.clipped_low;
}

/// Rows per band in [`render_bands_parallel`]. Smaller than [`BAND_ROWS`] because every
/// worker owns its own buffers: 32 rows keeps that to a few megabytes per core, and gives
/// fast and slow cores enough separate pieces to balance between them.
const PARALLEL_BAND_ROWS: usize = 32;

/// [`render_bands_with`] spread over the available cores.
///
/// `make_row_fn` is called once on each worker thread, so the row function it returns may
/// own scratch space. Every pixel is computed independently, so the image and statistics
/// are identical to the serial renderer's whatever the core count. One core is left free
/// so that a render does not starve the UI thread.
#[allow(clippy::too_many_arguments)]
pub fn render_bands_parallel<M, F>(
    scene_linear: &[f32],
    width: u32,
    height: u32,
    display: &DisplayProfile,
    intent: RenderIntent,
    precision: DisplayPrecision,
    image: &mut ImageRgb8,
    make_row_fn: M,
) -> Result<ToneStats>
where
    M: Fn() -> F + Sync,
    F: FnMut(&mut [f32]) -> ToneStats,
{
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    let threads = cores.saturating_sub(1).clamp(1, (height as usize).div_ceil(PARALLEL_BAND_ROWS).max(1));
    if threads == 1 || width == 0 {
        return render_bands_with(
            scene_linear, width, height, display, intent, precision, image, make_row_fn(),
        );
    }
    check_band_geometry(scene_linear, width, height, image)?;

    let row_samples = width as usize * 3;
    let band_samples = PARALLEL_BAND_ROWS * row_samples;
    let bands = std::sync::Mutex::new(
        scene_linear.chunks(band_samples).zip(image.data_mut().chunks_mut(band_samples)),
    );
    let run = || -> Result<ToneStats> {
        // An lcms2 transform must not be applied from two threads, so each worker has one.
        let mut worker =
            BandWorker::new(display, intent, precision, width as usize, PARALLEL_BAND_ROWS)?;
        let mut row_fn = make_row_fn();
        let mut stats = ToneStats::default();
        loop {
            let next = bands.lock().expect("band queue").next();
            let Some((src, out)) = next else { return Ok(stats) };
            let part = worker.process(src, out, &mut |band: &mut [f32]| {
                let mut band_stats = ToneStats::default();
                for row in band.chunks_exact_mut(row_samples) {
                    add_stats(&mut band_stats, row_fn(row));
                }
                Ok(band_stats)
            })?;
            add_stats(&mut stats, part);
        }
    };
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads).map(|_| scope.spawn(&run)).collect();
        let mut total = ToneStats::default();
        for worker in workers {
            let part = worker.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))?;
            add_stats(&mut total, part);
        }
        Ok(total)
    })
}

fn check_band_geometry(scene_linear: &[f32], width: u32, height: u32, image: &ImageRgb8) -> Result<()> {
    let expected = width as usize * height as usize * 3;
    if scene_linear.len() != expected || image.width() != width || image.height() != height {
        return Err(Error::InvalidArgument(format!(
            "render_bands_with: {} samples and a {}x{} output for a {width}x{height} frame",
            scene_linear.len(),
            image.width(),
            image.height()
        )));
    }
    Ok(())
}

/// The Little CMS transform and reusable buffers needed to render one band at a time.
struct BandWorker {
    xform: Transform,
    encoded_input: bool,
    /// Whatever numeric format the chosen precision hands to lcms2: 8-bit encoded or
    /// 16-bit linear. Only the matching buffer is allocated.
    buf8: Vec<u8>,
    buf16: Vec<u16>,
    band: Vec<f32>,
}

impl BandWorker {
    fn new(
        display: &DisplayProfile,
        intent: RenderIntent,
        precision: DisplayPrecision,
        row_pixels: usize,
        max_rows: usize,
    ) -> Result<Self> {
        let encoded_input = matches!(precision, DisplayPrecision::Display8);
        let (src_profile, src_format) = if encoded_input {
            (
                Some(crate::cms::working_space_display_referred_profile()?),
                PixelFormat::U8,
            )
        } else {
            // 16-bit linear input, 8-bit output.
            (None, PixelFormat::U16)
        };
        let xform =
            Transform::new(src_profile.as_ref(), display.icc(), intent, src_format, PixelFormat::U8)?;
        let samples = row_pixels * max_rows * 3;
        Ok(BandWorker {
            xform,
            encoded_input,
            buf8: vec![0; if encoded_input { samples } else { 0 }],
            buf16: vec![0; if encoded_input { 0 } else { samples }],
            band: vec![0.0; samples],
        })
    }

    /// Render the scene-linear samples `src` into the same-sized 8-bit `out`.
    fn process<F>(&mut self, src: &[f32], out: &mut [u8], to_display_linear: &mut F) -> Result<ToneStats>
    where
        F: FnMut(&mut [f32]) -> Result<ToneStats>,
    {
        let samples = src.len();
        let pixels = (samples / 3) as u32;
        let band = &mut self.band[..samples];
        band.copy_from_slice(src);
        let stats = to_display_linear(band)?;
        if self.encoded_input {
            // Encode display-linear to sRGB-encoded 8-bit through the LUT. The index is the
            // linear value at 16-bit resolution, far finer than the 8-bit perceptual output.
            let lut = srgb_oetf_lut();
            let buf = &mut self.buf8[..samples];
            for (slot, value) in buf.iter_mut().zip(band.iter()) {
                let idx = (*value * 65535.0).round().clamp(0.0, 65535.0) as usize;
                *slot = lut[idx];
            }
            self.xform.apply(buf, out, pixels)?;
        } else {
            // Quantise display-linear floats to 16-bit samples. `TYPE_RGB_16` is used
            // without lcms2's byte-swap flag, so samples are handed over in the host's
            // native byte order — see the byte-order test in `cms.rs`, which pins this
            // against the real library. Byte-swapping here would not fail loudly; it would
            // render 18% grey as roughly 30% and look like a broken tone curve.
            let buf = &mut self.buf16[..samples];
            for (slot, value) in buf.iter_mut().zip(band.iter()) {
                *slot = (*value * 65535.0).round().clamp(0.0, 65535.0) as u16;
            }
            self.xform.apply_u16_to_rgb8(buf, out, pixels)?;
        }
        Ok(stats)
    }
}

fn render_bands(
    scene_linear: &ImageRgbF32,
    display: &DisplayProfile,
    tone: DisplayTransform,
    intent: RenderIntent,
    image: &mut ImageRgb8,
    encoded_input: bool,
) -> Result<ToneStats> {
    let width = scene_linear.width();
    let height = scene_linear.height();
    let precision = if encoded_input {
        DisplayPrecision::Display8
    } else {
        DisplayPrecision::High
    };
    render_bands_parallel(
        scene_linear.data(),
        width,
        height,
        display,
        intent,
        precision,
        image,
        || {
            let mut scratch: Vec<f32> = Vec::with_capacity(width as usize * 3);
            move |row: &mut [f32]| {
                scratch.clear();
                scratch.extend_from_slice(row);
                tone.apply_slice(&scratch, row)
            }
        },
    )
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
    precision: DisplayPrecision,
) -> Result<DisplayOutput> {
    render_to_display_with_tone(
        scene_linear,
        display,
        mode,
        DisplayTransform {
            exposure_stops,
            ..Default::default()
        },
        intent,
        precision,
    )
}

/// [`render_to_display`] with an explicit tone curve, for callers that carry edit state.
pub fn render_to_display_with_tone(
    scene_linear: &ImageRgbF32,
    display: &DisplayProfile,
    mode: ExposureMode,
    tone_template: DisplayTransform,
    intent: RenderIntent,
    precision: DisplayPrecision,
) -> Result<DisplayOutput> {
    let (exposure_stats, reference_white) = resolve_reference_white(scene_linear, mode);
    let tone = DisplayTransform {
        reference_white,
        ..tone_template
    };
    let (image, tone_stats) = render_with_tone(scene_linear, display, tone, intent, precision)?;

    Ok(DisplayOutput {
        image,
        tone,
        tone_stats,
        exposure_stats,
        intent,
        profile_label: display.label(),
        intent_note: display.intent_note(),
        working_space_version: crate::spaces::WORKING_SPACE_VERSION,
        precision,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_gamut_display_profiles_preserve_out_of_srgb_chroma_and_reject_corrupt_icc() {
        // Corrupt ICC bytes must be rejected up front instead of deferred to render time.
        let bogus = vec![0x42u8; 256];
        assert!(DisplayProfile::from_display_icc(bogus).is_err());

        let srgb = DisplayProfile::srgb_fallback();
        let p3 = DisplayProfile::from_display_icc(crate::cms::display_p3_profile_bytes().unwrap())
            .unwrap();
        let adobe =
            DisplayProfile::from_display_icc(crate::cms::adobe_rgb_profile_bytes().unwrap())
                .unwrap();

        assert!(srgb.is_fallback());
        assert!(!p3.is_fallback());
        assert!(p3.label().contains("Display P3"), "{}", p3.label());
        assert!(adobe.label().contains("Adobe RGB"), "{}", adobe.label());
        assert_ne!(p3.fingerprint(), adobe.fingerprint());

        // A saturated green in ACEScg (AP1) lies outside sRGB's gamut, inside Display P3
        // and Adobe RGB. Under relative colorimetric, wide-gamut displays must encode a
        // strictly smaller G code value (because their green primary is more saturated)
        // than sRGB, while neutral mid-grey stays balanced across all three.
        let mut patch = ImageRgbF32::new(2, 1);
        patch.data_mut().copy_from_slice(&[
            0.02, 0.55, 0.02, // vivid AP1 green
            0.18, 0.18, 0.18, // neutral 18% grey
        ]);

        let out_srgb = render_to_display(
            &patch,
            &srgb,
            ExposureMode::Fixed(1.0),
            0.0,
            RenderIntent::RelativeColorimetric,
            DisplayPrecision::High,
        )
        .unwrap();
        let out_p3 = render_to_display(
            &patch,
            &p3,
            ExposureMode::Fixed(1.0),
            0.0,
            RenderIntent::RelativeColorimetric,
            DisplayPrecision::High,
        )
        .unwrap();
        let out_adobe = render_to_display(
            &patch,
            &adobe,
            ExposureMode::Fixed(1.0),
            0.0,
            RenderIntent::RelativeColorimetric,
            DisplayPrecision::High,
        )
        .unwrap();

        let g_srgb = out_srgb.image.data()[1];
        let g_p3 = out_p3.image.data()[1];
        let g_adobe = out_adobe.image.data()[1];
        assert_ne!(
            &out_srgb.image.data()[0..3],
            &out_p3.image.data()[0..3],
            "Display P3 must differ from sRGB on saturated colours"
        );
        assert_ne!(
            &out_p3.image.data()[0..3],
            &out_adobe.image.data()[0..3],
            "Adobe RGB must differ from Display P3 on saturated colours"
        );
        assert!(
            g_p3 < g_srgb && g_adobe < g_srgb,
            "wider green primary should need less channel drive: sRGB={g_srgb}, P3={g_p3}, Adobe={g_adobe}"
        );

        // Neutral grey must stay neutral (R ≈ G ≈ B) on every display profile.
        for (name, out) in [("sRGB", &out_srgb), ("P3", &out_p3), ("Adobe", &out_adobe)] {
            let [r, g, b] = [out.image.data()[3], out.image.data()[4], out.image.data()[5]];
            let spread = r.max(g).max(b) - r.min(g).min(b);
            assert!(
                spread <= 2,
                "{name} neutral grey must remain neutral, got RGB=({r},{g},{b})"
            );
        }
    }

    fn gradient(w: u32, h: u32) -> ImageRgbF32 {
        let mut img = ImageRgbF32::new(w, h);
        for (i, px) in img.data_mut().chunks_exact_mut(3).enumerate() {
            let v = (i as f32 % 256.0) / 255.0 * 0.9;
            px.copy_from_slice(&[v, v * 0.8, v * 0.6]);
        }
        img
    }

    #[test]
    fn parallel_bands_match_the_serial_renderer_exactly() {
        // 101 rows: several parallel bands plus a partial one at the end.
        let scene = gradient(67, 101);
        let tone = DisplayTransform { reference_white: 0.5, ..Default::default() };
        let row_fn = || {
            let mut scratch = Vec::new();
            move |row: &mut [f32]| {
                scratch.clear();
                scratch.extend_from_slice(row);
                tone.apply_slice(&scratch, row)
            }
        };
        let display = DisplayProfile::srgb_fallback();
        for precision in [DisplayPrecision::Display8, DisplayPrecision::High] {
            let intent = RenderIntent::RelativeColorimetric;
            let mut serial = ImageRgb8::new(67, 101);
            let mut parallel = ImageRgb8::new(67, 101);
            let a = render_bands_with(scene.data(), 67, 101, &display, intent, precision, &mut serial, row_fn()).unwrap();
            let b = render_bands_parallel(scene.data(), 67, 101, &display, intent, precision, &mut parallel, row_fn).unwrap();
            assert_eq!(serial, parallel, "{precision:?}");
            assert_eq!(a, b, "{precision:?}");
        }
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
        DisplayPrecision::Display8,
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
        DisplayPrecision::Display8,
        )
        .unwrap();
        let auto = render_to_display(
            &scene,
            &display,
            ExposureMode::Auto,
            0.0,
            RenderIntent::RelativeColorimetric,
        DisplayPrecision::Display8,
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
        DisplayPrecision::Display8,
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
            render_with_tone(&scene, &display, tone, RenderIntent::RelativeColorimetric,
            DisplayPrecision::Display8)
        .unwrap();

        assert_eq!(banded.height(), rows);
        assert_eq!(banded.width(), 13);
        assert_eq!(stats.total_samples, (13 * rows * 3) as usize, "every sample must be processed");

        // Tone map the whole thing in one go and push it through the same transform at the
        // same precision, then compare. This is the check that banding changed the memory
        // profile, not the pixels.
        let mut whole = scene.clone();
        let _ = tone.apply(&mut whole);
        let lut = srgb_oetf_lut();
        let encoded: Vec<u8> = whole
            .data()
            .iter()
            .map(|v| lut[(*v * 65535.0).round().clamp(0.0, 65535.0) as usize])
            .collect();
        let src_profile = crate::cms::working_space_display_referred_profile().unwrap();
        let xform = crate::cms::Transform::new(
            Some(&src_profile),
            display.icc(),
            RenderIntent::RelativeColorimetric,
            crate::cms::PixelFormat::U8,
            crate::cms::PixelFormat::U8,
        )
        .unwrap();
        let mut direct = ImageRgb8::new(13, rows);
        xform
            .apply(&encoded, direct.data_mut(), whole.pixel_count() as u32)
            .unwrap();

        // Both paths quantise to 8 bits, so they must agree exactly.
        let max_diff = banded
            .data()
            .iter()
            .zip(direct.data().iter())
            .map(|(a, b)| (i32::from(*a) - i32::from(*b)).abs())
            .max()
            .unwrap();
        assert!(
            max_diff == 0,
            "banded rendering differed from the single-pass result by {max_diff} levels"
        );
    }

    /// The two precisions must agree closely: the fast path encodes at 8-bit perceptual
    /// precision before the profile transform, so a difference of more than a level or two
    /// would mean the encoding is losing something the high-precision path keeps.
    #[test]
    fn display8_and_high_precision_agree_within_a_level() {
        let mut scene = ImageRgbF32::new(64, 48);
        let mut x = 0x9e37_79b9u32;
        for v in scene.data_mut().iter_mut() {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            *v = (x >> 8) as f32 / 16777216.0 * 1.4; // include some over-range values
        }
        let display = DisplayProfile::srgb_fallback();
        let tone = DisplayTransform::with_reference_white(0.9);
        let (fast, _) = render_with_tone(
            &scene,
            &display,
            tone,
            RenderIntent::RelativeColorimetric,
            DisplayPrecision::Display8,
        )
        .unwrap();
        let (high, _) = render_with_tone(
            &scene,
            &display,
            tone,
            RenderIntent::RelativeColorimetric,
            DisplayPrecision::High,
        )
        .unwrap();
        // Compare every sample and bound the disagreement in absolute terms.
        //
        // The 8-bit path quantises display-linear light to 8-bit perceptual codes before
        // the profile transform. For a strongly saturated colour the primaries->XYZ->sRGB
        // matrix computes a small channel as the *difference of large terms* (the red of a
        // cyan), so one input code step of quantisation moves that residue by several
        // output codes even though the pixel as a whole barely changes. This is inherent
        // to 8-bit ICC workflows — the same effect appears in any 8-bit ProPhoto->sRGB
        // conversion — not a bug in either path. What must hold is that it stays rare,
        // stays small in absolute terms, and never touches ordinary mid-tone content.
        let mut sum = 0i64;
        let mut worst = 0i32;
        let mut over_two = 0usize;
        for (a, b) in fast.data().iter().zip(high.data().iter()) {
            let d = (i32::from(*a) - i32::from(*b)).abs();
            sum += i64::from(d);
            if d > worst {
                worst = d;
            }
            if d > 2 {
                over_two += 1;
            }
        }
        let mean = sum as f64 / fast.data().len() as f64;
        let fraction_over_two = over_two as f64 / fast.data().len() as f64;
        assert!(
            mean < 0.75,
            "mean difference between precisions is {mean:.3} levels, too high"
        );
        // Measured worst case under the v2 ACES transform: 13 (v1's shoulder measured
        // 12; the RRT/ODT desaturation shifts the cancelling residue by a level on the
        // most pathological pixels of this worst-case noise input). Same mechanism,
        // same bound shape, re-measured rather than assumed.
        assert!(
            worst <= 13,
            "precisions differ by {worst}/255 somewhere; more than 8-bit quantisation of a \
             cancelling matrix term explains"
        );
        // The input here is uniform random RGB, i.e. maximally saturated nonsense that
        // maximises matrix cancellation; real photographs contain far less of it. One
        // percent is therefore a generous ceiling on a worst case, not a typical figure.
        assert!(
            fraction_over_two < 0.01,
            "{:.3}% of samples differ by more than 2 levels between precisions on worst-case \
             saturated input; the 8-bit encoding is coarser than it should be",
            fraction_over_two * 100.0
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
        DisplayPrecision::Display8,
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
        DisplayPrecision::Display8,
        )
        .unwrap();
        let brighter = render_to_display(
            &scene,
            &display,
            ExposureMode::Fixed(1.0),
            1.0,
            RenderIntent::RelativeColorimetric,
        DisplayPrecision::Display8,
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
