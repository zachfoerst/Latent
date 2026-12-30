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

use crate::curves::{
    log_decode_tone, log_encode_tone, sample_curve_lut, Levels, CURVE_LUT_SIZE,
};
use crate::hsl::{apply_hsl_pixel, HSL_BAND_COUNT};
use crate::params::EditParams;
use crate::spatial;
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

/// Uniform parts needed to mirror [`EditKernel`] identically on the GPU.
#[derive(Clone, Debug)]
pub struct GpuKernelParts {
    /// White-balance 3×3 matrix rows (AP1).
    pub wb: [[f32; 3]; 3],
    /// Look colour-grade 3×3 matrix rows (AP1, neutral-preserving).
    pub look_matrix: [[f32; 3]; 3],
    /// AP1 luminance weights.
    pub luma: [f32; 3],
    /// Linear exposure gain (`2^ev / reference_white`).
    pub gain: f32,
    /// Effective contrast power (slider combined with look).
    pub contrast_power: f32,
    /// Effective saturation factor (slider combined with look).
    pub saturation: f32,
    /// Effective highlights amount (`-1.05..1.05`, slider + look bias).
    pub highlights: f32,
    /// Effective shadows amount (`-1.05..1.05`, slider + look bias).
    pub shadows: f32,
    /// Effective whites amount (`-1.05..1.05`, slider + look bias).
    pub whites: f32,
    /// Effective blacks amount (`-1.05..1.05`, slider + look bias).
    pub blacks: f32,
    /// Levels `[black, gamma, white, active_flag (0 or 1)]`.
    pub levels: [f32; 4],
    /// Feature flags `[has_luma_curve, has_rgb_curves, has_hsl, 0.0]`.
    pub flags: [f32; 4],
    /// 8-band HSL rows `[hue_rad, sat_delta, lum_stops, 0.0]`.
    pub hsl: [[f32; 4]; HSL_BAND_COUNT],
    /// Baked 256-entry `[luma, r, g, b]` tone-curve lookup table.
    pub curve_lut: [[f32; 4]; CURVE_LUT_SIZE],
}

/// The per-pixel edit kernel (everything after resampling, before output encoding).
/// Exposed so a full-resolution desktop path can run exactly the same maths.
#[derive(Clone, Debug)]
pub struct EditKernel {
    wb: Mat3f,
    look_matrix: Mat3f,
    look_is_identity: bool,
    gain: f32,
    contrast_power: f32,
    saturation: f32,
    highlights: f32,
    shadows: f32,
    whites: f32,
    blacks: f32,
    has_tonal: bool,
    levels: Levels,
    has_levels: bool,
    has_luma_curve: bool,
    has_rgb_curves: bool,
    curve_lut: [[f32; 4]; CURVE_LUT_SIZE],
    hsl_rows: [[f32; 4]; HSL_BAND_COUNT],
    has_hsl: bool,
    luma: [f32; 3],
    tone: DisplayTransform,
}

/// Contrast pivot in display-normalised luminance (18% grey).
pub const CONTRAST_PIVOT: f32 = 0.18;

/// Smooth Hermite interpolation identical to WGSL `smoothstep(edge0, edge1, x)`.
#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Scene-linear tonal stop delta for luminance `y` (stops relative to 18% grey).
///
/// The zone widths and ±1.25-stop peak amplitudes guarantee `ev + tonal_delta_ev(ev)` is
/// strictly monotonic for every valid combination of sliders in `[-1.05, 1.05]`.
#[inline]
pub(crate) fn tonal_delta_ev(
    y: f32,
    highlights: f32,
    shadows: f32,
    whites: f32,
    blacks: f32,
) -> f32 {
    let ev = (y / CONTRAST_PIVOT).log2();
    let w_shadows = 1.0 - smoothstep(-3.5, 0.5, ev);
    let w_highlights = smoothstep(-0.5, 3.5, ev);
    let w_blacks = 1.0 - smoothstep(-5.5, -1.0, ev);
    let w_whites = smoothstep(1.0, 5.5, ev);
    (shadows * w_shadows + highlights * w_highlights + blacks * w_blacks + whites * w_whites)
        * 1.25
}

