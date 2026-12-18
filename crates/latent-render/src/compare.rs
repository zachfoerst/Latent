//! Reference comparison tooling (Phase 4, P4-6 / spec §12).
//!
//! Provides deterministic numeric image comparison metrics (max/mean per-channel error,
//! RMSE, PSNR, luminance SSIM, CIE ΔE76 mean/p99/max), tolerance checking derived from
//! measured baselines, controlled [`ReferenceBaseline`] manifests, and visual comparison
//! outputs (side-by-side, diff heatmap, and reference|candidate|diff triptych PNGs).

use std::fs::{self, File};
use std::io::BufWriter;
use std::path::Path;

use latent_core::image::ImageRgb8;
use latent_core::{Error, Result};
use serde::{Deserialize, Serialize};

/// Schema identifier for [`ReferenceBaseline`] JSON files.
pub const BASELINE_SCHEMA: &str = "latent-reference-baseline/v1";

/// Numeric comparison metrics between a reference and candidate RGB8 image.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ImageMetrics {
    /// Image width in pixels.
    pub width: u32,
    /// Image height in pixels.
    pub height: u32,
    /// Total pixel count (`width * height`).
    pub pixel_count: u64,
    /// Worst absolute difference across all pixels and channels (0..=255).
    pub max_abs_diff: u8,
    /// Worst absolute difference per RGB channel.
    pub channel_max_abs_diff: [u8; 3],
    /// Mean absolute difference across all channels and pixels (in 8-bit levels).
    pub mean_abs_diff: f64,
    /// Mean absolute difference per RGB channel (in 8-bit levels).
    pub channel_mean_abs_diff: [f64; 3],
    /// Root-mean-square error across all channels and pixels (in 8-bit levels).
    pub rmse: f64,
    /// Peak signal-to-noise ratio in dB (`None` when RMSE == 0, i.e., exact match = ∞ dB).
    pub psnr_db: Option<f64>,
    /// Mean luminance Structural Similarity Index (Wang et al. 2004, 8×8 windows, in `[-1, 1]`).
    pub ssim: f64,
    /// Percentage of pixels whose max channel error exceeds 1 8-bit level.
    pub pct_pixels_over_1: f64,
    /// Percentage of pixels whose max channel error exceeds 2 8-bit levels.
    pub pct_pixels_over_2: f64,
    /// Percentage of pixels whose max channel error exceeds 4 8-bit levels.
    pub pct_pixels_over_4: f64,
    /// Mean CIE76 ΔE across all pixels (computed in CIE L*a*b* assuming sRGB D65 input).
    pub delta_e76_mean: f64,
    /// 99th-percentile CIE76 ΔE across all pixels.
    pub delta_e76_p99: f64,
    /// Maximum CIE76 ΔE across all pixels.
    pub delta_e76_max: f64,
}

impl ImageMetrics {
    /// Human-readable PSNR string (`"inf dB"` for exact pixel identity).
    pub fn psnr_display(&self) -> String {
        match self.psnr_db {
            Some(db) => format!("{db:.2} dB"),
            None => "inf dB (exact)".to_string(),
        }
    }

    /// True if every pixel and channel matches bit-for-bit.
    pub fn is_exact(&self) -> bool {
        self.max_abs_diff == 0
    }
}

/// Numeric pass/fail tolerances for an image comparison.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ComparisonTolerance {
    /// Maximum allowed per-channel absolute difference (0..=255).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_abs_diff: Option<u8>,
    /// Minimum required PSNR in dB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_psnr_db: Option<f64>,
    /// Minimum required luminance SSIM (e.g. `0.995`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_ssim: Option<f64>,
    /// Maximum allowed mean CIE76 ΔE.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_delta_e_mean: Option<f64>,
    /// Maximum allowed 99th-percentile CIE76 ΔE.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_delta_e_p99: Option<f64>,
}

/// Outcome of evaluating [`ComparisonTolerance::check`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToleranceCheck {
    /// True if every configured threshold passed.
    pub passed: bool,
    /// Human-readable failure descriptions (empty when `passed == true`).
    pub failures: Vec<String>,
}

impl ComparisonTolerance {
    /// Strict parity tolerance suitable for GPU-vs-CPU or refactor regression checks
    /// (≤ 1 8-bit level, SSIM ≥ 0.999, mean ΔE ≤ 0.5).
    pub fn strict_parity() -> Self {
        Self {
            max_abs_diff: Some(1),
            min_psnr_db: Some(48.0),
            min_ssim: Some(0.999),
            max_delta_e_mean: Some(0.5),
            max_delta_e_p99: Some(1.5),
        }
    }

