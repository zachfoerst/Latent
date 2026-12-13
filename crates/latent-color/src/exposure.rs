//! Exposure normalisation from the image's own luminance distribution.
//!
//! ## Why this exists
//!
//! LibRaw is configured with `no_auto_bright` so the decoded data is deterministic:
//! sensor saturation maps to 1.0 and nothing content-dependent happens inside the
//! decoder. The consequence is that a normally exposed photograph has its 18% middle
//! grey around 0.02-0.03 in those units, because sensor saturation sits roughly five
//! stops above middle grey. Feeding that straight to a display produces a very dark
//! image, so *something* has to choose a reference white.
//!
//! Phase 1 chooses it from the image: a high percentile of scene luminance becomes
//! "reference white" and is scaled to display white. This is the same idea dcraw's
//! auto-brightening uses, but it is ours, it is deterministic for a given input, its
//! parameters are recorded with the render, and it is exposed as a number so the
//! exposure control in the next milestone can override it instead of fighting it.
//!
//! It is reported to the user rather than applied silently, and the fixed-gain path
//! (`reference_white = 1.0`) is always available for measurement and for tests.

use latent_core::image::ImageRgbF32;

use crate::spaces::acescg_luma;

/// Histogram resolution used for the percentile search.
pub const HISTOGRAM_BINS: usize = 4096;

/// Upper bound of the histogram, in working-space luminance units where 1.0 is sensor
/// saturation. Sixteen times saturation is far more headroom than LibRaw's 16-bit
/// output path can produce; anything above it lands in the top bin.
pub const HISTOGRAM_MAX: f32 = 16.0;

/// Cap on how many pixels are examined.
///
/// A percentile is a distributional property, so a million well-spread samples estimate
/// it as well as forty-five million. Capping the work keeps auto-exposure off the
/// critical path for large images; the stride means samples are spread across the whole
/// frame rather than taken from the top-left corner.
pub const MAX_ANALYSIS_PIXELS: usize = 1 << 20;

/// Smallest reference white that will be returned, to stop an almost entirely black
/// frame from producing an enormous gain.
pub const MIN_REFERENCE_WHITE: f32 = 1e-4;

/// Scene luminance above which a pixel is treated as a specular or emissive highlight and
/// excluded from the reference-white statistic.
///
/// A light bulb, a specular glint or a clipped sky gap sits at or above sensor saturation and
/// carries no usable information about where diffuse white should land. Anchoring on those
/// pixels is what makes an overcast scene containing fluorescent lights render about a stop
/// dark: the statistic sees the bulbs, not the sky. Measured on the owner's Panasonic RW2s,
/// excluding them moves the reference white from the bulbs to the diffuse highlights.
pub const SPECULAR_EXCLUSION: f32 = 0.98;

/// Default percentile treated as "reference white".
///
/// 99.5% means the brightest half a percent of the frame is allowed to roll off into
/// the tone curve's shoulder. That is gentler than dcraw's 1% clipping default, which
/// visibly burns out specular highlights.
pub const DEFAULT_PERCENTILE: f64 = 0.995;

/// Result of analysing an image's luminance distribution.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ExposureStats {
    /// Working-space luminance that should map to display white.
    pub reference_white: f32,
    /// Brightest luminance actually present.
    pub max_luminance: f32,
    /// Percentile the reference white was taken at.
    pub percentile: f64,
    /// Number of pixels examined (may be fewer than the image contains).
    pub pixels_analysed: usize,
    /// Sampled pixels at or above [`SPECULAR_EXCLUSION`], excluded from the percentile.
    pub specular_pixels_excluded: u64,
    /// True when the analysis found no usable signal and fell back to a neutral default.
    pub degenerate: bool,
}

impl ExposureStats {
    /// The linear gain that maps [`ExposureStats::reference_white`] onto 1.0.
    pub fn gain(&self) -> f32 {
        1.0 / self.reference_white.max(MIN_REFERENCE_WHITE)
    }
}

