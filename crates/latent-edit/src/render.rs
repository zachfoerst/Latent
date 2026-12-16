//! The pure-Rust reference renderer for `latent-edit/v1`.
//!
//! ```text
//! scene-linear ACEScg (smart preview or full decode)
//!   │ crop (normalised rect in the oriented frame) + box-filter resample to the output size
//!   │ white balance       3x3 Bradford adaptation in AP1           (wb.rs)
//!   │ exposure            gain = 2^ev / reference_white            (same gain as desktop)
//!   │ contrast            luminance power curve, pivot 0.18, ratio-preserving
//!   │ saturation          lerp from AP1 luminance, factor 1 + s/100
//!   │ tone                latent_color ACES RRT/ODT front end (shared code, not a copy)
//!   │ output              AP1(D60) → sRGB / Display P3 (D65) via Bradford, clip, OETF
//!   ▼
//! 8-bit RGBA, tagged by the caller with the matching colour space
//! ```
//!
//! The order is fixed and independent of the order in which the user moved sliders.
//! Every stage except the output encoding is defined on scene- or display-linear light, so
//! a ±stop exposure change on a smart preview behaves like it does on the full RAW, within
//! the smart preview's precision (see docs/decisions/0003-smart-preview-format.md).
//!
//! The output stage is a matrix + transfer function rather than Little CMS. For the
//! matrix/TRC profiles in question the two are mathematically the same transform (Bradford
//! adaptations compose exactly), and `latent-syncd`'s tests assert the two agree within one
//! 8-bit level against the real Little CMS on the Mac.

use crate::params::EditParams;
use crate::wb::wb_matrix_f32;
use latent_color::{
    acescg_luma, acescg_to_xyz, bradford_cat, rgb_to_xyz_from_primaries, srgb_to_xyz, DisplayTransform,
    Mat3f, ToneStats, ACES_D60_XYZ, D65_XYZ,
};

/// Identity of this renderer, recorded with exports and in render reports.
pub const RENDERER_VERSION: &str = "latent-edit-render/v1 (CPU reference)";

/// Display P3 primaries (D65 white).
const P3_PRIMARIES: [(f64, f64); 3] = [(0.680, 0.320), (0.265, 0.690), (0.150, 0.060)];

/// Output encoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputSpace {
    /// IEC 61966-2-1 sRGB.
    Srgb,
    /// Display P3 (P3 primaries, D65, sRGB transfer curve).
    DisplayP3,
}

impl OutputSpace {
    /// Human-readable name.
    pub fn label(self) -> &'static str {
        match self {
            OutputSpace::Srgb => "sRGB IEC61966-2.1",
            OutputSpace::DisplayP3 => "Display P3",
        }
    }

    /// Linear AP1 (D60) → linear output RGB (D65).
    pub fn from_ap1(self) -> Mat3f {
        let to_xyz_out = match self {
            OutputSpace::Srgb => srgb_to_xyz(),
            OutputSpace::DisplayP3 => rgb_to_xyz_from_primaries(P3_PRIMARIES, D65_XYZ).expect("P3"),
        };
        let cat = bradford_cat(ACES_D60_XYZ, D65_XYZ).expect("whites");
        to_xyz_out.inverse().expect("invertible").mul(&cat).mul(&acescg_to_xyz()).to_f32()
    }

    /// Linear output RGB (D65) → linear AP1 (D60), exact inverse of [`Self::from_ap1`].
    pub fn to_ap1(self) -> Mat3f {
        let to_xyz_out = match self {
            OutputSpace::Srgb => srgb_to_xyz(),
            OutputSpace::DisplayP3 => rgb_to_xyz_from_primaries(P3_PRIMARIES, D65_XYZ).expect("P3"),
        };
        let cat = bradford_cat(D65_XYZ, ACES_D60_XYZ).expect("whites");
        acescg_to_xyz().inverse().expect("invertible").mul(&cat).mul(&to_xyz_out).to_f32()
    }
}

/// A borrowed scene-linear ACEScg image.
#[derive(Clone, Copy, Debug)]
pub struct SceneImage<'a> {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Interleaved RGB, `width * height * 3` samples.
    pub data: &'a [f32],
    /// Working-space luminance that maps to display white at exposure 0, computed on the
    /// full-resolution original so preview and full renders share a baseline.
    pub reference_white: f32,
}