    /// Derive numeric tolerances directly from a measured baseline comparison with an
    /// explicit relative headroom factor (e.g. `0.15` for +15% margin above measured error).
    ///
    /// When `metrics` is an exact match (`max_abs_diff == 0`), a non-zero headroom still
    /// allows ±1 LSB rounding slack so cross-architecture builds stay stable; pass
    /// `headroom = 0.0` to require exact bit-for-bit identity.
    pub fn from_measured_baseline(metrics: &ImageMetrics, headroom: f64) -> Self {
        let h = headroom.clamp(0.0, 5.0);
        if metrics.is_exact() && h == 0.0 {
            return Self {
                max_abs_diff: Some(0),
                min_psnr_db: None,
                min_ssim: Some(1.0),
                max_delta_e_mean: Some(0.0),
                max_delta_e_p99: Some(0.0),
            };
        }
        let max_diff = ((f64::from(metrics.max_abs_diff) * (1.0 + h)).ceil() as u32)
            .max(if h > 0.0 { 1 } else { 0 })
            .min(255) as u8;
        let min_psnr_db = metrics
            .psnr_db
            .map(|db| (db - (db * h * 0.05).max(0.5)).max(0.0));
        let ssim_gap = (1.0 - metrics.ssim).max(0.0);
        let min_ssim = (1.0 - (ssim_gap * (1.0 + h)).max(if h > 0.0 { 0.001 } else { 0.0 }))
            .clamp(0.0, 1.0);
        let max_delta_e_mean = (metrics.delta_e76_mean * (1.0 + h))
            .max(if h > 0.0 { 0.25 } else { 0.0 });
        let max_delta_e_p99 = (metrics.delta_e76_p99 * (1.0 + h))
            .max(if h > 0.0 { 0.75 } else { 0.0 });

        Self {
            max_abs_diff: Some(max_diff),
            min_psnr_db,
            min_ssim: Some(min_ssim),
            max_delta_e_mean: Some(max_delta_e_mean),
            max_delta_e_p99: Some(max_delta_e_p99),
        }
    }

    /// Evaluate `metrics` against every configured tolerance bound.
    pub fn check(&self, metrics: &ImageMetrics) -> ToleranceCheck {
        let mut failures = Vec::new();
        if let Some(limit) = self.max_abs_diff {
            if metrics.max_abs_diff > limit {
                failures.push(format!(
                    "max_abs_diff {} exceeds limit {}",
                    metrics.max_abs_diff, limit
                ));
            }
        }
        if let Some(min_psnr) = self.min_psnr_db {
            if let Some(psnr) = metrics.psnr_db {
                if psnr < min_psnr {
                    failures.push(format!(
                        "PSNR {psnr:.2} dB is below minimum {min_psnr:.2} dB"
                    ));
                }
            }
        }
        if let Some(min_ssim) = self.min_ssim {
            if metrics.ssim < min_ssim {
                failures.push(format!(
                    "SSIM {:.6} is below minimum {:.6}",
                    metrics.ssim, min_ssim
                ));
            }
        }
        if let Some(max_de) = self.max_delta_e_mean {
            if metrics.delta_e76_mean > max_de {
                failures.push(format!(
                    "mean delta-E76 {:.4} exceeds limit {:.4}",
                    metrics.delta_e76_mean, max_de
                ));
            }
        }
        if let Some(max_de99) = self.max_delta_e_p99 {
            if metrics.delta_e76_p99 > max_de99 {
                failures.push(format!(
                    "p99 delta-E76 {:.4} exceeds limit {:.4}",
                    metrics.delta_e76_p99, max_de99
                ));
            }
        }
        ToleranceCheck {
            passed: failures.is_empty(),
            failures,
        }
    }
}

/// Convert an sRGB byte `[0..=255]` to linear light `[0..=1]`.
#[inline]
fn srgb_u8_to_linear(v: u8) -> f64 {
    let x = f64::from(v) / 255.0;
    if x <= 0.04045 {
        x / 12.92
    } else {
        ((x + 0.055) / 1.055).powf(2.4)
    }
}