/// Analyse an image and return the reference white at `percentile`.
pub fn analyse(img: &ImageRgbF32, percentile: f64) -> ExposureStats {
    let percentile = percentile.clamp(0.0, 1.0);
    let luma = acescg_luma();
    let pixels = img.pixel_count();
    let data = img.data();

    if pixels == 0 {
        return ExposureStats {
            reference_white: 1.0,
            max_luminance: 0.0,
            percentile,
            pixels_analysed: 0,
            specular_pixels_excluded: 0,
            degenerate: true,
        };
    }

    // Ceiling division: truncating would sample up to twice the intended budget when
    // the image is only a little larger than the cap.
    let stride = pixels.div_ceil(MAX_ANALYSIS_PIXELS).max(1);
    let mut hist = [0u64; HISTOGRAM_BINS];
    let mut max_lum = 0.0f32;
    let mut analysed = 0usize;
    let mut specular = 0u64;
    let scale = HISTOGRAM_BINS as f32 / HISTOGRAM_MAX;
    let specular_bin = (SPECULAR_EXCLUSION * scale) as usize;

    for px in (0..pixels).step_by(stride) {
        let i = px * 3;
        if i + 2 >= data.len() {
            break;
        }
        let y = luma[0] * data[i] + luma[1] * data[i + 1] + luma[2] * data[i + 2];
        analysed += 1;
        if !(y > 0.0) {
            // Zero and non-finite values both land here; they cannot set a white point.
            continue;
        }
        if y > max_lum {
            max_lum = y;
        }
        let bin = (y * scale) as usize;
        let bin = bin.min(HISTOGRAM_BINS - 1);
        if bin >= specular_bin {
            specular += 1;
            continue;
        }
        hist[bin] += 1;
    }

    let mut positive: u64 = hist.iter().sum();
    if positive == 0 && specular > 0 {
        // A frame that is entirely at or above saturation (a photograph of a light box) has
        // no diffuse information to anchor on; fall back to including everything rather
        // than reporting a degenerate white.
        for px in (0..pixels).step_by(stride) {
            let i = px * 3;
            if i + 2 >= data.len() {
                break;
            }
            let y = luma[0] * data[i] + luma[1] * data[i + 1] + luma[2] * data[i + 2];
            if y > 0.0 {
                let bin = ((y * scale) as usize).min(HISTOGRAM_BINS - 1);
                hist[bin] += 1;
            }
        }
        positive = hist.iter().sum();
    }
    if positive == 0 || max_lum <= 0.0 {
        return ExposureStats {
            reference_white: 1.0,
            max_luminance: max_lum,
            percentile,
            pixels_analysed: analysed,
            specular_pixels_excluded: specular,
            degenerate: true,
        };
    }

    // Walk down from the top until the accumulated count reaches the number of pixels
    // that should lie above the reference white.
    //
    // This is integer arithmetic on purpose. Doing it in f64 looks equivalent but is
    // not: for percentile 0.995, `1.0 - 0.995` is 0.005000000000000004, so a frame with
    // exactly 50 bright pixels out of 10000 has target 50.00000000000004 and the
    // comparison `50 >= target` is false. The walk then falls straight through to the
    // dark majority and reports a reference white around 0.02 instead of 0.8, which
    // blows the image out. Counting pixels cannot have that off-by-epsilon failure.
    let target_count = ((1.0 - percentile) * positive as f64).round() as u64;
    let mut accumulated: u64 = 0;
    let bin_width = HISTOGRAM_MAX / HISTOGRAM_BINS as f32;
    for (idx, count) in hist.iter().enumerate().rev() {
        if *count == 0 {
            continue;
        }
        let before = accumulated;
        accumulated = accumulated.saturating_add(*count);
        if accumulated >= target_count {
            // Where inside this bin the target fell. `before` counts pixels strictly above
            // this bin and `accumulated - before` is this bin's population, so the fraction
            // of the bin above the reference is (target - before) / bin count. The
            // reference is that fraction below the bin's upper edge.
            let count = accumulated - before;
            let above_fraction = if count > 0 {
                (target_count.saturating_sub(before)) as f64 / count as f64
            } else {
                0.0
            };
            let upper = (idx as f32 + 1.0) * bin_width;
            let reference_white =
                (upper - above_fraction as f32 * bin_width).max(MIN_REFERENCE_WHITE);
            return ExposureStats {
                reference_white,
                max_luminance: max_lum,
                percentile,
                pixels_analysed: analysed,
                specular_pixels_excluded: specular,
                degenerate: false,
            };
        }
    }

    ExposureStats {
        reference_white: max_lum.max(MIN_REFERENCE_WHITE),
        max_luminance: max_lum,
        percentile,
        pixels_analysed: analysed,
        specular_pixels_excluded: specular,
        degenerate: false,
    }
}