/// An 8-bit RGBA render.
#[derive(Clone, Debug)]
pub struct Rendered {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Interleaved RGBA, alpha always 255.
    pub rgba: Vec<u8>,
    /// Output encoding.
    pub space: OutputSpace,
}

/// The per-pixel edit kernel (everything after resampling, before output encoding).
/// Exposed so a full-resolution desktop path can run exactly the same maths.
#[derive(Clone, Copy, Debug)]
pub struct EditKernel {
    wb: Mat3f,
    gain: f32,
    contrast_power: f32,
    saturation: f32,
    luma: [f32; 3],
    tone: DisplayTransform,
}

/// Contrast pivot in display-normalised luminance (18% grey).
pub const CONTRAST_PIVOT: f32 = 0.18;

/// Uniform pack for the wgpu EditKernel compute shader (`latent-gpu`).
///
/// `wb_rows` are the three CPU matrix rows as `vec4` (xyz + pad). The WGSL side stores
/// those rows as `mat3x3` columns and multiplies on the left by RGB, matching
/// [`latent_color::Mat3f::transform`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EditKernelGpuUniforms {
    /// White-balance matrix rows as three padded `vec4`s.
    pub wb_rows: [[f32; 4]; 3],
    /// Exposure gain (`2^ev / reference_white`).
    pub gain: f32,
    /// Contrast power curve exponent (1.0 = identity).
    pub contrast_power: f32,
    /// Saturation factor (`1 + s/100`).
    pub saturation: f32,
    /// ACEScg luminance coefficients.
    pub luma: [f32; 3],
}

impl EditKernelGpuUniforms {
    /// Pack into a tightly laid-out uniform buffer (3×vec4 + scalars + luma vec4).
    pub fn as_bytes(self) -> [u8; 80] {
        let mut out = [0u8; 80];
        let mut write = |offset: usize, value: f32| {
            out[offset..offset + 4].copy_from_slice(&value.to_ne_bytes());
        };
        for (i, row) in self.wb_rows.iter().enumerate() {
            for (j, &v) in row.iter().enumerate() {
                write(i * 16 + j * 4, v);
            }
        }
        write(48, self.gain);
        write(52, self.contrast_power);
        write(56, self.saturation);
        write(60, 0.0);
        write(64, self.luma[0]);
        write(68, self.luma[1]);
        write(72, self.luma[2]);
        write(76, 0.0);
        out
    }
}

impl EditKernel {
    /// Build the kernel for one parameter set.
    pub fn new(params: &EditParams, reference_white: f32) -> Self {
        let p = params.sanitised();
        let c = p.contrast / 100.0;
        let contrast_power = if c >= 0.0 { 1.0 + 0.6 * c } else { 1.0 / (1.0 - 0.6 * c) };
        EditKernel {
            wb: wb_matrix_f32(p.temperature, p.tint),
            gain: DisplayTransform { exposure_stops: p.exposure, reference_white, ..Default::default() }.gain(),
            contrast_power,
            saturation: 1.0 + p.saturation / 100.0,
            luma: acescg_luma(),
            // exposure/reference white are folded into `gain` above, so the shared tone
            // curve runs with unit gain and only contributes the ACES transform and clamp.
            tone: DisplayTransform::default(),
        }
    }

    /// GPU uniform pack mirroring the fields used by [`Self::process_scene_row`].
    pub fn gpu_uniforms(&self) -> EditKernelGpuUniforms {
        // Reconstruct rows from columns (Mat3f storage is private).
        let c0 = self.wb.transform([1.0, 0.0, 0.0]);
        let c1 = self.wb.transform([0.0, 1.0, 0.0]);
        let c2 = self.wb.transform([0.0, 0.0, 1.0]);
        EditKernelGpuUniforms {
            wb_rows: [
                [c0[0], c1[0], c2[0], 0.0],
                [c0[1], c1[1], c2[1], 0.0],
                [c0[2], c1[2], c2[2], 0.0],
            ],
            gain: self.gain,
            contrast_power: self.contrast_power,
            saturation: self.saturation,
            luma: self.luma,
        }
    }