/// Convert sRGB `[u8; 3]` to CIE L*a*b* (D65 reference white).
#[inline]
fn srgb_to_lab(rgb: [u8; 3]) -> [f64; 3] {
    let r = srgb_u8_to_linear(rgb[0]);
    let g = srgb_u8_to_linear(rgb[1]);
    let b = srgb_u8_to_linear(rgb[2]);

    // IEC 61966-2-1 sRGB -> XYZ (D65)
    let x = (0.4124564 * r + 0.3575761 * g + 0.1804375 * b) / 0.95047;
    let y = 0.2126729 * r + 0.7151522 * g + 0.0721750 * b;
    let z = (0.0193339 * r + 0.1191920 * g + 0.9503041 * b) / 1.08883;

    #[inline]
    fn f(t: f64) -> f64 {
        const EPSILON: f64 = 216.0 / 24389.0;
        const KAPPA: f64 = 24389.0 / 27.0;
        if t > EPSILON {
            t.cbrt()
        } else {
            (KAPPA * t + 16.0) / 116.0
        }
    }

    let fx = f(x);
    let fy = f(y);
    let fz = f(z);
    [116.0 * fy - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz)]
}

#[inline]
fn luma_u8(rgb: &[u8]) -> f64 {
    0.2126 * f64::from(rgb[0]) + 0.7152 * f64::from(rgb[1]) + 0.0722 * f64::from(rgb[2])
}

/// Compute mean luminance SSIM over non-overlapping 8×8 windows (or one whole-image window
/// when either dimension is < 8).
fn compute_luminance_ssim(a: &ImageRgb8, b: &ImageRgb8) -> f64 {
    let w = a.width() as usize;
    let h = a.height() as usize;
    let da = a.data();
    let db = b.data();

    const C1: f64 = (0.01 * 255.0) * (0.01 * 255.0);
    const C2: f64 = (0.03 * 255.0) * (0.03 * 255.0);

    let win = 8usize;
    let eval_block = |x0: usize, y0: usize, bw: usize, bh: usize| -> f64 {
        let n = (bw * bh) as f64;
        let mut sum_x = 0.0f64;
        let mut sum_y = 0.0f64;
        for y in y0..(y0 + bh) {
            for x in x0..(x0 + bw) {
                let idx = (y * w + x) * 3;
                sum_x += luma_u8(&da[idx..idx + 3]);
                sum_y += luma_u8(&db[idx..idx + 3]);
            }
        }
        let mu_x = sum_x / n;
        let mu_y = sum_y / n;
        let mut var_x = 0.0f64;
        let mut var_y = 0.0f64;
        let mut cov = 0.0f64;
        for y in y0..(y0 + bh) {
            for x in x0..(x0 + bw) {
                let idx = (y * w + x) * 3;
                let dx = luma_u8(&da[idx..idx + 3]) - mu_x;
                let dy = luma_u8(&db[idx..idx + 3]) - mu_y;
                var_x += dx * dx;
                var_y += dy * dy;
                cov += dx * dy;
            }
        }
        let denom_n = (n - 1.0).max(1.0);
        var_x /= denom_n;
        var_y /= denom_n;
        cov /= denom_n;

        let num = (2.0 * mu_x * mu_y + C1) * (2.0 * cov + C2);
        let den = (mu_x * mu_x + mu_y * mu_y + C1) * (var_x + var_y + C2);
        if den > 0.0 { num / den } else { 1.0 }
    };

    if w < win || h < win {
        return eval_block(0, 0, w, h);
    }

    let mut total = 0.0f64;
    let mut blocks = 0u64;
    let mut y = 0;
    while y + win <= h {
        let mut x = 0;
        while x + win <= w {
            total += eval_block(x, y, win, win);
            blocks += 1;
            x += win;
        }
        y += win;
    }
    if blocks == 0 { 1.0 } else { total / blocks as f64 }
}