/// Analyse using [`DEFAULT_PERCENTILE`].
pub fn analyse_default(img: &ImageRgbF32) -> ExposureStats {
    analyse(img, DEFAULT_PERCENTILE)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn constant_image(w: u32, h: u32, rgb: [f32; 3]) -> ImageRgbF32 {
        let mut img = ImageRgbF32::new(w, h);
        for px in img.data_mut().chunks_exact_mut(3) {
            px.copy_from_slice(&rgb);
        }
        img
    }

    #[test]
    fn a_flat_frame_reports_its_own_level_as_reference_white() {
        // Every pixel at the same luminance: any percentile is that luminance.
        let img = constant_image(64, 64, [0.25, 0.25, 0.25]);
        let stats = analyse(&img, 0.995);
        assert!(!stats.degenerate);
        assert!(
            (stats.reference_white - 0.25).abs() < 0.01,
            "expected ~0.25, got {}",
            stats.reference_white
        );
        assert!((stats.max_luminance - 0.25).abs() < 1e-4);
        assert!(
            (stats.gain() - 4.0).abs() < 0.2,
            "gain should be ~1/0.25 = 4, got {}",
            stats.gain()
        );
    }

    #[test]
    fn percentile_interpolates_down_from_the_top_of_the_bin() {
        // Values spread uniformly inside one histogram bin. The 99th percentile must land
        // near the top of the bin (10 of 1000 pixels above it), not near the bottom.
        let mut img = ImageRgbF32::new(40, 25);
        for (i, px) in img.data_mut().chunks_exact_mut(3).enumerate() {
            let v = 0.5 + (i as f32 / 999.0) * 0.0038;
            px.copy_from_slice(&[v, v, v]);
        }
        let stats = analyse(&img, 0.99);
        assert!(
            (0.5035..=0.5040).contains(&stats.reference_white),
            "99th percentile of values in [0.5000, 0.5038] was {}; it should sit near \
             0.5039, not near the bottom of the bin",
            stats.reference_white
        );
    }

    #[test]
    fn the_percentile_tracks_the_bright_tail_not_the_average() {
        // A frame that is mostly dark with a small bright region: the reference white
        // must sit near the bright region, because that is what a high percentile means.
        let mut img = ImageRgbF32::new(100, 100);
        for (px_idx, px) in img.data_mut().chunks_exact_mut(3).enumerate() {
            let v = if px_idx % 200 == 0 { 0.8 } else { 0.02 };
            px.copy_from_slice(&[v, v, v]);
        }
        let stats = analyse(&img, 0.995);
        assert!(
            stats.reference_white > 0.6,
            "reference white {} ignored the bright 0.5% of the frame",
            stats.reference_white
        );
        assert!(stats.max_luminance > 0.79);

        // The mean of that frame is ~0.024; a lower percentile should sit far below the
        // bright tail, which shows the percentile is actually being honoured.
        let low = analyse(&img, 0.50);
        assert!(
            low.reference_white < 0.1,
            "median reference white {} should follow the dark majority",
            low.reference_white
        );
    }

    #[test]
    fn a_black_frame_is_reported_as_degenerate_rather_than_dividing_by_zero() {
        let img = constant_image(32, 32, [0.0, 0.0, 0.0]);
        let stats = analyse(&img, DEFAULT_PERCENTILE);
        assert!(stats.degenerate, "an all-black frame has no white point");
        assert_eq!(stats.reference_white, 1.0);
        assert!(stats.gain().is_finite());
    }

    #[test]
    fn an_empty_image_does_not_panic() {
        let stats = analyse(&ImageRgbF32::new(0, 0), DEFAULT_PERCENTILE);
        assert!(stats.degenerate);
        assert_eq!(stats.pixels_analysed, 0);
    }

    #[test]
    fn specular_highlights_do_not_hijack_the_reference_white() {
        // A mostly-mid-tone frame with a small area of emissive highlights above saturation:
        // the reference white must come from the diffuse top end (0.5), not from the bulbs.
        let mut img = ImageRgbF32::new(100, 100);
        for (i, px) in img.data_mut().chunks_exact_mut(3).enumerate() {
            let v = if i % 500 == 0 { 1.4 } else { 0.5 };
            px.copy_from_slice(&[v, v, v]);
        }
        let stats = analyse(&img, 0.995);
        assert!(
            stats.specular_pixels_excluded > 0,
            "saturated pixels must be counted as excluded"
        );
        assert!(
            (stats.reference_white - 0.5).abs() < 0.02,
            "reference white {} followed the specular highlights instead of the diffuse top",
            stats.reference_white
        );

        // A frame that is entirely above saturation must still produce a usable white via
        // the fallback, not a degenerate one.
        let mut blown = ImageRgbF32::new(64, 64);
        for px in blown.data_mut().chunks_exact_mut(3) {
            px.copy_from_slice(&[1.2, 1.2, 1.2]);
        }
        let stats = analyse(&blown, 0.995);
        assert!(
            stats.reference_white > 0.9,
            "all-saturated frame got reference white {}",
            stats.reference_white
        );
    }

    #[test]
    fn analysis_is_deterministic_and_bounded_in_work() {
        let mut img = ImageRgbF32::new(2000, 2000);
        for (i, v) in img.data_mut().iter_mut().enumerate() {
            *v = ((i % 997) as f32) / 997.0;
        }
        let a = analyse(&img, DEFAULT_PERCENTILE);
        let b = analyse(&img, DEFAULT_PERCENTILE);
        assert_eq!(a, b, "the same image must produce the same exposure");
        assert!(
            a.pixels_analysed <= MAX_ANALYSIS_PIXELS + MAX_ANALYSIS_PIXELS / 4,
            "sampled {} pixels, expected to stay near the {} cap",
            a.pixels_analysed,
            MAX_ANALYSIS_PIXELS
        );
        assert!(a.pixels_analysed < img.pixel_count(), "should have strided");
    }

    #[test]
    fn out_of_range_values_do_not_corrupt_the_histogram() {
        let mut img = constant_image(8, 8, [0.5, 0.5, 0.5]);
        let d = img.data_mut();
        d[0] = f32::NAN;
        d[3] = f32::INFINITY;
        d[6] = -4.0;
        let stats = analyse(&img, DEFAULT_PERCENTILE);
        assert!(stats.reference_white.is_finite());
        assert!(stats.reference_white > 0.0);
    }
}
