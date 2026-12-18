//! Demosaic algorithm and highlight-reconstruction quality benchmark (P4-1).
//!
//! Runs a real RAW file through all 7 LibRaw Bayer demosaic algorithms (`Fast`, `Vng`,
//! `Ppg`, `Ahd`, `Dcb`, `Dht`, `Aahd`) and through all highlight recovery modes (`Clip`,
//! `Unclip`, `Blend`, `Reconstruct(3/5/9)`), measuring decode latency, high-frequency
//! chroma false-colour / zippering, edge sharpness, and highlight headroom.

use std::path::{Path, PathBuf};

use latent_color::spaces::acescg_luma;
use latent_core::error::Result;
use latent_core::image::ImageRgbF32;
use latent_raw::{DecodeOptions, Demosaic, HighlightMode};

use crate::decode_to_working_space;

/// Quality & timing measurements for a single demosaic algorithm.
#[derive(Clone, Debug)]
pub struct DemosaicBenchRow {
    /// Demosaic algorithm tested.
    pub algorithm: Demosaic,
    /// LibRaw unpack + demosaic + camera matrix wall time in milliseconds.
    pub decode_ms: f64,
    /// Conversion to scene-linear ACEScg wall time in milliseconds.
    pub to_working_space_ms: f64,
    /// Total decode + working-space wall time in milliseconds.
    pub total_ms: f64,
    /// Output dimensions.
    pub width: u32,
    /// Output dimensions.
    pub height: u32,
    /// Normalized RMS opponent chroma in the interior of the frame (lower = less false
    /// colour / zippering on neutral high-frequency detail).
    pub chroma_rms: f64,
    /// Mean luminance gradient magnitude (higher = crisper preserved edge detail).
    pub edge_energy: f64,
    /// Minimum scene-linear sample value.
    pub scene_min: f32,
    /// Maximum scene-linear sample value.
    pub scene_max: f32,
}

/// Quality & headroom measurements for a single highlight recovery mode.
#[derive(Clone, Debug)]
pub struct HighlightBenchRow {
    /// Highlight recovery mode tested.
    pub mode: HighlightMode,
    /// LibRaw decode wall time in milliseconds.
    pub decode_ms: f64,
    /// Minimum scene-linear sample value.
    pub scene_min: f32,
    /// Maximum scene-linear sample value.
    pub scene_max: f32,
    /// Mean ACEScg luminance across the frame.
    pub mean_luma: f64,
    /// Percentage of pixels with any channel exceeding 1.0 (recovered highlight headroom).
    pub above_one_pct: f64,
    /// RMS chroma among the brightest 5% of pixels (lower = neutral highlight roll-off
    /// instead of magenta/pink channel-clipped casts).
    pub highlight_chroma_rms: f64,
}

/// Complete demosaic & highlight quality comparison report for one RAW file.
#[derive(Clone, Debug)]
pub struct DemosaicBenchmarkReport {
    /// Path to the benchmarked RAW file.
    pub path: PathBuf,
    /// Camera make & model reported by LibRaw.
    pub camera: String,
    /// Full-frame width.
    pub width: u32,
    /// Full-frame height.
    pub height: u32,
    /// Measurements across all 7 Bayer demosaic algorithms.
    pub demosaic_rows: Vec<DemosaicBenchRow>,
    /// Measurements across highlight recovery modes.
    pub highlight_rows: Vec<HighlightBenchRow>,
}

impl DemosaicBenchmarkReport {
    /// Render a readable tabular summary for CLI output and logs.
    pub fn format_table(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "Demosaic & Highlight Benchmark\nfile:   {}\ncamera: {} ({}x{})\n\n",
            self.path.display(),
            self.camera,
            self.width,
            self.height
        ));
        out.push_str(
            "DEMOSAIC ALGORITHMS\n\
             Algorithm  Decode(ms)  WorkSp(ms)  Total(ms)  ChromaRMS  EdgeEnergy  Range\n\
             ---------  ----------  ----------  ---------  ---------  ----------  -----------------\n",
        );
        for r in &self.demosaic_rows {
            out.push_str(&format!(
                "{:<9}  {:>10.2}  {:>10.2}  {:>9.2}  {:>9.5}  {:>10.5}  [{:.4}, {:.4}]\n",
                r.algorithm.name(),
                r.decode_ms,
                r.to_working_space_ms,
                r.total_ms,
                r.chroma_rms,
                r.edge_energy,
                r.scene_min,
                r.scene_max,
            ));
        }

        out.push_str(
            "\nHIGHLIGHT RECOVERY MODES (using base demosaic)\n\
             Mode            Decode(ms)  MeanLuma  >1.0(%)   HiChromaRMS  Range\n\
             --------------  ----------  --------  --------  -----------  -----------------\n",
        );
        for h in &self.highlight_rows {
            let mode_name = match h.mode {
                HighlightMode::Reconstruct(n) => format!("reconstruct:{}", n.clamp(3, 9)),
                other => other.label().to_string(),
            };
            out.push_str(&format!(
                "{:<14}  {:>10.2}  {:>8.5}  {:>7.3}%  {:>11.5}  [{:.4}, {:.4}]\n",
                mode_name,
                h.decode_ms,
                h.mean_luma,
                h.above_one_pct,
                h.highlight_chroma_rms,
                h.scene_min,
                h.scene_max,
            ));
        }
        out
    }
}

fn luma_rgb(r: f64, g: f64, b: f64) -> f64 {
    let w = acescg_luma();
    w[0] as f64 * r + w[1] as f64 * g + w[2] as f64 * b
}