/// Compare two same-sized RGB8 images and compute full numeric quality metrics.
pub fn compare_images(reference: &ImageRgb8, candidate: &ImageRgb8) -> Result<ImageMetrics> {
    if reference.width() != candidate.width() || reference.height() != candidate.height() {
        return Err(Error::engine("compare", format!(
            "cannot compare images of different sizes: reference is {}x{}, candidate is {}x{}",
            reference.width(),
            reference.height(),
            candidate.width(),
            candidate.height()
        )));
    }
    let width = reference.width();
    let height = reference.height();
    let pixel_count = u64::from(width) * u64::from(height);
    if pixel_count == 0 {
        return Err(Error::engine("compare", "cannot compare empty images"));
    }

    let ref_data = reference.data();
    let cand_data = candidate.data();

    let mut max_abs_diff = 0u8;
    let mut channel_max = [0u8; 3];
    let mut channel_sum_abs = [0u64; 3];
    let mut sum_sq = 0u64;
    let mut over_1 = 0u64;
    let mut over_2 = 0u64;
    let mut over_4 = 0u64;

    let mut delta_es = Vec::with_capacity(pixel_count as usize);
    let mut delta_e_sum = 0.0f64;
    let mut delta_e_max = 0.0f64;

    for (rp, cp) in ref_data.chunks_exact(3).zip(cand_data.chunks_exact(3)) {
        let mut px_max = 0u8;
        for c in 0..3 {
            let d = rp[c].abs_diff(cp[c]);
            if d > channel_max[c] {
                channel_max[c] = d;
            }
            if d > px_max {
                px_max = d;
            }
            channel_sum_abs[c] += u64::from(d);
            let du = u64::from(d);
            sum_sq += du * du;
        }
        if px_max > max_abs_diff {
            max_abs_diff = px_max;
        }
        if px_max > 1 {
            over_1 += 1;
        }
        if px_max > 2 {
            over_2 += 1;
        }
        if px_max > 4 {
            over_4 += 1;
        }

        let de = if rp == cp {
            0.0
        } else {
            let la = srgb_to_lab([rp[0], rp[1], rp[2]]);
            let lb = srgb_to_lab([cp[0], cp[1], cp[2]]);
            let dl = la[0] - lb[0];
            let da = la[1] - lb[1];
            let db = la[2] - lb[2];
            (dl * dl + da * da + db * db).sqrt()
        };
        delta_e_sum += de;
        if de > delta_e_max {
            delta_e_max = de;
        }
        delta_es.push(de);
    }

    delta_es.sort_by(|a, b| a.total_cmp(b));
    let p99_idx = (((delta_es.len() - 1) as f64) * 0.99).round() as usize;
    let delta_e76_p99 = delta_es[p99_idx.min(delta_es.len() - 1)];
    let delta_e76_mean = delta_e_sum / pixel_count as f64;

    let samples = (pixel_count * 3) as f64;
    let total_abs = (channel_sum_abs[0] + channel_sum_abs[1] + channel_sum_abs[2]) as f64;
    let mean_abs_diff = total_abs / samples;
    let channel_mean_abs_diff = [
        channel_sum_abs[0] as f64 / pixel_count as f64,
        channel_sum_abs[1] as f64 / pixel_count as f64,
        channel_sum_abs[2] as f64 / pixel_count as f64,
    ];
    let mse = sum_sq as f64 / samples;
    let rmse = mse.sqrt();
    let psnr_db = if mse == 0.0 {
        None
    } else {
        Some(10.0 * ((255.0 * 255.0) / mse).log10())
    };
    let ssim = compute_luminance_ssim(reference, candidate);

    Ok(ImageMetrics {
        width,
        height,
        pixel_count,
        max_abs_diff,
        channel_max_abs_diff: channel_max,
        mean_abs_diff,
        channel_mean_abs_diff,
        rmse,
        psnr_db,
        ssim,
        pct_pixels_over_1: (over_1 as f64 / pixel_count as f64) * 100.0,
        pct_pixels_over_2: (over_2 as f64 / pixel_count as f64) * 100.0,
        pct_pixels_over_4: (over_4 as f64 / pixel_count as f64) * 100.0,
        delta_e76_mean,
        delta_e76_p99,
        delta_e76_max: delta_e_max,
    })
}

/// Map normalized error `t` in `[0, 1]` to a high-contrast heatmap RGB triple
/// (0 = black, 0.25 = deep blue, 0.5 = cyan/emerald, 0.75 = yellow, 1.0 = red).
#[inline]
fn heatmap_color(t: f32) -> [u8; 3] {
    let t = t.clamp(0.0, 1.0);
    if t <= 0.0 {
        return [0, 0, 0];
    }
    let stops: [(f32, [f32; 3]); 5] = [
        (0.00, [0.0, 0.0, 0.0]),
        (0.25, [30.0, 80.0, 220.0]),
        (0.50, [20.0, 210.0, 180.0]),
        (0.75, [250.0, 220.0, 30.0]),
        (1.00, [255.0, 40.0, 30.0]),
    ];
    for w in stops.windows(2) {
        let (t0, c0) = w[0];
        let (t1, c1) = w[1];
        if t <= t1 {
            let u = (t - t0) / (t1 - t0);
            return [
                (c0[0] + (c1[0] - c0[0]) * u).round().clamp(0.0, 255.0) as u8,
                (c0[1] + (c1[1] - c0[1]) * u).round().clamp(0.0, 255.0) as u8,
                (c0[2] + (c1[2] - c0[2]) * u).round().clamp(0.0, 255.0) as u8,
            ];
        }
    }
    [255, 40, 30]
}

