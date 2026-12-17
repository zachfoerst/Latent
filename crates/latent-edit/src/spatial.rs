//! Spatial (2D neighbourhood) filters for `latent-edit/v2`:
//!
//! * **Noise reduction** (`luma_nr`, `chroma_nr`) — runs in scene-linear AP1 before tone/ACES:
//!   chroma NR smooths opponent chromaticity `(p - y)` while preserving luminance sharpness;
//!   luma NR applies an edge-preserving bilateral filter on log-luminance.
//! * **Clarity** (`clarity`) — midtone local contrast in log-luminance (wide separable Gaussian
//!   detail boost gated smoothly to midtones to prevent shadow crush and highlight halos).
//! * **Sharpening** (`sharpen_amount`, `sharpen_radius`, `sharpen_threshold`) — luminance-only
//!   thresholded unsharp mask applied on display-linear AP1 after ACES RRT/ODT to avoid HDR
//!   ringing halos around specular highlights.

use crate::params::EditParams;
use crate::render::CONTRAST_PIVOT;
use latent_color::acescg_luma;

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Build a normalised 1D Gaussian kernel (`2 * radius + 1` taps).
fn gaussian_kernel(sigma: f32, max_radius: usize) -> (Vec<f32>, usize) {
    let sigma = sigma.max(0.25);
    let radius = ((sigma * 2.5).ceil() as usize).clamp(1, max_radius);
    let mut k = vec![0.0f32; 2 * radius + 1];
    let inv2s2 = 0.5 / (sigma * sigma);
    let mut sum = 0.0f32;
    for (idx, v) in k.iter_mut().enumerate() {
        let d = idx as f32 - radius as f32;
        let w = (-d * d * inv2s2).exp();
        *v = w;
        sum += w;
    }
    for v in &mut k {
        *v /= sum;
    }
    (k, radius)
}

/// Separable Gaussian blur of a single-channel `w × h` image with edge clamping.
fn blur_plane(src: &[f32], w: usize, h: usize, sigma: f32, max_radius: usize) -> Vec<f32> {
    if w == 0 || h == 0 {
        return Vec::new();
    }
    let (kernel, radius) = gaussian_kernel(sigma, max_radius);
    let mut tmp = vec![0.0f32; w * h];
    let mut out = vec![0.0f32; w * h];
    let r = radius as isize;

    // Horizontal pass.
    for y in 0..h {
        let row = &src[y * w..(y + 1) * w];
        let dst = &mut tmp[y * w..(y + 1) * w];
        for x in 0..w {
            let mut acc = 0.0f32;
            for k in -r..=r {
                let sx = (x as isize + k).clamp(0, (w - 1) as isize) as usize;
                acc += row[sx] * kernel[(k + r) as usize];
            }
            dst[x] = acc;
        }
    }

    // Vertical pass.
    for y in 0..h {
        let dst = &mut out[y * w..(y + 1) * w];
        for x in 0..w {
            let mut acc = 0.0f32;
            for k in -r..=r {
                let sy = (y as isize + k).clamp(0, (h - 1) as isize) as usize;
                acc += tmp[sy * w + x] * kernel[(k + r) as usize];
            }
            dst[x] = acc;
        }
    }
    out
}

/// True when any scene-space spatial filter (NR or Clarity) is active.
pub fn has_scene_spatial(params: &EditParams) -> bool {
    params.luma_nr > 0.0 || params.chroma_nr > 0.0 || params.clarity != 0.0
}

/// True when display-space sharpening is active.
pub fn has_display_sharpening(params: &EditParams) -> bool {
    params.sharpen_amount > 0.0
}