    /// Scene-linear AP1 in → display-linear AP1 (0..1) out, in place on a row of RGB.
    /// Returns the tone/clamp statistics for the row, so a caller that bands its
    /// Little CMS transform can still report what clipped.
    pub fn process_row(&self, row: &mut [f32], scratch: &mut Vec<f32>) -> ToneStats {
        self.process_scene_row(row);
        scratch.clear();
        scratch.extend_from_slice(row);
        self.tone.apply_slice(scratch, row)
    }

    /// Apply edits including exposure and reference white, leaving scene-linear AP1.
    pub fn process_scene_row(&self, row: &mut [f32]) {
        let l = self.luma;
        for px in row.chunks_exact_mut(3) {
            let mut p = self.wb.transform([px[0], px[1], px[2]]);
            for c in p.iter_mut() {
                *c *= self.gain;
            }
            if self.contrast_power != 1.0 {
                let y = l[0] * p[0] + l[1] * p[1] + l[2] * p[2];
                if y > 1e-6 {
                    let y2 = CONTRAST_PIVOT * (y / CONTRAST_PIVOT).powf(self.contrast_power);
                    let k = y2 / y;
                    for c in p.iter_mut() {
                        *c *= k;
                    }
                }
            }
            if self.saturation != 1.0 {
                let y = l[0] * p[0] + l[1] * p[1] + l[2] * p[2];
                for c in p.iter_mut() {
                    *c = y + (*c - y) * self.saturation;
                }
            }
            px.copy_from_slice(&p);
        }
    }
}

/// Size of the output for a given crop and bounding box (never upscales).
pub fn output_size(src_w: u32, src_h: u32, params: &EditParams, max_w: u32, max_h: u32) -> (u32, u32) {
    let c = params.crop.sanitised();
    let cw = (c.w * src_w as f32).round().max(1.0);
    let ch = (c.h * src_h as f32).round().max(1.0);
    let s = (max_w.max(1) as f32 / cw).min(max_h.max(1) as f32 / ch).min(1.0);
    (((cw * s).round() as u32).max(1), ((ch * s).round() as u32).max(1))
}

/// Box-filter resample of the crop region of `src` into a `out_w x out_h` scene-linear
/// buffer. Shared by the renderer and the smart-preview encoder.
pub fn resample_region(
    src: &[f32],
    src_w: u32,
    src_h: u32,
    region: (f32, f32, f32, f32),
    out_w: u32,
    out_h: u32,
) -> Vec<f32> {
    let mut out = vec![0f32; out_w as usize * out_h as usize * 3];
    let rows: Vec<&mut [f32]> = out.chunks_mut(out_w as usize * 3).collect();
    let (rx, ry, rw, rh) = region;
    let col_spans: Vec<(usize, usize)> = (0..out_w)
        .map(|ox| span(rx, rw / out_w as f32, ox, src_w))
        .collect();
    parallel_rows(rows, |oy, row| {
        let (y0, y1) = span(ry, rh / out_h as f32, oy as u32, src_h);
        for (ox, &(x0, x1)) in col_spans.iter().enumerate() {
            let mut acc = [0f64; 3];
            for y in y0..y1 {
                let base = (y * src_w as usize) * 3;
                for x in x0..x1 {
                    let i = base + x * 3;
                    acc[0] += src[i] as f64;
                    acc[1] += src[i + 1] as f64;
                    acc[2] += src[i + 2] as f64;
                }
            }
            let n = ((y1 - y0) * (x1 - x0)).max(1) as f64;
            row[ox * 3] = (acc[0] / n) as f32;
            row[ox * 3 + 1] = (acc[1] / n) as f32;
            row[ox * 3 + 2] = (acc[2] / n) as f32;
        }
    });
    out
}

/// Source pixel span [a, b) covered by output index `i`, at least one pixel wide.
fn span(origin_px: f32, step: f32, i: u32, limit: u32) -> (usize, usize) {
    let a = origin_px + step * i as f32;
    let b = a + step;
    let a_i = (a.floor().max(0.0) as usize).min(limit as usize - 1);
    let b_i = (b.ceil() as usize).clamp(a_i + 1, limit as usize);
    (a_i, b_i)
}