/// Render an amplified per-pixel diff heatmap between `reference` and `candidate`.
///
/// `amplification` multiplies the per-pixel error before normalizing by 255 (e.g. `8.0`
/// maps a 32-level error to full red and makes 1–4 level differences clearly visible).
pub fn render_diff_heatmap(
    reference: &ImageRgb8,
    candidate: &ImageRgb8,
    amplification: f32,
) -> Result<ImageRgb8> {
    if reference.width() != candidate.width() || reference.height() != candidate.height() {
        return Err(Error::engine("compare", "diff heatmap requires matching image dimensions"));
    }
    let amp = if amplification.is_finite() && amplification > 0.0 {
        amplification
    } else {
        8.0
    };
    let mut out = Vec::with_capacity(reference.data().len());
    for (rp, cp) in reference
        .data()
        .chunks_exact(3)
        .zip(candidate.data().chunks_exact(3))
    {
        let d = rp[0]
            .abs_diff(cp[0])
            .max(rp[1].abs_diff(cp[1]))
            .max(rp[2].abs_diff(cp[2]));
        let t = (f32::from(d) * amp) / 255.0;
        out.extend_from_slice(&heatmap_color(t));
    }
    ImageRgb8::from_raw(reference.width(), reference.height(), out)
}

/// Join two images horizontally `[left | divider | right]` for side-by-side visual review.
pub fn render_side_by_side(
    left: &ImageRgb8,
    right: &ImageRgb8,
    divider_px: u32,
) -> Result<ImageRgb8> {
    let lw = left.width() as usize;
    let lh = left.height() as usize;
    let rw = right.width() as usize;
    let rh = right.height() as usize;
    let div = divider_px as usize;
    let out_w = lw + div + rw;
    let out_h = lh.max(rh);
    if out_w == 0 || out_h == 0 {
        return Err(Error::engine("compare", "cannot render side-by-side for empty images"));
    }

    let mut buf = vec![24u8; out_w * out_h * 3];
    for y in 0..out_h {
        let row_out = y * out_w * 3;
        if y < lh {
            let src = &left.data()[y * lw * 3..(y + 1) * lw * 3];
            buf[row_out..row_out + lw * 3].copy_from_slice(src);
        }
        for dx in 0..div {
            let p = row_out + (lw + dx) * 3;
            buf[p] = 220;
            buf[p + 1] = 220;
            buf[p + 2] = 220;
        }
        if y < rh {
            let src = &right.data()[y * rw * 3..(y + 1) * rw * 3];
            let dst = row_out + (lw + div) * 3;
            buf[dst..dst + rw * 3].copy_from_slice(src);
        }
    }
    ImageRgb8::from_raw(out_w as u32, out_h as u32, buf)
}

/// Render a 3-panel visual comparison `[Reference | Candidate | Amplified Diff Heatmap]`.
pub fn render_triptych(
    reference: &ImageRgb8,
    candidate: &ImageRgb8,
    amplification: f32,
    divider_px: u32,
) -> Result<ImageRgb8> {
    let heatmap = render_diff_heatmap(reference, candidate, amplification)?;
    let pair = render_side_by_side(reference, candidate, divider_px)?;
    render_side_by_side(&pair, &heatmap, divider_px)
}

/// Compute the deterministic BLAKE3 hex digest of an RGB8 image's dimensions and pixels.
pub fn image_pixel_blake3(image: &ImageRgb8) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(&image.width().to_le_bytes());
    hasher.update(&image.height().to_le_bytes());
    hasher.update(image.data());
    hasher.finalize().to_hex().to_string()
}

/// Compute per-channel mean pixel values `[R, G, B]` in `0..=255`.
pub fn image_channel_means(image: &ImageRgb8) -> [f64; 3] {
    let n = (u64::from(image.width()) * u64::from(image.height())).max(1) as f64;
    let mut sums = [0u64; 3];
    for px in image.data().chunks_exact(3) {
        sums[0] += u64::from(px[0]);
        sums[1] += u64::from(px[1]);
        sums[2] += u64::from(px[2]);
    }
    [sums[0] as f64 / n, sums[1] as f64 / n, sums[2] as f64 / n]
}

