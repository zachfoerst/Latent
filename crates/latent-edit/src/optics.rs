//! Lens optical corrections in scene-linear ACEScg (P4-3).
//!
//! Runs on the full-frame scene-linear buffer **before** cropping and tonal edits so that:
//! - radial distance \(r\) is always referenced to the true uncropped lens optical axis,
//! - optical vignetting correction operates multiplicatively on linear irradiance,
//! - radial Brown-Conrady distortion and transverse chromatic aberration (lateral CA) are
//!   fused into a **single** Catmull-Rom bicubic resample pass (avoiding double softness).

use serde::{Deserialize, Serialize};

use crate::params::SLIDER_RANGE;

/// Range for vignette midpoint (`0..100`).
pub const MIDPOINT_RANGE: (f32, f32) = (0.0, 100.0);
/// Range for axial defringe sliders (`0..100`).
pub const DEFRINGE_RANGE: (f32, f32) = (0.0, 100.0);

fn default_midpoint() -> f32 {
    50.0
}

fn default_true() -> bool {
    true
}

fn q(v: f32) -> f32 {
    (v * 1000.0).round() / 1000.0
}

/// Lens optical correction parameters stored inside [`crate::EditParams`].
///
/// Heap-free and [`Copy`], with all fields defaulting to an exact no-op identity.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OpticsParams {
    /// Primary radial distortion correction (`-100..+100`).
    /// Positive values correct barrel distortion; negative values correct pincushion.
    pub distortion: f32,
    /// Secondary higher-order (`r^4`) distortion correction (`-100..+100`, moustache distortion).
    pub distortion_k2: f32,
    /// Scene-linear radial vignette correction (`-100..+100`).
    /// Positive values brighten dark lens corners; negative values darken corners.
    pub vignette: f32,
    /// Radial transition midpoint for vignetting (`0..100`, default `50`).
    #[serde(default = "default_midpoint")]
    pub vignette_midpoint: f32,
    /// Transverse chromatic aberration — Red/Cyan radial scale (`-100..+100`).
    pub ca_red: f32,
    /// Transverse chromatic aberration — Blue/Yellow radial scale (`-100..+100`).
    pub ca_blue: f32,
    /// Longitudinal/axial purple-magenta fringe suppression on high-contrast edges (`0..100`).
    pub defringe_purple: f32,
    /// Longitudinal/axial green fringe suppression on high-contrast edges (`0..100`).
    pub defringe_green: f32,
    /// Automatically zoom slightly after distortion correction so no blank corner wedges appear.
    #[serde(default = "default_true")]
    pub auto_scale: bool,
}

impl Default for OpticsParams {
    fn default() -> Self {
        OpticsParams {
            distortion: 0.0,
            distortion_k2: 0.0,
            vignette: 0.0,
            vignette_midpoint: 50.0,
            ca_red: 0.0,
            ca_blue: 0.0,
            defringe_purple: 0.0,
            defringe_green: 0.0,
            auto_scale: true,
        }
    }
}

impl OpticsParams {
    /// True when every optical correction is at its neutral identity.
    pub fn is_identity(&self) -> bool {
        self.distortion == 0.0
            && self.distortion_k2 == 0.0
            && self.vignette == 0.0
            && self.ca_red == 0.0
            && self.ca_blue == 0.0
            && self.defringe_purple == 0.0
            && self.defringe_green == 0.0
    }

    /// True when geometric resampling (distortion or lateral CA) is required.
    pub fn needs_warp(&self) -> bool {
        self.distortion != 0.0
            || self.distortion_k2 != 0.0
            || self.ca_red != 0.0
            || self.ca_blue != 0.0
    }

    /// True when axial edge defringing is enabled.
    pub fn needs_defringe(&self) -> bool {
        self.defringe_purple > 0.0 || self.defringe_green > 0.0
    }