fn parallel_rows<'a, F>(rows: Vec<&'a mut [f32]>, f: F)
where
    F: Fn(usize, &mut [f32]) + Sync,
{
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1).min(8);
    let n = rows.len();
    if threads <= 1 || n < 64 {
        for (i, r) in rows.into_iter().enumerate() {
            f(i, r);
        }
        return;
    }
    let chunk = n.div_ceil(threads);
    let mut it = rows.into_iter().enumerate().peekable();
    std::thread::scope(|s| {
        while it.peek().is_some() {
            let batch: Vec<(usize, &mut [f32])> = it.by_ref().take(chunk).collect();
            let f = &f;
            s.spawn(move || {
                for (i, r) in batch {
                    f(i, r);
                }
            });
        }
    });
}

/// Render `params` applied to `src`, fitted inside `max_w x max_h`.
pub fn render(src: &SceneImage<'_>, params: &EditParams, max_w: u32, max_h: u32, space: OutputSpace) -> Rendered {
    let p = params.sanitised();
    let (out_w, out_h) = output_size(src.width, src.height, &p, max_w, max_h);
    let region = (
        p.crop.x * src.width as f32,
        p.crop.y * src.height as f32,
        p.crop.w * src.width as f32,
        p.crop.h * src.height as f32,
    );
    let mut scene = resample_region(src.data, src.width, src.height, region, out_w, out_h);
    let kernel = EditKernel::new(&p, src.reference_white);
    let out_m = space.from_ap1();
    let lut = oetf_lut();
    let mut rgba = vec![255u8; out_w as usize * out_h as usize * 4];
    {
        let rows: Vec<&mut [f32]> = scene.chunks_mut(out_w as usize * 3).collect();
        let rgba_ptr = SendPtr(rgba.as_mut_ptr());
        let w = out_w as usize;
        parallel_rows(rows, |y, row| {
            let mut scratch = Vec::with_capacity(row.len());
            kernel.process_row(row, &mut scratch);
            // SAFETY: each row index is visited exactly once, and row `y` writes only to
            // bytes [y*w*4, (y+1)*w*4) of a buffer that outlives the scope.
            let out = unsafe { std::slice::from_raw_parts_mut(rgba_ptr.get().add(y * w * 4), w * 4) };
            for (px, o) in row.chunks_exact(3).zip(out.chunks_exact_mut(4)) {
                let lin = out_m.transform([px[0], px[1], px[2]]);
                for c in 0..3 {
                    o[c] = encode(&lut, lin[c]);
                }
            }
        });
    }
    Rendered { width: out_w, height: out_h, rgba, space }
}

#[derive(Clone, Copy)]
struct SendPtr(*mut u8);
// SAFETY: used only to hand disjoint row ranges to scoped worker threads.
unsafe impl Send for SendPtr {}
unsafe impl Sync for SendPtr {}
impl SendPtr {
    fn get(self) -> *mut u8 {
        self.0
    }
}

const LUT_SIZE: usize = 4096;

/// sRGB OETF sampled finely enough (4096 steps of linear light, interpolated) that the
/// 8-bit result equals the exact formula; `oetf_lut_matches_formula` pins that.
fn oetf_lut() -> Vec<f32> {
    (0..=LUT_SIZE).map(|i| latent_color::spaces::srgb_oetf(i as f32 / LUT_SIZE as f32)).collect()
}

fn encode(lut: &[f32], v: f32) -> u8 {
    if !(v > 0.0) {
        return 0;
    }
    if v >= 1.0 {
        return 255;
    }
    // Near black the OETF is steep; use the formula exactly there.
    let e = if v < 0.01 {
        latent_color::spaces::srgb_oetf(v)
    } else {
        let f = v * LUT_SIZE as f32;
        let i = f as usize;
        let t = f - i as f32;
        lut[i] + (lut[(i + 1).min(LUT_SIZE)] - lut[i]) * t
    };
    (e * 255.0 + 0.5).clamp(0.0, 255.0) as u8
}