/// Controlled reference-render baseline manifest (`latent-reference-baseline/v1`).
///
/// Captures a controlled render's exact pixel hash, dimensions, per-channel means, optional
/// measured metrics against an external reference PNG, and the derived numeric tolerance so
/// future builds can verify against the baseline deterministically.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReferenceBaseline {
    /// Must equal [`BASELINE_SCHEMA`].
    pub schema: String,
    /// Human-readable label for this reference case.
    pub label: String,
    /// Source filename (no absolute path required so manifests stay portable).
    pub source_name: String,
    /// Description of the pipeline configuration used to produce the baseline.
    pub render_pipeline: String,
    /// Rendered image width.
    pub width: u32,
    /// Rendered image height.
    pub height: u32,
    /// Deterministic BLAKE3 digest of the rendered RGB8 pixels.
    pub pixel_blake3: String,
    /// Per-channel mean pixel values `[R, G, B]` in 0..=255.
    pub channel_means: [f64; 3],
    /// Measured metrics against an external reference render, if one was provided.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub measured_against_reference: Option<ImageMetrics>,
    /// Numeric tolerances derived from the baseline for subsequent regression checks.
    pub tolerance: ComparisonTolerance,
}

/// Result of verifying a candidate render against a [`ReferenceBaseline`].
#[derive(Clone, Debug)]
pub struct BaselineVerification {
    /// True if all checks passed.
    pub passed: bool,
    /// True if the candidate's pixel BLAKE3 matches the baseline byte-for-byte.
    pub exact_hash_match: bool,
    /// Candidate's computed pixel BLAKE3 digest.
    pub candidate_blake3: String,
    /// Metrics computed against the reference image, when a reference image was supplied.
    pub metrics: Option<ImageMetrics>,
    /// Failure explanations (empty when `passed == true`).
    pub failures: Vec<String>,
}

impl ReferenceBaseline {
    /// Construct a new controlled baseline from a rendered image and optional reference image.
    pub fn from_render(
        label: impl Into<String>,
        source_name: impl Into<String>,
        render_pipeline: impl Into<String>,
        rendered: &ImageRgb8,
        reference: Option<&ImageRgb8>,
        headroom: f64,
    ) -> Result<Self> {
        let measured = match reference {
            Some(ref_img) => Some(compare_images(ref_img, rendered)?),
            None => None,
        };
        let tolerance = match &measured {
            Some(m) => ComparisonTolerance::from_measured_baseline(m, headroom),
            None => ComparisonTolerance::strict_parity(),
        };
        Ok(Self {
            schema: BASELINE_SCHEMA.to_string(),
            label: label.into(),
            source_name: source_name.into(),
            render_pipeline: render_pipeline.into(),
            width: rendered.width(),
            height: rendered.height(),
            pixel_blake3: image_pixel_blake3(rendered),
            channel_means: image_channel_means(rendered),
            measured_against_reference: measured,
            tolerance,
        })
    }

    /// Serialize to pretty JSON.
    pub fn to_json_pretty(&self) -> Result<String> {
        serde_json::to_string_pretty(self)
            .map_err(|e| Error::engine("compare", format!("cannot serialize reference baseline: {e}")))
    }

    /// Parse and validate a baseline JSON document.
    pub fn from_json_str(s: &str) -> Result<Self> {
        let b: Self = serde_json::from_str(s)
            .map_err(|e| Error::engine("compare", format!("invalid reference baseline JSON: {e}")))?;
        if b.schema != BASELINE_SCHEMA {
            return Err(Error::engine("compare", format!(
                "unsupported reference baseline schema {:?} (expected {BASELINE_SCHEMA:?})",
                b.schema
            )));
        }
        Ok(b)
    }

    /// Read a baseline manifest from disk.
    pub fn read_file(path: &Path) -> Result<Self> {
        let text = fs::read_to_string(path).map_err(|e| Error::io(path, e.to_string()))?;
        Self::from_json_str(&text)
    }