/// Measure chroma RMS and luminance edge energy in the interior of a scene-linear image
/// (skipping a 4-pixel border so boundary demosaic padding does not skew comparisons).
pub fn measure_demosaic_metrics(image: &ImageRgbF32) -> (f64, f64) {
    let w = image.width() as usize;
    let h = image.height() as usize;
    if w < 10 || h < 10 {
        return (0.0, 0.0);
    }
    let data = image.data();
    let border = 4usize;

    let mut chroma_sq_sum = 0.0f64;
    let mut luma_sum = 0.0f64;
    let mut edge_sum = 0.0f64;
    let mut count = 0u64;

    let luma_at = |x: usize, y: usize| -> f64 {
        let i = (y * w + x) * 3;
        luma_rgb(data[i] as f64, data[i + 1] as f64, data[i + 2] as f64)
    };

    for y in border..(h - border) {
        for x in border..(w - border) {
            let i = (y * w + x) * 3;
            let r = data[i] as f64;
            let g = data[i + 1] as f64;
            let b = data[i + 2] as f64;
            let y_val = luma_rgb(r, g, b);
            let dr = r - y_val;
            let dg = g - y_val;
            let db = b - y_val;
            chroma_sq_sum += (dr * dr + dg * dg + db * db) / 3.0;
            luma_sum += y_val.max(0.0);

            let gx = luma_at(x + 1, y) - luma_at(x - 1, y);
            let gy = luma_at(x, y + 1) - luma_at(x, y - 1);
            edge_sum += (gx * gx + gy * gy).sqrt() * 0.5;
            count += 1;
        }
    }

    if count == 0 {
        return (0.0, 0.0);
    }
    let mean_luma = (luma_sum / count as f64).max(1e-6);
    let chroma_rms = (chroma_sq_sum / count as f64).sqrt() / mean_luma;
    let edge_energy = edge_sum / count as f64;
    (chroma_rms, edge_energy)
}

/// Measure highlight recovery statistics on a scene-linear working-space image.
pub fn measure_highlight_metrics(image: &ImageRgbF32) -> (f64, f64, f64) {
    let data = image.data();
    let n = image.pixel_count();
    if n == 0 {
        return (0.0, 0.0, 0.0);
    }

    let mut luma_sum = 0.0f64;
    let mut above_one = 0u64;
    let mut samples: Vec<(f64, f64)> = Vec::with_capacity(n);

    for px in data.chunks_exact(3) {
        let r = px[0] as f64;
        let g = px[1] as f64;
        let b = px[2] as f64;
        let y = luma_rgb(r, g, b);
        luma_sum += y;
        if r > 1.0 || g > 1.0 || b > 1.0 {
            above_one += 1;
        }
        let c_sq = ((r - y).powi(2) + (g - y).powi(2) + (b - y).powi(2)) / 3.0;
        samples.push((y, c_sq));
    }

    // Sort by luminance descending and take top 5% brightest pixels (at least 1).
    samples.sort_by(|a, b| b.0.total_cmp(&a.0));
    let top_k = (n / 20).max(1);
    let hi_chroma_rms = (samples[..top_k].iter().map(|&(_, c)| c).sum::<f64>() / top_k as f64)
        .sqrt();

    let mean_luma = luma_sum / n as f64;
    let above_one_pct = (above_one as f64 / n as f64) * 100.0;
    (mean_luma, above_one_pct, hi_chroma_rms)
}

/// Run the full P4-1 demosaic and highlight-recovery benchmark on a single RAW file.
pub fn benchmark_demosaic_and_highlights(
    path: &Path,
    base_options: &DecodeOptions,
) -> Result<DemosaicBenchmarkReport> {
    let mut demosaic_rows = Vec::with_capacity(Demosaic::ALL_ALGORITHMS.len());
    let mut camera = String::new();
    let mut width = 0u32;
    let mut height = 0u32;

    for &algo in &Demosaic::ALL_ALGORITHMS {
        let mut opts = *base_options;
        opts.demosaic = algo;
        opts.half_size = false;
        let working = decode_to_working_space(path, &opts)?;
        if camera.is_empty() {
            camera = working.metadata.camera();
            width = working.image.width();
            height = working.image.height();
        }
        let (scene_min, scene_max) = working.image.sample_range();
        let (chroma_rms, edge_energy) = measure_demosaic_metrics(&working.image);
        demosaic_rows.push(DemosaicBenchRow {
            algorithm: algo,
            decode_ms: working.timings.decode.as_secs_f64() * 1000.0,
            to_working_space_ms: working.timings.to_working_space.as_secs_f64() * 1000.0,
            total_ms: working.timings.total.as_secs_f64() * 1000.0,
            width: working.image.width(),
            height: working.image.height(),
            chroma_rms,
            edge_energy,
            scene_min,
            scene_max,
        });
    }

    let highlight_modes = [
        HighlightMode::Clip,
        HighlightMode::Unclip,
        HighlightMode::Blend,
        HighlightMode::Reconstruct(3),
        HighlightMode::Reconstruct(5),
        HighlightMode::Reconstruct(9),
    ];
    let mut highlight_rows = Vec::with_capacity(highlight_modes.len());
    for mode in highlight_modes {
        let mut opts = *base_options;
        opts.highlight = mode;
        opts.half_size = false;
        let working = decode_to_working_space(path, &opts)?;
        let (scene_min, scene_max) = working.image.sample_range();
        let (mean_luma, above_one_pct, highlight_chroma_rms) =
            measure_highlight_metrics(&working.image);
        highlight_rows.push(HighlightBenchRow {
            mode,
            decode_ms: working.timings.decode.as_secs_f64() * 1000.0,
            scene_min,
            scene_max,
            mean_luma,
            above_one_pct,
            highlight_chroma_rms,
        });
    }

    Ok(DemosaicBenchmarkReport {
        path: path.to_path_buf(),
        camera,
        width,
        height,
        demosaic_rows,
        highlight_rows,
    })
}