/// Inverse sRGB EOTF (display-encoded 0..1 → linear light 0..1).
fn srgb_eotf(v: f32) -> f32 {
    let v = v.clamp(0.0, 1.0);
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

/// Invert the achromatic ACES 1.3.1 RRT/ODT display transform (display-linear AP1 luminance
/// 0..1 → scene-linear AP1 luminance) into a fast 1024-entry LUT.
fn inverse_aces_lut() -> &'static Vec<f32> {
    static LUT: std::sync::OnceLock<Vec<f32>> = std::sync::OnceLock::new();
    LUT.get_or_init(|| {
        const N: usize = 1024;
        let tone = DisplayTransform::default();
        let mut table = Vec::with_capacity(N + 1);
        let mut scratch = Vec::with_capacity(3);
        for i in 0..=N {
            let target = (i as f32 / N as f32).min(0.9985);
            if target <= 0.0 {
                table.push(0.0);
                continue;
            }
            let (mut lo, mut hi) = (0.0f32, 20.0f32);
            for _ in 0..26 {
                let mid = 0.5 * (lo + hi);
                let mut px = [mid, mid, mid];
                scratch.clear();
                scratch.extend_from_slice(&px);
                tone.apply_slice(&scratch, &mut px);
                if px[1] < target {
                    lo = mid;
                } else {
                    hi = mid;
                }
            }
            table.push(0.5 * (lo + hi));
        }
        table
    })
}

fn inverse_aces_luma(y_disp: f32) -> f32 {
    if !(y_disp > 0.0) {
        return 0.0;
    }
    let lut = inverse_aces_lut();
    let n = lut.len() - 1;
    let t = y_disp.clamp(0.0, 1.0) * n as f32;
    let i = (t as usize).min(n - 1);
    let f = t - i as f32;
    lut[i] + (lut[i + 1] - lut[i]) * f
}