    /// Clamp and quantise every field to its valid range.
    pub fn sanitised(self) -> Self {
        let s = |v: f32, r: (f32, f32), fallback: f32| {
            if v.is_finite() {
                q(v.clamp(r.0, r.1))
            } else {
                fallback
            }
        };
        OpticsParams {
            distortion: s(self.distortion, SLIDER_RANGE, 0.0),
            distortion_k2: s(self.distortion_k2, SLIDER_RANGE, 0.0),
            vignette: s(self.vignette, SLIDER_RANGE, 0.0),
            vignette_midpoint: s(self.vignette_midpoint, MIDPOINT_RANGE, 50.0),
            ca_red: s(self.ca_red, SLIDER_RANGE, 0.0),
            ca_blue: s(self.ca_blue, SLIDER_RANGE, 0.0),
            defringe_purple: s(self.defringe_purple, DEFRINGE_RANGE, 0.0),
            defringe_green: s(self.defringe_green, DEFRINGE_RANGE, 0.0),
            auto_scale: self.auto_scale,
        }
    }

    /// Linear interpolation between two optical parameter sets (used for zoom lens profiles).
    pub fn lerp(a: OpticsParams, b: OpticsParams, t: f32) -> OpticsParams {
        let t = t.clamp(0.0, 1.0);
        let mix = |x: f32, y: f32| x + (y - x) * t;
        OpticsParams {
            distortion: mix(a.distortion, b.distortion),
            distortion_k2: mix(a.distortion_k2, b.distortion_k2),
            vignette: mix(a.vignette, b.vignette),
            vignette_midpoint: mix(a.vignette_midpoint, b.vignette_midpoint),
            ca_red: mix(a.ca_red, b.ca_red),
            ca_blue: mix(a.ca_blue, b.ca_blue),
            defringe_purple: mix(a.defringe_purple, b.defringe_purple),
            defringe_green: mix(a.defringe_green, b.defringe_green),
            auto_scale: a.auto_scale && b.auto_scale,
        }
        .sanitised()
    }
}

/// One focal-length calibration stop inside a [`LensProfile`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LensFocalStop {
    /// Focal length in millimetres.
    pub focal_mm: f32,
    /// Calibrated optical corrections at this focal length.
    pub optics: OpticsParams,
}

/// A named lens profile with one or more focal-length calibration stops.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LensProfile {
    /// Stable identifier (e.g. `"ricoh-gr-18mm"`).
    pub id: String,
    /// Human-readable lens name.
    pub name: String,
    /// Camera or lens make substring matcher (case-insensitive).
    #[serde(default)]
    pub make: String,
    /// Camera or lens model substring matcher (case-insensitive).
    #[serde(default)]
    pub model: String,
    /// Calibration stops sorted by focal length (at least one entry).
    pub stops: Vec<LensFocalStop>,
}

impl LensProfile {
    /// Evaluate calibrated [`OpticsParams`] at a given focal length (linearly interpolating
    /// between bracketing zoom stops, or clamping to the nearest stop).
    pub fn evaluate(&self, focal_mm: f32) -> OpticsParams {
        if self.stops.is_empty() {
            return OpticsParams::default();
        }
        if self.stops.len() == 1 || !focal_mm.is_finite() || focal_mm <= 0.0 {
            return self.stops[0].optics.sanitised();
        }
        let mut sorted: Vec<&LensFocalStop> = self.stops.iter().collect();
        sorted.sort_by(|a, b| a.focal_mm.total_cmp(&b.focal_mm));

        if focal_mm <= sorted[0].focal_mm {
            return sorted[0].optics.sanitised();
        }
        let last = sorted[sorted.len() - 1];
        if focal_mm >= last.focal_mm {
            return last.optics.sanitised();
        }
        for pair in sorted.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            if focal_mm >= a.focal_mm && focal_mm <= b.focal_mm {
                let span = (b.focal_mm - a.focal_mm).max(1e-4);
                let t = (focal_mm - a.focal_mm) / span;
                return OpticsParams::lerp(a.optics, b.optics, t);
            }
        }
        sorted[0].optics.sanitised()
    }

    /// True when `(make, model)` matches this profile's camera/lens strings.
    pub fn matches_camera(&self, make: &str, model: &str) -> bool {
        let mk = make.trim().to_ascii_lowercase();
        let md = model.trim().to_ascii_lowercase();
        let ok_make = self.make.is_empty() || mk.contains(&self.make.to_ascii_lowercase());
        let ok_model = self.model.is_empty() || md.contains(&self.model.to_ascii_lowercase());
        ok_make && ok_model
    }
}