    /// Write a baseline manifest to disk.
    pub fn write_file(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|e| Error::io(parent, e.to_string()))?;
            }
        }
        let json = self.to_json_pretty()?;
        fs::write(path, json).map_err(|e| Error::io(path, e.to_string()))
    }

    /// Verify a candidate render against this baseline.
    ///
    /// - Always validates dimensions and computes the candidate's pixel BLAKE3 digest.
    /// - If `reference_image` is supplied, computes full [`ImageMetrics`] and evaluates
    ///   `self.tolerance`.
    /// - If `reference_image` is `None`, checks exact BLAKE3 identity (or, when
    ///   `max_abs_diff > 0` is configured, verifies per-channel mean drift is within
    ///   `max_abs_diff`).
    pub fn verify_against_image(
        &self,
        candidate: &ImageRgb8,
        reference_image: Option<&ImageRgb8>,
    ) -> Result<BaselineVerification> {
        let mut failures = Vec::new();
        if candidate.width() != self.width || candidate.height() != self.height {
            failures.push(format!(
                "dimensions {}x{} do not match baseline {}x{}",
                candidate.width(),
                candidate.height(),
                self.width,
                self.height
            ));
        }

        let candidate_blake3 = image_pixel_blake3(candidate);
        let exact_hash_match = candidate_blake3 == self.pixel_blake3;

        let metrics = if let Some(ref_img) = reference_image {
            if failures.is_empty() {
                let m = compare_images(ref_img, candidate)?;
                let check = self.tolerance.check(&m);
                failures.extend(check.failures);
                Some(m)
            } else {
                None
            }
        } else {
            if !exact_hash_match {
                let allow_drift = f64::from(self.tolerance.max_abs_diff.unwrap_or(0));
                if allow_drift == 0.0 {
                    failures.push(format!(
                        "pixel BLAKE3 mismatch: expected {}, got {}",
                        self.pixel_blake3, candidate_blake3
                    ));
                } else {
                    let means = image_channel_means(candidate);
                    for (ch, name) in [(0, "R"), (1, "G"), (2, "B")] {
                        let diff = (means[ch] - self.channel_means[ch]).abs();
                        if diff > allow_drift {
                            failures.push(format!(
                                "channel {name} mean drifted by {diff:.3} (limit {allow_drift:.3}; baseline {:.3}, got {:.3})",
                                self.channel_means[ch], means[ch]
                            ));
                        }
                    }
                }
            }
            None
        };

        Ok(BaselineVerification {
            passed: failures.is_empty(),
            exact_hash_match,
            candidate_blake3,
            metrics,
            failures,
        })
    }
}