/// Convert a display-referred 8-bit RGBA image (sRGB or Display P3, e.g. from the phone's
/// photo library) into scene-linear ACEScg (`width * height * 3` f32) with `reference_white = 1.0`,
/// using the exact inverse output matrix and inverse ACES 1.3.1 luminance curve so neutral
/// edits reproduce the imported photo faithfully while supporting full non-destructive adjustments.
pub fn display_rgba_to_acescg(rgba: &[u8], width: u32, height: u32, space: OutputSpace) -> Vec<f32> {
    let n = width as usize * height as usize;
    assert_eq!(rgba.len(), n * 4, "rgba buffer size mismatch");
    let to_ap1 = space.to_ap1();
    let luma = acescg_luma();
    let _ = inverse_aces_lut(); // warm OnceLock before parallel work
    let mut out = vec![0f32; n * 3];
    let rows: Vec<&mut [f32]> = out.chunks_mut(width as usize * 3).collect();
    let w = width as usize;
    parallel_rows(rows, |y, row| {
        let src_row = &rgba[y * w * 4..(y + 1) * w * 4];
        for (px, o) in src_row.chunks_exact(4).zip(row.chunks_exact_mut(3)) {
            let lin = [
                srgb_eotf(px[0] as f32 / 255.0),
                srgb_eotf(px[1] as f32 / 255.0),
                srgb_eotf(px[2] as f32 / 255.0),
            ];
            let ap1 = to_ap1.transform(lin);
            let y_disp = luma[0] * ap1[0] + luma[1] * ap1[1] + luma[2] * ap1[2];
            if y_disp > 1e-6 {
                let y_scene = inverse_aces_luma(y_disp);
                let scale = y_scene / y_disp;
                o[0] = (ap1[0] * scale).max(0.0);
                o[1] = (ap1[1] * scale).max(0.0);
                o[2] = (ap1[2] * scale).max(0.0);
            } else {
                o[0] = 0.0;
                o[1] = 0.0;
                o[2] = 0.0;
            }
        }
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::params::{Crop, EditParams};

    fn flat(w: u32, h: u32, rgb: [f32; 3]) -> Vec<f32> {
        (0..w * h).flat_map(|_| rgb).collect()
    }

    #[test]
    fn eighteen_percent_grey_renders_to_the_aces_srgb_anchor() {
        // Same anchor as the desktop pipeline test: 0.18 scene grey at reference white
        // 1.0. The ACES RRT/ODT maps mid grey to ~10.4% display luminance (the
        // Academy's design point), which encodes to sRGB 91 — see decision 0007.
        let data = flat(8, 8, [0.18, 0.18, 0.18]);
        let img = SceneImage { width: 8, height: 8, data: &data, reference_white: 1.0 };
        let r = render(&img, &EditParams::default(), 8, 8, OutputSpace::Srgb);
        assert_eq!(&r.rgba[..4], &[91, 91, 91, 255]);
    }

    #[test]
    fn exposure_plus_one_doubles_linear_light() {
        let data = flat(4, 4, [0.09, 0.09, 0.09]);
        let img = SceneImage { width: 4, height: 4, data: &data, reference_white: 1.0 };
        let p = EditParams { exposure: 1.0, ..Default::default() };
        let r = render(&img, &p, 4, 4, OutputSpace::Srgb);
        assert_eq!(&r.rgba[..3], &[91, 91, 91]);
    }

    #[test]
    fn crop_selects_the_right_region_and_size() {
        // Left half red, right half blue.
        let (w, h) = (100u32, 50u32);
        let mut data = vec![0f32; (w * h * 3) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 3) as usize;
                if x < 50 { data[i] = 0.5 } else { data[i + 2] = 0.5 }
            }
        }
        let img = SceneImage { width: w, height: h, data: &data, reference_white: 1.0 };
        let p = EditParams { crop: Crop { x: 0.5, y: 0.0, w: 0.5, h: 1.0 }, ..Default::default() };
        let r = render(&img, &p, 1000, 1000, OutputSpace::Srgb);
        assert_eq!((r.width, r.height), (50, 50));
        assert!(r.rgba.chunks(4).all(|px| px[2] > px[0]), "only the blue half remains");
        let small = render(&img, &p, 10, 10, OutputSpace::Srgb);
        assert_eq!((small.width, small.height), (10, 10));
    }

    #[test]
    fn saturation_minus_100_is_neutral_and_contrast_pivots_at_grey() {
        let data = flat(2, 2, [0.3, 0.1, 0.05]);
        let img = SceneImage { width: 2, height: 2, data: &data, reference_white: 1.0 };
        let r = render(&img, &EditParams { saturation: -100.0, ..Default::default() }, 2, 2, OutputSpace::Srgb);
        let px = &r.rgba[..3];
        assert!(px[0].abs_diff(px[1]) <= 1 && px[1].abs_diff(px[2]) <= 1, "{px:?}");

        let g = flat(2, 2, [0.18, 0.18, 0.18]);
        let img = SceneImage { width: 2, height: 2, data: &g, reference_white: 1.0 };
        let r = render(&img, &EditParams { contrast: 80.0, ..Default::default() }, 2, 2, OutputSpace::Srgb);
        assert_eq!(&r.rgba[..3], &[91, 91, 91], "pivot grey does not move");
    }

    #[test]
    fn oetf_lut_matches_formula() {
        let lut = oetf_lut();
        for i in 0..=10_000 {
            let v = i as f32 / 10_000.0;
            let exact = (latent_color::spaces::srgb_oetf(v) * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
            assert!(encode(&lut, v).abs_diff(exact) <= 1, "{v}");
        }
    }

    #[test]
    fn p3_output_keeps_neutrals_neutral() {
        let data = flat(2, 2, [0.18, 0.18, 0.18]);
        let img = SceneImage { width: 2, height: 2, data: &data, reference_white: 1.0 };
        let r = render(&img, &EditParams::default(), 2, 2, OutputSpace::DisplayP3);
        assert_eq!(&r.rgba[..3], &[91, 91, 91]);
    }

    #[test]
    fn display_import_round_trips_neutrals_faithfully() {
        let rgba: Vec<u8> = [0u8, 64, 128, 192, 255]
            .into_iter()
            .flat_map(|v| [v, v, v, 255])
            .collect();
        let scene = display_rgba_to_acescg(&rgba, 5, 1, OutputSpace::Srgb);
        let img = SceneImage { width: 5, height: 1, data: &scene, reference_white: 1.0 };
        let rendered = render(&img, &EditParams::default(), 5, 1, OutputSpace::Srgb);
        for (i, expected) in [0u8, 64, 128, 192, 255].into_iter().enumerate() {
            let got = rendered.rgba[i * 4];
            assert!(
                got.abs_diff(expected) <= 3,
                "patch {i}: expected ~{expected}, got {got}"
            );
        }
    }
}