/// Apply scene-linear spatial stages (Chroma NR, edge-preserving Luma NR, midtone Clarity)
/// in place on an interleaved RGB AP1 buffer (`w * h * 3` floats).
pub fn apply_scene_spatial(
    rgb: &mut [f32],
    width: u32,
    height: u32,
    reference_white: f32,
    params: &EditParams,
) {
    let w = width as usize;
    let h = height as usize;
    let n = w * h;
    if n == 0 || !has_scene_spatial(params) {
        return;
    }
    assert_eq!(rgb.len(), n * 3);
    let luma = acescg_luma();
    let gain = latent_color::DisplayTransform {
        exposure_stops: params.exposure,
        reference_white,
        ..Default::default()
    }
    .gain()
    .max(1e-6);

    // 1. Chroma noise reduction: smooth chromaticity `(p - y)` while keeping `y` exact.
    if params.chroma_nr > 0.0 {
        let strength = (params.chroma_nr / 100.0).clamp(0.0, 1.0);
        let sigma = 0.8 + strength * 2.4;
        let mut cr = vec![0.0f32; n];
        let mut cg = vec![0.0f32; n];
        let mut cb = vec![0.0f32; n];
        let mut ys = vec![0.0f32; n];
        for i in 0..n {
            let r = rgb[i * 3];
            let g = rgb[i * 3 + 1];
            let b = rgb[i * 3 + 2];
            let y = luma[0] * r + luma[1] * g + luma[2] * b;
            ys[i] = y;
            cr[i] = r - y;
            cg[i] = g - y;
            cb[i] = b - y;
        }
        let sr = blur_plane(&cr, w, h, sigma, 10);
        let sg = blur_plane(&cg, w, h, sigma, 10);
        let sb = blur_plane(&cb, w, h, sigma, 10);
        for i in 0..n {
            let y = ys[i];
            let nr = cr[i] + (sr[i] - cr[i]) * strength;
            let ng = cg[i] + (sg[i] - cg[i]) * strength;
            let nb = cb[i] + (sb[i] - cb[i]) * strength;
            rgb[i * 3] = (y + nr).max(0.0);
            rgb[i * 3 + 1] = (y + ng).max(0.0);
            rgb[i * 3 + 2] = (y + nb).max(0.0);
        }
    }

    // 2. Edge-preserving luminance noise reduction (bilateral filter in log-luminance).
    if params.luma_nr > 0.0 {
        let strength = (params.luma_nr / 100.0).clamp(0.0, 1.0);
        let radius: isize = if strength > 0.5 { 2 } else { 1 };
        let sigma_s = 0.9 + strength * 1.1;
        let sigma_r = 0.12 + strength * 0.45; // in EV stops
        let inv2s2 = 0.5 / (sigma_s * sigma_s);
        let inv2r2 = 0.5 / (sigma_r * sigma_r);

        let mut log_y = vec![0.0f32; n];
        for i in 0..n {
            let y = luma[0] * rgb[i * 3] + luma[1] * rgb[i * 3 + 1] + luma[2] * rgb[i * 3 + 2];
            log_y[i] = y.max(1e-6).log2();
        }

        let mut filt = vec![0.0f32; n];
        for y in 0..h {
            for x in 0..w {
                let c_val = log_y[y * w + x];
                let mut w_sum = 0.0f32;
                let mut v_sum = 0.0f32;
                for dy in -radius..=radius {
                    let sy = (y as isize + dy).clamp(0, (h - 1) as isize) as usize;
                    for dx in -radius..=radius {
                        let sx = (x as isize + dx).clamp(0, (w - 1) as isize) as usize;
                        let n_val = log_y[sy * w + sx];
                        let ds2 = (dx * dx + dy * dy) as f32;
                        let dr = n_val - c_val;
                        let weight = (-ds2 * inv2s2 - dr * dr * inv2r2).exp();
                        w_sum += weight;
                        v_sum += weight * n_val;
                    }
                }
                filt[y * w + x] = if w_sum > 0.0 { v_sum / w_sum } else { c_val };
            }
        }

        for i in 0..n {
            let delta = (filt[i] - log_y[i]) * strength;
            let scale = delta.exp2();
            rgb[i * 3] *= scale;
            rgb[i * 3 + 1] *= scale;
            rgb[i * 3 + 2] *= scale;
        }
    }

    // 3. Clarity: midtone local contrast in log-luminance.
    if params.clarity != 0.0 {
        let amt = (params.clarity / 100.0).clamp(-1.0, 1.0);
        let short_edge = w.min(h) as f32;
        let sigma = (short_edge * 0.012).clamp(2.0, 12.0);
        let mut log_y = vec![0.0f32; n];
        let mut ev_mid = vec![0.0f32; n];
        for i in 0..n {
            let y = luma[0] * rgb[i * 3] + luma[1] * rgb[i * 3 + 1] + luma[2] * rgb[i * 3 + 2];
            let y_norm = (y * gain).max(1e-6);
            log_y[i] = y_norm.log2();
            ev_mid[i] = (y_norm / CONTRAST_PIVOT).log2();
        }
        let blurred = blur_plane(&log_y, w, h, sigma, 28);
        for i in 0..n {
            let ev = ev_mid[i];
            let w_mid = smoothstep(-4.5, -1.0, ev) * (1.0 - smoothstep(1.0, 4.5, ev));
            let detail = (log_y[i] - blurred[i]).clamp(-2.0, 2.0);
            let delta = (amt * 0.65 * w_mid * detail).clamp(-1.25, 1.25);
            let scale = delta.exp2();
            rgb[i * 3] *= scale;
            rgb[i * 3 + 1] *= scale;
            rgb[i * 3 + 2] *= scale;
        }
    }
}