impl EditKernel {
    /// Build the kernel for one parameter set.
    pub fn new(params: &EditParams, reference_white: f32) -> Self {
        let p = params.sanitised();
        let lp = p.look.profile();
        let c = p.contrast / 100.0;
        let base_contrast = if c >= 0.0 { 1.0 + 0.6 * c } else { 1.0 / (1.0 - 0.6 * c) };
        let contrast_power = base_contrast * lp.contrast_scale;
        let saturation = ((1.0 + p.saturation / 100.0) * lp.saturation_scale).max(0.0);
        let highlights = (p.highlights / 100.0 + lp.highlights_bias).clamp(-1.05, 1.05);
        let shadows = (p.shadows / 100.0 + lp.shadows_bias).clamp(-1.05, 1.05);
        let whites = (p.whites / 100.0 + lp.whites_bias).clamp(-1.05, 1.05);
        let blacks = (p.blacks / 100.0 + lp.blacks_bias).clamp(-1.05, 1.05);
        let has_tonal = highlights != 0.0 || shadows != 0.0 || whites != 0.0 || blacks != 0.0;
        let look_is_identity = lp.matrix == [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        let has_levels = !p.levels.is_identity();
        let has_luma_curve = !p.curves.luma.is_identity();
        let has_rgb_curves = p.curves.has_rgb_curves();
        let curve_lut = p.curves.bake_packed_lut();
        let has_hsl = !p.hsl.is_neutral();
        let hsl_rows = p.hsl.to_uniform_rows();
        EditKernel {
            wb: wb_matrix_f32(p.temperature, p.tint),
            look_matrix: Mat3f::from_rows(lp.matrix),
            look_is_identity,
            gain: DisplayTransform { exposure_stops: p.exposure, reference_white, ..Default::default() }.gain(),
            contrast_power,
            saturation,
            highlights,
            shadows,
            whites,
            blacks,
            has_tonal,
            levels: p.levels,
            has_levels,
            has_luma_curve,
            has_rgb_curves,
            curve_lut,
            hsl_rows,
            has_hsl,
            luma: acescg_luma(),
            // exposure/reference white are folded into `gain` above, so the shared tone
            // curve runs with unit gain and only contributes the ACES transform and clamp.
            tone: DisplayTransform::default(),
        }
    }

    /// Drive recovery with the tone stage's soft roll-off instead of the fixed ±1.25-stop
    /// highlights zone. Only negative Highlights change; positive values and every other
    /// control behave as before. Experimental and CPU-only: the GPU shader has no
    /// equivalent, so [`Self::gpu_parts`] does not describe a kernel built this way.
    pub fn with_soft_highlights(mut self) -> Self {
        if self.highlights < 0.0 {
            self.tone.highlight_rolloff = (-self.highlights).min(1.0);
            self.highlights = 0.0;
            self.has_tonal = self.shadows != 0.0 || self.whites != 0.0 || self.blacks != 0.0;
        }
        self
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
            if self.has_tonal {
                let y = l[0] * p[0] + l[1] * p[1] + l[2] * p[2];
                if y > 1e-6 {
                    let delta = tonal_delta_ev(
                        y,
                        self.highlights,
                        self.shadows,
                        self.whites,
                        self.blacks,
                    );
                    let scale = delta.exp2();
                    for c in p.iter_mut() {
                        *c *= scale;
                    }
                }
            }
            if self.has_levels {
                let y = l[0] * p[0] + l[1] * p[1] + l[2] * p[2];
                if y > 1e-6 {
                    let t = log_encode_tone(y);
                    let t2 = self.levels.apply_tone(t);
                    let scale = log_decode_tone(t2) / y;
                    for c in p.iter_mut() {
                        *c *= scale;
                    }
                }
            }
            if self.has_luma_curve {
                let y = l[0] * p[0] + l[1] * p[1] + l[2] * p[2];
                if y > 1e-6 {
                    let t = log_encode_tone(y);
                    let t2 = sample_curve_lut(&self.curve_lut, 0, t);
                    let scale = log_decode_tone(t2) / y;
                    for c in p.iter_mut() {
                        *c *= scale;
                    }
                }
            }
            if self.has_rgb_curves {
                for ch in 0..3 {
                    if p[ch] > 1e-6 {
                        let t = log_encode_tone(p[ch]);
                        let t2 = sample_curve_lut(&self.curve_lut, ch + 1, t);
                        p[ch] = log_decode_tone(t2);
                    }
                }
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
            if self.has_hsl {
                p = apply_hsl_pixel(p, l, &self.hsl_rows);
            }
            if self.saturation != 1.0 {
                let y = l[0] * p[0] + l[1] * p[1] + l[2] * p[2];
                for c in p.iter_mut() {
                    *c = y + (*c - y) * self.saturation;
                }
            }
            if !self.look_is_identity {
                p = self.look_matrix.transform(p);
            }
            px.copy_from_slice(&p);
        }
    }

    /// Uniform values needed to run this kernel on the GPU.
    pub fn gpu_parts(&self) -> GpuKernelParts {
        GpuKernelParts {
            wb: self.wb.rows(),
            look_matrix: self.look_matrix.rows(),
            luma: self.luma,
            gain: self.gain,
            contrast_power: self.contrast_power,
            saturation: self.saturation,
            highlights: self.highlights,
            shadows: self.shadows,
            whites: self.whites,
            blacks: self.blacks,
            levels: [
                self.levels.black,
                self.levels.gamma,
                self.levels.white,
                if self.has_levels { 1.0 } else { 0.0 },
            ],
            flags: [
                if self.has_luma_curve { 1.0 } else { 0.0 },
                if self.has_rgb_curves { 1.0 } else { 0.0 },
                if self.has_hsl { 1.0 } else { 0.0 },
                0.0,
            ],
            hsl: self.hsl_rows,
            curve_lut: self.curve_lut,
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

/// Render `params` applied to `src`, fitted inside `max_w x max_h` (CPU reference).
pub fn render(src: &SceneImage<'_>, params: &EditParams, max_w: u32, max_h: u32, space: OutputSpace) -> Rendered {
    let p = params.sanitised();
    let (mut scene, out_w, out_h) = resample_for_edit(src, &p, max_w, max_h);
    if spatial::has_scene_spatial(&p) {
        spatial::apply_scene_spatial(&mut scene, out_w, out_h, src.reference_white, &p);
    }
    let kernel = EditKernel::new(&p, src.reference_white);
    {
        let rows: Vec<&mut [f32]> = scene.chunks_mut(out_w as usize * 3).collect();
        parallel_rows(rows, |_y, row| {
            let mut scratch = Vec::with_capacity(row.len());
            kernel.process_row(row, &mut scratch);
        });
    }
    if spatial::has_display_sharpening(&p) {
        spatial::apply_display_sharpening(&mut scene, out_w, out_h, &p);
    }
    encode_display_ap1(&scene, out_w, out_h, space)
}

/// Encode display-linear AP1 RGB (interleaved, typically clamped to 0..1) to 8-bit RGBA.
///
/// Used after the CPU EditKernel or the GPU fused EditKernel+ACES pass, so both paths share
/// the same output matrix and OETF.
pub fn encode_display_ap1(ap1_rgb: &[f32], width: u32, height: u32, space: OutputSpace) -> Rendered {
    let pixels = width as usize * height as usize;
    assert_eq!(ap1_rgb.len(), pixels * 3, "AP1 buffer size must match width*height*3");
    let out_m = space.from_ap1();
    let lut = oetf_lut();
    let mut rgba = vec![255u8; pixels * 4];
    for (px, o) in ap1_rgb.chunks_exact(3).zip(rgba.chunks_exact_mut(4)) {
        let lin = out_m.transform([px[0], px[1], px[2]]);
        for c in 0..3 {
            o[c] = encode(&lut, lin[c]);
        }
    }
    Rendered {
        width,
        height,
        rgba,
        space,
    }
}

/// Apply full-frame lens optical corrections (when non-neutral), then crop/resample `src`
/// for `params` into a scene-linear ACEScg buffer ready for EditKernel or the GPU fused
/// pass. Returns `(rgb, out_w, out_h)`.
pub fn resample_for_edit(
    src: &SceneImage<'_>,
    params: &EditParams,
    max_w: u32,
    max_h: u32,
) -> (Vec<f32>, u32, u32) {
    let p = params.sanitised();
    let (out_w, out_h) = output_size(src.width, src.height, &p, max_w, max_h);
    let region = (
        p.crop.x * src.width as f32,
        p.crop.y * src.height as f32,
        p.crop.w * src.width as f32,
        p.crop.h * src.height as f32,
    );
    let optics_buf: Option<Vec<f32>> = if !p.optics.is_identity() {
        Some(crate::optics::apply_optics_scene(
            src.data,
            src.width,
            src.height,
            &p.optics,
        ))
    } else {
        None
    };
    let source = optics_buf.as_deref().unwrap_or(src.data);
    let scene = resample_region(source, src.width, src.height, region, out_w, out_h);
    (scene, out_w, out_h)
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

    #[test]
    fn tonal_controls_are_strictly_monotonic_at_all_extremes() {
        use crate::params::Look;
        let extremes = [-100.0f32, 0.0, 100.0];
        for look in Look::ALL {
            for &h in &extremes {
                for &s in &extremes {
                    for &w in &extremes {
                        for &b in &extremes {
                            let p = EditParams {
                                look,
                                highlights: h,
                                shadows: s,
                                whites: w,
                                blacks: b,
                                ..Default::default()
                            };
                            let k = EditKernel::new(&p, 1.0);
                            let mut prev = -1.0f32;
                            for step in -80..=80 {
                                let ev = step as f32 * 0.1;
                                let y = CONTRAST_PIVOT * ev.exp2();
                                let mut px = [y, y, y];
                                k.process_scene_row(&mut px);
                                assert!(
                                    px[1].is_finite() && px[1] > prev,
                                    "non-monotonic at look={look:?} h={h} s={s} w={w} b={b} ev={ev}: {} <= {prev}",
                                    px[1]
                                );
                                prev = px[1];
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn highlights_and_shadows_target_their_zones_and_preserve_hue() {
        // Recovering highlights reduces bright pixels much more than dark pixels.
        let dark = flat(2, 2, [0.02, 0.02, 0.02]);
        let bright = flat(2, 2, [1.5, 1.5, 1.5]);
        let p_hi = EditParams { highlights: -80.0, ..Default::default() };
        let mut d = dark.clone();
        let mut b = bright.clone();
        EditKernel::new(&p_hi, 1.0).process_scene_row(&mut d);
        EditKernel::new(&p_hi, 1.0).process_scene_row(&mut b);
        assert!(b[0] / bright[0] < 0.65, "bright should drop substantially: {}", b[0] / bright[0]);
        assert!((d[0] / dark[0] - 1.0).abs() < 0.02, "dark should barely move: {}", d[0] / dark[0]);

        // Lifting shadows boosts dark pixels much more than bright pixels.
        let p_sh = EditParams { shadows: 80.0, ..Default::default() };
        let mut d = dark.clone();
        let mut b = bright.clone();
        EditKernel::new(&p_sh, 1.0).process_scene_row(&mut d);
        EditKernel::new(&p_sh, 1.0).process_scene_row(&mut b);
        assert!(d[0] / dark[0] > 1.5, "dark should lift substantially: {}", d[0] / dark[0]);
        assert!((b[0] / bright[0] - 1.0).abs() < 0.02, "bright should barely move: {}", b[0] / bright[0]);

        // Hue ratio R:G:B stays identical under tonal adjustments.
        let mut col = [0.6f32, 0.3, 0.15];
        let p_both = EditParams { highlights: -60.0, shadows: 40.0, whites: -30.0, blacks: 20.0, ..Default::default() };
        EditKernel::new(&p_both, 1.0).process_scene_row(&mut col);
        assert!((col[0] / col[1] - 2.0).abs() < 1e-4, "R/G drifted: {:?}", col);
        assert!((col[1] / col[2] - 2.0).abs() < 1e-4, "G/B drifted: {:?}", col);
    }

    #[test]
    fn looks_keep_neutrals_neutral_and_differ_on_colour_patches() {
        use crate::params::Look;
        let grey = flat(2, 2, [0.18, 0.18, 0.18]);
        let img_g = SceneImage { width: 2, height: 2, data: &grey, reference_white: 1.0 };
        for look in Look::ALL {
            let r = render(&img_g, &EditParams { look, ..Default::default() }, 2, 2, OutputSpace::Srgb);
            let px = &r.rgba[..3];
            assert!(
                px[0].abs_diff(px[1]) <= 1 && px[1].abs_diff(px[2]) <= 1,
                "{look:?} broke neutral grey: {px:?}"
            );
        }

        let colour = flat(2, 2, [0.45, 0.20, 0.08]);
        let img_c = SceneImage { width: 2, height: 2, data: &colour, reference_white: 1.0 };
        let neutral = render(&img_c, &EditParams { look: Look::Neutral, ..Default::default() }, 2, 2, OutputSpace::Srgb);
        let vivid = render(&img_c, &EditParams { look: Look::Vivid, ..Default::default() }, 2, 2, OutputSpace::Srgb);
        let portrait = render(&img_c, &EditParams { look: Look::Portrait, ..Default::default() }, 2, 2, OutputSpace::Srgb);
        assert_ne!(&neutral.rgba[..3], &vivid.rgba[..3], "Vivid should visibly differ from Neutral");
        assert_ne!(&neutral.rgba[..3], &portrait.rgba[..3], "Portrait should visibly differ from Neutral");
    }
}