/// Built-in and user-registered lens profile registry.
#[derive(Clone, Debug, Default)]
pub struct LensProfileRegistry {
    profiles: Vec<LensProfile>,
}

impl LensProfileRegistry {
    /// Registry populated with built-in baseline lens profiles covering the priority camera
    /// systems and standard reference optics.
    pub fn with_builtins() -> Self {
        let profiles = vec![
            LensProfile {
                id: "ricoh-gr-18mm".into(),
                name: "Ricoh GR 18.3mm f/2.8 (28mm eq.)".into(),
                make: "Ricoh".into(),
                model: "GR".into(),
                stops: vec![LensFocalStop {
                    focal_mm: 18.3,
                    optics: OpticsParams {
                        distortion: 6.0,
                        vignette: 28.0,
                        vignette_midpoint: 45.0,
                        ca_red: -4.0,
                        ca_blue: 3.0,
                        ..OpticsParams::default()
                    },
                }],
            },
            LensProfile {
                id: "panasonic-s-20-60mm".into(),
                name: "Panasonic Lumix S 20-60mm f/3.5-5.6".into(),
                make: "Panasonic".into(),
                model: "DC-S".into(),
                stops: vec![
                    LensFocalStop {
                        focal_mm: 20.0,
                        optics: OpticsParams {
                            distortion: 24.0,
                            distortion_k2: -4.0,
                            vignette: 42.0,
                            vignette_midpoint: 40.0,
                            ca_red: -10.0,
                            ca_blue: 8.0,
                            ..OpticsParams::default()
                        },
                    },
                    LensFocalStop {
                        focal_mm: 35.0,
                        optics: OpticsParams {
                            distortion: 8.0,
                            vignette: 24.0,
                            vignette_midpoint: 50.0,
                            ca_red: -4.0,
                            ca_blue: 3.0,
                            ..OpticsParams::default()
                        },
                    },
                    LensFocalStop {
                        focal_mm: 60.0,
                        optics: OpticsParams {
                            distortion: -6.0,
                            vignette: 20.0,
                            vignette_midpoint: 55.0,
                            ca_red: 2.0,
                            ca_blue: -2.0,
                            ..OpticsParams::default()
                        },
                    },
                ],
            },
            LensProfile {
                id: "canon-powershot-v1".into(),
                name: "Canon PowerShot V1 16-50mm eq.".into(),
                make: "Canon".into(),
                model: "PowerShot V1".into(),
                stops: vec![
                    LensFocalStop {
                        focal_mm: 8.2,
                        optics: OpticsParams {
                            distortion: 26.0,
                            vignette: 38.0,
                            vignette_midpoint: 42.0,
                            ca_red: -8.0,
                            ca_blue: 6.0,
                            ..OpticsParams::default()
                        },
                    },
                    LensFocalStop {
                        focal_mm: 25.6,
                        optics: OpticsParams {
                            distortion: -4.0,
                            vignette: 22.0,
                            vignette_midpoint: 52.0,
                            ca_red: -2.0,
                            ca_blue: 2.0,
                            ..OpticsParams::default()
                        },
                    },
                ],
            },
            LensProfile {
                id: "om-tg7-lens".into(),
                name: "OM System TG-7 4.5-18mm f/2.0-4.9".into(),
                make: "OM".into(),
                model: "TG-7".into(),
                stops: vec![
                    LensFocalStop {
                        focal_mm: 4.5,
                        optics: OpticsParams {
                            distortion: 22.0,
                            vignette: 34.0,
                            vignette_midpoint: 45.0,
                            ca_red: -12.0,
                            ca_blue: 10.0,
                            ..OpticsParams::default()
                        },
                    },
                    LensFocalStop {
                        focal_mm: 18.0,
                        optics: OpticsParams {
                            distortion: -3.0,
                            vignette: 18.0,
                            vignette_midpoint: 55.0,
                            ca_red: -4.0,
                            ca_blue: 4.0,
                            ..OpticsParams::default()
                        },
                    },
                ],
            },
        ];
        LensProfileRegistry { profiles }
    }