/// Apply luminance-only thresholded unsharp mask on display-linear AP1 (`0..1`) after ACES RRT/ODT.
pub fn apply_display_sharpening(
    display_ap1: &mut [f32],
    width: u32,
    height: u32,
    params: &EditParams,
) {
    let w = width as usize;
    let h = height as usize;
    let n = w * h;
    if n == 0 || !has_display_sharpening(params) {
        return;
    }
    assert_eq!(display_ap1.len(), n * 3);
    let luma = acescg_luma();
    let amount = (params.sharpen_amount / 100.0).clamp(0.0, 1.5);
    let sigma = params.sharpen_radius.clamp(0.5, 3.0);
    let thresh = (params.sharpen_threshold / 1000.0).clamp(0.0, 0.05);

    let mut ys = vec![0.0f32; n];
    for i in 0..n {
        ys[i] = (luma[0] * display_ap1[i * 3]
            + luma[1] * display_ap1[i * 3 + 1]
            + luma[2] * display_ap1[i * 3 + 2])
            .clamp(0.0, 1.0);
    }
    let blurred = blur_plane(&ys, w, h, sigma, 10);
    for i in 0..n {
        let y = ys[i];
        if y <= 1e-6 {
            continue;
        }
        let hp = y - blurred[i];
        let mag = hp.abs();
        let soft = if thresh > 0.0 {
            if mag <= thresh {
                0.0
            } else {
                hp.signum() * (mag - thresh)
            }
        } else {
            hp
        };
        if soft == 0.0 {
            continue;
        }
        let y2 = (y + amount * soft).clamp(0.0, 1.0);
        let scale = y2 / y;
        display_ap1[i * 3] = (display_ap1[i * 3] * scale).clamp(0.0, 1.0);
        display_ap1[i * 3 + 1] = (display_ap1[i * 3 + 1] * scale).clamp(0.0, 1.0);
        display_ap1[i * 3 + 2] = (display_ap1[i * 3 + 2] * scale).clamp(0.0, 1.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clarity_increases_local_step_contrast_on_midtones() {
        let (w, h) = (32u32, 32u32);
        let mut buf = vec![0.0f32; (w * h * 3) as usize];
        for y in 0..h {
            for x in 0..w {
                let v = if x < 16 { 0.14 } else { 0.24 };
                let i = ((y * w + x) * 3) as usize;
                buf[i] = v;
                buf[i + 1] = v;
                buf[i + 2] = v;
            }
        }
        let before_diff = buf[((16 * w + 17) * 3) as usize] - buf[((16 * w + 14) * 3) as usize];
        let p = EditParams { clarity: 80.0, ..Default::default() };
        apply_scene_spatial(&mut buf, w, h, 1.0, &p);
        let after_diff = buf[((16 * w + 17) * 3) as usize] - buf[((16 * w + 14) * 3) as usize];
        assert!(after_diff > before_diff * 1.15, "clarity should boost edge contrast: {before_diff} -> {after_diff}");
    }

    #[test]
    fn chroma_nr_reduces_colour_speckle_without_altering_luminance() {
        let (w, h) = (16u32, 16u32);
        let luma = acescg_luma();
        let mut buf = vec![0.0f32; (w * h * 3) as usize];
        for y in 0..h {
            for x in 0..w {
                let sign = if (x + y) % 2 == 0 { 1.0f32 } else { -1.0f32 };
                // Constant luminance ~0.2 with alternating red/cyan chroma noise.
                let r = 0.2 + 0.06 * sign;
                let g = 0.2 - 0.02 * sign;
                let b = (0.2 - luma[0] * r - luma[1] * g) / luma[2];
                let i = ((y * w + x) * 3) as usize;
                buf[i] = r;
                buf[i + 1] = g;
                buf[i + 2] = b;
            }
        }
        let before_chroma = (buf[0] - buf[1]).abs();
        let p = EditParams { chroma_nr: 100.0, ..Default::default() };
        apply_scene_spatial(&mut buf, w, h, 1.0, &p);
        let after_chroma = (buf[0] - buf[1]).abs();
        assert!(after_chroma < before_chroma * 0.4, "chroma NR should damp speckle: {before_chroma} -> {after_chroma}");
    }

    #[test]
    fn sharpening_respects_threshold_on_flat_regions_and_enhances_edges() {
        let (w, h) = (16u32, 16u32);
        let mut buf = vec![0.0f32; (w * h * 3) as usize];
        for y in 0..h {
            for x in 0..w {
                let v = if x < 8 { 0.3 } else { 0.6 };
                let i = ((y * w + x) * 3) as usize;
                buf[i] = v;
                buf[i + 1] = v;
                buf[i + 2] = v;
            }
        }
        let p = EditParams { sharpen_amount: 100.0, sharpen_radius: 1.0, sharpen_threshold: 5.0, ..Default::default() };
        apply_display_sharpening(&mut buf, w, h, &p);
        let left_edge = buf[((8 * w + 7) * 3) as usize];
        let right_edge = buf[((8 * w + 8) * 3) as usize];
        assert!(left_edge < 0.29 && right_edge > 0.61, "edge should sharpen: {left_edge} | {right_edge}");
        // Far from edge stays flat.
        assert!((buf[0] - 0.3).abs() < 1e-5);
    }
}