/// Load a PNG file (RGB, RGBA, Grayscale, Grayscale+Alpha; 8-bit or 16-bit) as [`ImageRgb8`].
pub fn load_png_rgb8(path: &Path) -> Result<ImageRgb8> {
    let file = File::open(path).map_err(|e| Error::io(path, e.to_string()))?;
    let mut decoder = png::Decoder::new(std::io::BufReader::new(file));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder
        .read_info()
        .map_err(|e| Error::engine("compare", format!("cannot decode PNG {}: {e}", path.display())))?;
    let buf_size = reader
        .output_buffer_size()
        .ok_or_else(|| Error::engine("compare", format!("PNG {} exceeds memory limit", path.display())))?;
    let mut buf = vec![0u8; buf_size];
    let info = reader
        .next_frame(&mut buf)
        .map_err(|e| Error::engine("compare", format!("cannot read PNG frame {}: {e}", path.display())))?;
    let bytes = &buf[..info.buffer_size()];

    let rgb = match info.color_type {
        png::ColorType::Rgb => bytes.to_vec(),
        png::ColorType::Rgba => {
            let mut out = Vec::with_capacity((info.width * info.height * 3) as usize);
            for px in bytes.chunks_exact(4) {
                out.extend_from_slice(&px[..3]);
            }
            out
        }
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity((info.width * info.height * 3) as usize);
            for &g in bytes {
                out.extend_from_slice(&[g, g, g]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity((info.width * info.height * 3) as usize);
            for px in bytes.chunks_exact(2) {
                out.extend_from_slice(&[px[0], px[0], px[0]]);
            }
            out
        }
        other => {
            return Err(Error::engine("compare", format!(
                "unsupported PNG color type {other:?} in {}",
                path.display()
            )));
        }
    };

    ImageRgb8::from_raw(info.width, info.height, rgb)
}

/// Write an [`ImageRgb8`] as an 8-bit RGB PNG file.
pub fn write_png_rgb8(image: &ImageRgb8, path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| Error::io(parent, e.to_string()))?;
        }
    }
    let file = File::create(path).map_err(|e| Error::io(path, e.to_string()))?;
    let mut encoder = png::Encoder::new(BufWriter::new(file), image.width(), image.height());
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder
        .write_header()
        .map_err(|e| Error::io(path, format!("PNG header failed: {e}")))?;
    writer
        .write_image_data(image.data())
        .map_err(|e| Error::io(path, format!("PNG write failed: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gradient_image(w: u32, h: u32, offset: i16) -> ImageRgb8 {
        let mut data = Vec::with_capacity((w * h * 3) as usize);
        for y in 0..h {
            for x in 0..w {
                let r = ((x * 255 / w.max(1)) as i16 + offset).clamp(0, 255) as u8;
                let g = ((y * 255 / h.max(1)) as i16 + offset).clamp(0, 255) as u8;
                let b = (((x + y) * 127 / (w + h).max(1)) as i16 + offset).clamp(0, 255) as u8;
                data.extend_from_slice(&[r, g, b]);
            }
        }
        ImageRgb8::from_raw(w, h, data).unwrap()
    }

    #[test]
    fn identical_images_score_exact_zero_error_and_ssim_one() {
        let a = gradient_image(32, 24, 0);
        let b = a.clone();
        let m = compare_images(&a, &b).unwrap();
        assert!(m.is_exact());
        assert_eq!(m.max_abs_diff, 0);
        assert_eq!(m.mean_abs_diff, 0.0);
        assert_eq!(m.rmse, 0.0);
        assert_eq!(m.psnr_db, None);
        assert!((m.ssim - 1.0).abs() < 1e-12);
        assert_eq!(m.delta_e76_mean, 0.0);
        assert_eq!(m.delta_e76_p99, 0.0);
    }

    #[test]
    fn uniform_shift_produces_expected_rmse_psnr_and_tolerance_checks() {
        // Interior constant mid-grey shifted by +2 levels -> exact RMSE = 2.0,
        // PSNR = 20 * log10(255 / 2) ≈ 42.1102 dB.
        let a = ImageRgb8::from_raw(16, 16, vec![120u8; 16 * 16 * 3]).unwrap();
        let b = ImageRgb8::from_raw(16, 16, vec![122u8; 16 * 16 * 3]).unwrap();
        let m = compare_images(&a, &b).unwrap();
        assert_eq!(m.max_abs_diff, 2);
        assert!((m.rmse - 2.0).abs() < 1e-9);
        let expected_psnr = 20.0 * (255.0f64 / 2.0).log10();
        assert!((m.psnr_db.unwrap() - expected_psnr).abs() < 1e-6);
        assert!(m.delta_e76_mean > 0.1 && m.delta_e76_mean < 2.0);
        assert!(m.ssim > 0.99);

        // Strict parity fails (max_abs_diff limit is 1).
        let strict = ComparisonTolerance::strict_parity().check(&m);
        assert!(!strict.passed);
        assert!(!strict.failures.is_empty());

        // Tolerance derived from this measured baseline with 15% headroom passes.
        let derived = ComparisonTolerance::from_measured_baseline(&m, 0.15);
        assert!(derived.check(&m).passed);
    }

    #[test]
    fn visual_outputs_have_expected_dimensions_and_highlight_differences() {
        let a = gradient_image(24, 16, 0);
        let b = gradient_image(24, 16, 12);

        let sbs = render_side_by_side(&a, &b, 2).unwrap();
        assert_eq!(sbs.width(), 24 * 2 + 2);
        assert_eq!(sbs.height(), 16);

        let heat = render_diff_heatmap(&a, &b, 8.0).unwrap();
        assert_eq!(heat.width(), 24);
        assert_eq!(heat.height(), 16);
        // Non-zero diff produces non-black pixels in the heatmap.
        assert!(heat.data().iter().any(|&v| v > 100));

        let tri = render_triptych(&a, &b, 8.0, 2).unwrap();
        assert_eq!(tri.width(), 24 * 3 + 4);
        assert_eq!(tri.height(), 16);
    }

    #[test]
    fn reference_baseline_round_trips_and_verifies_renders() {
        let ref_img = gradient_image(24, 16, 0);
        let cand_ok = gradient_image(24, 16, 2);
        let cand_bad = gradient_image(24, 16, 30);

        let baseline = ReferenceBaseline::from_render(
            "grey-card",
            "grey.dng",
            "LibRaw AHD -> AP1 -> ACES -> sRGB",
            &cand_ok,
            Some(&ref_img),
            0.20,
        )
        .unwrap();

        let json = baseline.to_json_pretty().unwrap();
        let parsed = ReferenceBaseline::from_json_str(&json).unwrap();
        assert_eq!(parsed.pixel_blake3, baseline.pixel_blake3);

        let ok = parsed
            .verify_against_image(&cand_ok, Some(&ref_img))
            .unwrap();
        assert!(ok.passed && ok.exact_hash_match);

        let bad = parsed
            .verify_against_image(&cand_bad, Some(&ref_img))
            .unwrap();
        assert!(!bad.passed && !bad.exact_hash_match);
    }

    #[test]
    fn png_round_trip_preserves_pixels() {
        let img = gradient_image(20, 14, 0);
        let dir = std::env::temp_dir().join(format!(
            "latent-compare-png-test-{}",
            std::process::id()
        ));
        let path = dir.join("roundtrip.png");
        write_png_rgb8(&img, &path).unwrap();
        let loaded = load_png_rgb8(&path).unwrap();
        assert_eq!(img.width(), loaded.width());
        assert_eq!(img.height(), loaded.height());
        assert_eq!(img.data(), loaded.data());
        let _ = fs::remove_dir_all(&dir);
    }
}