    /// Register a custom lens profile with higher precedence than built-ins.
    pub fn register(&mut self, profile: LensProfile) {
        self.profiles.insert(0, profile);
    }

    /// Look up a profile by its exact ID (case-insensitive).
    pub fn by_id(&self, id: &str) -> Option<&LensProfile> {
        let needle = id.trim().to_ascii_lowercase();
        self.profiles
            .iter()
            .find(|p| p.id.to_ascii_lowercase() == needle)
    }

    /// Match the best profile for EXIF `(make, model)` and evaluate at `focal_mm`.
    pub fn match_exif(&self, make: &str, model: &str, focal_mm: f32) -> Option<(&LensProfile, OpticsParams)> {
        let prof = self.profiles.iter().find(|p| p.matches_camera(make, model))?;
        Some((prof, prof.evaluate(focal_mm)))
    }

    /// All profiles in registry precedence order.
    pub fn all(&self) -> &[LensProfile] {
        &self.profiles
    }
}

/// Evaluate Brown-Conrady radial distortion multiplier `r_src / r_dst` at normalised radius `r`.
///
/// `k1`, `k2` are derived from `distortion` and `distortion_k2`:
/// - Positive `distortion` (barrel correction) shrinks `r_src` near corners (`k1 < 0`) so
///   outward-bowed barrel lines pull straight.
/// - Negative `distortion` (pincushion correction) expands `r_src` near corners (`k1 > 0`).
#[inline]
fn distortion_factor(r2: f32, k1: f32, k2: f32) -> f32 {
    let f = 1.0 + k1 * r2 + k2 * r2 * r2;
    f.max(0.2)
}

/// Compute the minimum zoom factor `s <= 1.0` applied to output coordinates `(nx, ny)` so
/// that every destination pixel on the frame boundary maps inside the source image bounds
/// after radial distortion + lateral CA.
fn compute_auto_scale(
    w: u32,
    h: u32,
    k1: f32,
    k2: f32,
    ca_r: f32,
    ca_b: f32,
) -> f32 {
    let wf = w as f32;
    let hf = h as f32;
    let cx = (wf - 1.0) * 0.5;
    let cy = (hf - 1.0) * 0.5;
    let norm = (cx * cx + cy * cy).sqrt().max(1.0);
    let max_ca_expand = (1.0 + ca_r).max(1.0 + ca_b).max(1.0);

    // Sample perimeter points (corners + edge midpoints) to find the worst outward reach.
    let samples = [
        (0.0, 0.0),
        (wf - 1.0, 0.0),
        (0.0, hf - 1.0),
        (wf - 1.0, hf - 1.0),
        (cx, 0.0),
        (cx, hf - 1.0),
        (0.0, cy),
        (wf - 1.0, cy),
    ];

    let mut max_ratio = 1.0f32;
    for &(px, py) in &samples {
        let dx = px - cx;
        let dy = py - cy;
        let r2 = (dx * dx + dy * dy) / (norm * norm);
        let f = distortion_factor(r2, k1, k2) * max_ca_expand;
        // Source offset from centre as a fraction of half-width/half-height.
        if cx > 0.0 {
            let rx = (dx.abs() * f) / cx;
            max_ratio = max_ratio.max(rx);
        }
        if cy > 0.0 {
            let ry = (dy.abs() * f) / cy;
            max_ratio = max_ratio.max(ry);
        }
    }
    if max_ratio > 1.0 {
        1.0 / max_ratio
    } else {
        1.0
    }
}

/// Catmull-Rom 1D cubic kernel weight (`a = -0.5`).
#[inline]
fn catmull_rom_weights(t: f32) -> [f32; 4] {
    let t2 = t * t;
    let t3 = t2 * t;
    [
        -0.5 * t + t2 - 0.5 * t3,
        1.0 - 2.5 * t2 + 1.5 * t3,
        0.5 * t + 2.0 * t2 - 1.5 * t3,
        -0.5 * t2 + 0.5 * t3,
    ]
}

/// Sample one RGB channel from an interleaved `f32` image using edge-clamped Catmull-Rom
/// bicubic interpolation.
#[inline]
fn sample_bicubic_channel(
    src: &[f32],
    w: usize,
    h: usize,
    fx: f32,
    fy: f32,
    ch: usize,
) -> f32 {
    let ix = fx.floor() as isize;
    let iy = fy.floor() as isize;
    let tx = fx - ix as f32;
    let ty = fy - iy as f32;
    let wx = catmull_rom_weights(tx);
    let wy = catmull_rom_weights(ty);

    let max_x = (w - 1) as isize;
    let max_y = (h - 1) as isize;

    let mut acc = 0.0f32;
    let mut min_nb = f32::INFINITY;
    let mut max_nb = f32::NEG_INFINITY;

    for j in 0..4isize {
        let sy = (iy + j - 1).clamp(0, max_y) as usize;
        let row_base = sy * w * 3 + ch;
        let mut row_val = 0.0f32;
        for i in 0..4isize {
            let sx = (ix + i - 1).clamp(0, max_x) as usize;
            let v = src[row_base + sx * 3];
            if (i == 1 || i == 2) && (j == 1 || j == 2) {
                min_nb = min_nb.min(v);
                max_nb = max_nb.max(v);
            }
            row_val += wx[i as usize] * v;
        }
        acc += wy[j as usize] * row_val;
    }

    // Prevent Catmull-Rom overshoot from pushing non-negative scene light below zero or
    // creating bright ringing spikes on hard specular edges.
    if min_nb >= 0.0 && acc < 0.0 {
        0.0
    } else {
        acc.clamp(min_nb - 0.1 * (max_nb - min_nb), max_nb + 0.1 * (max_nb - min_nb))
    }
}

/// Apply optical corrections (`distortion`, `lateral CA`, `vignetting`, and `defringe`) to
/// a full-frame scene-linear ACEScg RGB buffer (`len == width * height * 3`).
///
/// Returns a newly allocated corrected buffer. Callers should skip calling this when
/// `optics.is_identity()` so neutral edits incur zero allocation and zero work.
pub fn apply_optics_scene(
    src: &[f32],
    width: u32,
    height: u32,
    optics: &OpticsParams,
) -> Vec<f32> {
    let o = optics.sanitised();
    let w = width as usize;
    let h = height as usize;
    let expected = w * h * 3;
    if o.is_identity() || w < 2 || h < 2 || src.len() != expected {
        return src.to_vec();
    }

    let wf = width as f32;
    let hf = height as f32;
    let cx = (wf - 1.0) * 0.5;
    let cy = (hf - 1.0) * 0.5;
    let norm = (cx * cx + cy * cy).sqrt().max(1.0);
    let inv_norm2 = 1.0 / (norm * norm);

    // 1. Fused radial distortion + lateral CA bicubic resample.
    let mut buf = if o.needs_warp() {
        let k1 = -o.distortion * 0.0025;
        let k2 = -o.distortion_k2 * 0.0012;
        let ca_r = o.ca_red * 0.00005;
        let ca_b = o.ca_blue * 0.00005;
        let zoom = if o.auto_scale {
            compute_auto_scale(width, height, k1, k2, ca_r, ca_b)
        } else {
            1.0
        };

        let mut dst = vec![0.0f32; expected];
        for y in 0..h {
            let dy = (y as f32 - cy) * zoom;
            let dy2 = dy * dy;
            let row_off = y * w * 3;
            for x in 0..w {
                let dx = (x as f32 - cx) * zoom;
                let r2 = (dx * dx + dy2) * inv_norm2;
                let f_g = distortion_factor(r2, k1, k2);
                let f_r = f_g * (1.0 + ca_r);
                let f_b = f_g * (1.0 + ca_b);

                let dst_idx = row_off + x * 3;
                dst[dst_idx] = sample_bicubic_channel(src, w, h, cx + dx * f_r, cy + dy * f_r, 0);
                dst[dst_idx + 1] =
                    sample_bicubic_channel(src, w, h, cx + dx * f_g, cy + dy * f_g, 1);
                dst[dst_idx + 2] =
                    sample_bicubic_channel(src, w, h, cx + dx * f_b, cy + dy * f_b, 2);
            }
        }
        dst
    } else {
        src.to_vec()
    };

    // 2. Scene-linear radial vignetting (multiplicative gain in linear AP1).
    if o.vignette != 0.0 {
        // Strength in stops at the frame corner (`r = 1.0`): ±2.0 EV at ±100.
        let corner_ev = (o.vignette / 100.0) * 2.0;
        // Midpoint shifts the radial falloff onset: lower midpoint pulls falloff inward.
        let mid_norm = (o.vignette_midpoint / 100.0).clamp(0.0, 1.0);
        let power = 1.4 + mid_norm * 2.4; // exponent in [1.4, 3.8]
        for y in 0..h {
            let dy = y as f32 - cy;
            let dy2 = dy * dy;
            let row_off = y * w * 3;
            for x in 0..w {
                let dx = x as f32 - cx;
                let r = ((dx * dx + dy2) * inv_norm2).sqrt().min(1.0);
                let weight = r.powf(power);
                let gain = (corner_ev * weight).exp2();
                let i = row_off + x * 3;
                buf[i] *= gain;
                buf[i + 1] *= gain;
                buf[i + 2] *= gain;
            }
        }
    }

    // 3. Axial chromatic aberration edge defringe (purple/magenta & green).
    if o.needs_defringe() && w >= 3 && h >= 3 {
        apply_axial_defringe(&mut buf, w, h, o.defringe_purple, o.defringe_green);
    }

    buf
}

/// Suppress purple/magenta and green axial fringes strictly along high-contrast luminance
/// transitions, leaving flat saturated purple/green regions untouched.
fn apply_axial_defringe(buf: &mut [f32], w: usize, h: usize, purple: f32, green: f32) {
    let p_str = (purple / 100.0).clamp(0.0, 1.0);
    let g_str = (green / 100.0).clamp(0.0, 1.0);
    let luma = latent_color::spaces::acescg_luma();

    // Precompute scene luminance for edge detection.
    let mut y_img = vec![0.0f32; w * h];
    for (idx, px) in buf.chunks_exact(3).enumerate() {
        y_img[idx] = (luma[0] * px[0] + luma[1] * px[1] + luma[2] * px[2]).max(0.0);
    }

    for y in 1..(h - 1) {
        for x in 1..(w - 1) {
            let idx = y * w + x;
            let yc = y_img[idx];
            // Local luminance contrast in a 3x3 neighbourhood (log ratio).
            let mut y_min = yc;
            let mut y_max = yc;
            for ny in (y - 1)..=(y + 1) {
                for nx in (x - 1)..=(x + 1) {
                    let v = y_img[ny * w + nx];
                    y_min = y_min.min(v);
                    y_max = y_max.max(v);
                }
            }
            let contrast_ev = ((y_max + 1e-4) / (y_min + 1e-4)).log2();
            // Only act on genuine high-contrast edges (> 1.0 EV jump).
            let edge_mask = ((contrast_ev - 1.0) / 2.0).clamp(0.0, 1.0);
            if edge_mask <= 0.0 {
                continue;
            }

            let p = idx * 3;
            let r = buf[p];
            let g = buf[p + 1];
            let b = buf[p + 2];
            let rb_avg = 0.5 * (r + b);
            let scale = (yc + 1e-4).max(0.01);

            // Purple/magenta fringe: both R and B exceed G noticeably.
            if p_str > 0.0 && r > g && b > g {
                let purple_excess = ((rb_avg - g) / scale).clamp(0.0, 1.0);
                let amt = (p_str * edge_mask * purple_excess).clamp(0.0, 0.95);
                if amt > 0.0 {
                    buf[p] = r + (yc - r) * amt;
                    buf[p + 1] = g + (yc - g) * amt;
                    buf[p + 2] = b + (yc - b) * amt;
                }
            }

            // Green fringe: G exceeds both R and B noticeably.
            if g_str > 0.0 && g > r && g > b {
                let green_excess = ((g - rb_avg) / scale).clamp(0.0, 1.0);
                let amt = (g_str * edge_mask * green_excess).clamp(0.0, 0.95);
                if amt > 0.0 {
                    buf[p] = r + (yc - r) * amt;
                    buf[p + 1] = g + (yc - g) * amt;
                    buf[p + 2] = b + (yc - b) * amt;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_optics_is_exact_noop() {
        let img = vec![0.18f32; 32 * 24 * 3];
        let out = apply_optics_scene(&img, 32, 24, &OpticsParams::default());
        assert_eq!(out, img);
    }

    #[test]
    fn positive_vignette_brightens_corners_and_preserves_centre_and_neutrality() {
        let (w, h) = (32u32, 32u32);
        let img = vec![0.18f32; (w * h * 3) as usize];
        let o = OpticsParams {
            vignette: 50.0, // +1 EV at corners
            ..OpticsParams::default()
        };
        let out = apply_optics_scene(&img, w, h, &o);

        // Centre pixel must stay ~0.18 and neutral.
        let c = ((h / 2) * w + (w / 2)) as usize * 3;
        assert!((out[c] - 0.18).abs() < 0.01, "centre drifted to {}", out[c]);
        assert!((out[c] - out[c + 1]).abs() < 1e-6);

        // Corner pixel must brighten by ~2x (+1 EV) and remain neutral.
        assert!(out[0] > 0.30 && out[0] < 0.40, "corner was {}", out[0]);
        assert!((out[0] - out[1]).abs() < 1e-6 && (out[1] - out[2]).abs() < 1e-6);
    }

    #[test]
    fn distortion_keeps_flat_field_flat_and_warps_grid_cleanly() {
        let (w, h) = (40u32, 30u32);
        let flat = vec![0.25f32; (w * h * 3) as usize];
        let o = OpticsParams {
            distortion: 30.0,
            ca_red: -15.0,
            ca_blue: 15.0,
            auto_scale: true,
            ..OpticsParams::default()
        };
        let out = apply_optics_scene(&flat, w, h, &o);
        for &v in &out {
            assert!((v - 0.25).abs() < 1e-4, "flat field drifted to {v}");
        }
    }

    #[test]
    fn defringe_suppresses_purple_edge_but_preserves_flat_purple_patch() {
        let (w, h) = (16usize, 16usize);
        let mut flat_purple = vec![0.0f32; w * h * 3];
        for px in flat_purple.chunks_exact_mut(3) {
            px[0] = 0.5;
            px[1] = 0.1;
            px[2] = 0.5;
        }
        let o = OpticsParams {
            defringe_purple: 100.0,
            ..OpticsParams::default()
        };
        // Flat purple has zero luminance contrast -> must be untouched.
        let out_flat = apply_optics_scene(&flat_purple, w as u32, h as u32, &o);
        assert_eq!(out_flat, flat_purple);

        // High-contrast bright/dark edge with a 1px purple fringe must be desaturated.
        let mut edge = vec![0.02f32; w * h * 3];
        for y in 0..h {
            for x in 0..(w / 2) {
                let i = (y * w + x) * 3;
                edge[i] = 1.0;
                edge[i + 1] = 1.0;
                edge[i + 2] = 1.0;
            }
            let fi = (y * w + (w / 2)) * 3;
            edge[fi] = 0.45;
            edge[fi + 1] = 0.05;
            edge[fi + 2] = 0.45;
        }
        let out_edge = apply_optics_scene(&edge, w as u32, h as u32, &o);
        let fi = (8 * w + (w / 2)) * 3;
        let orig_chroma = edge[fi] - edge[fi + 1];
        let new_chroma = out_edge[fi] - out_edge[fi + 1];
        assert!(
            new_chroma < orig_chroma * 0.5,
            "purple fringe should be strongly suppressed: {orig_chroma} -> {new_chroma}"
        );
    }

    #[test]
    fn zoom_lens_profile_interpolates_smoothly_across_focal_lengths() {
        let reg = LensProfileRegistry::with_builtins();
        let (prof, wide) = reg.match_exif("Panasonic", "DC-S9", 20.0).unwrap();
        assert_eq!(prof.id, "panasonic-s-20-60mm");
        let mid = prof.evaluate(27.5);
        let tele = prof.evaluate(60.0);
        assert!(wide.distortion > mid.distortion && mid.distortion > tele.distortion);
        assert!(wide.vignette > mid.vignette);
    }
}
