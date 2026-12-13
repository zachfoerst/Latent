//! The ACES Reference Rendering Transform and Output Device Transform front end.
//!
//! This module replaces the phase-1 luminance shoulder (backlog P2-4) with a faithful
//! Rust port of the Academy's official transforms, taken from the CTL sources published
//! in `aces-dev` v1.3.1:
//!
//! * `RRT.ctl` — `urn:ampas:aces:transformId:v1.5:RRT.a1.0.3`
//! * `ACESlib.RRT_Common.ctl` — glow module, red modifier, desaturation constants
//! * `ACESlib.Tonescales.ctl` — `segmented_spline_c5_fwd` / `segmented_spline_c9_fwd`
//!   and the `RRT_PARAMS` / `ODT_48nits` coefficient tables
//! * `ACESlib.Transform_Common.ctl`, `ACESlib.Utilities_Color.ctl` — saturation, YC,
//!   hue helpers and `calc_sat_adjust_matrix`
//! * `ODT.Academy.sRGB_100nits_dim.ctl` —
//!   `urn:ampas:aces:transformId:v1.5:ODT.Academy.RGBmonitor_100nits_dim.a1.0.3`
//!
//! ## What runs here, and what runs in Little CMS
//!
//! The official sRGB ODT ends with a matrix to the display primaries, a D60→D65
//! chromatic adaptation, a clamp and the inverse sRGB EOTF. Latent delegates exactly
//! that tail to Little CMS, which performs the same Bradford adaptation and the same
//! transfer function against the *real* display profile rather than an assumed one
//! (this equivalence is already pinned by the phase-2 matched-profile tests). This
//! module therefore implements:
//!
//! ```text
//! scene-linear AP1 (ACEScg)          ← the Latent working space
//!   │ AP1 → AP0                        (RRT input is ACES/AP0)
//!   ▼
//! RRT.a1.0.3
//!   glow module (per-pixel, exactly as the distributed CTL defines it)
//!   red modifier (hue-weighted red highlight pivot)
//!   clamp ≥ 0, AP0 → AP1
//!   global desaturation (factor 0.96 toward AP1 luminance)
//!   segmented spline c5 per channel    (scene light → nits, mid grey 0.18 → 4.8)
//!   AP1 → AP0                          (output is OCES)
//!   ▼
//! ODT.Academy.sRGB_100nits_dim.a1.0.3, front end
//!   OCES → AP1
//!   segmented spline c9 per channel    (→ display nits, capped at CINEMA_WHITE 48)
//!   Y → linear code value              ((Y − CINEMA_BLACK) / (48 − CINEMA_BLACK))
//!   dark-surround → dim-surround gamma (Y^0.9811 in xyY, hue-preserving)
//!   ODT desaturation                   (factor 0.93 toward AP1 luminance)
//!   ▼
//! display-referred linear AP1          → handed to Little CMS (or the EditKernel's
//!                                        matrix + OETF output stage on the phone)
//! ```
//!
//! ## Deviations from the CTL, all deliberate and documented
//!
//! * **Non-finite input.** CTL leaves NaN/Inf undefined. The caller ([`crate::tone`])
//!   sanitises non-finite samples to `[0, HALF_MAX]` before this module sees them;
//!   nothing inside relies on NaN semantics.
//! * **The final device clamp.** The official ODT clamps in *device* RGB after its
//!   output matrix; Latent clamps in display-referred AP1 before Little CMS, as phase 1
//!   did. The two differ only for colours that are far outside the destination gamut,
//!   where both paths clip; the ACES gamut handling proper (desaturation matrices,
//!   spline compression, red modifier) runs identically before that point.
//! * **All arithmetic is f32**, matching CTL's float type. Matrices are derived in f64
//!   from the published primaries and narrowed once, following [`crate::spaces`].
//!
//! ## Validation
//!
//! The spline knots are ground truth from the CTL parameter tables: `c5(0.18) = 4.8`,
//! `c9` maps that to `4.8`, and `c9(c5(0.18 · 2^6.5)) = 48`. Beyond that, every test
//! vector in [`CROSS_CHECK_VECTORS`] was produced by an independent pure-Python f32
//! transcription of the same CTL files (kept outside Git with the other validation
//! artifacts); the Rust port must agree with it to within float noise.

// Every float literal in this module is a verbatim transcription of a published CTL
// constant or reference vector. `excessive_precision` fires on digits that f32 rounds
// away harmlessly; keeping the source digits exactly as published is worth more than
// the shortest round-tripping form, so the lint is off here by design.
#![allow(clippy::excessive_precision)]

use std::sync::OnceLock;

use crate::matrix::{rgb_to_xyz_from_primaries, Mat3f};
use crate::spaces::{acescg_luma, acescg_to_xyz, ACES_D60_XYZ, AP0_PRIMARIES};

/// CTL's `HALF_MIN`: the smallest normalised half float, and the spline's input floor.
pub const HALF_MIN: f32 = 6.103515625e-05;
/// CTL's `HALF_MAX`: the largest half float, and the RRT's internal clamp ceiling.
pub const HALF_MAX: f32 = 65504.0;

/// ACES transform ID of the RRT this module ports.
pub const RRT_TRANSFORM_ID: &str = "urn:ampas:aces:transformId:v1.5:RRT.a1.0.3";
/// ACES transform ID of the ODT whose front end this module ports.
pub const ODT_TRANSFORM_ID: &str =
    "urn:ampas:aces:transformId:v1.5:ODT.Academy.RGBmonitor_100nits_dim.a1.0.3";

/// CTL's `TINY` (ACESlib.Transform_Common).
const TINY: f32 = 1e-10;

// RRT constants (ACESlib.RRT_Common.ctl).
const RRT_GLOW_GAIN: f32 = 0.05;
const RRT_GLOW_MID: f32 = 0.08;
const RRT_RED_SCALE: f32 = 0.82;
const RRT_RED_PIVOT: f32 = 0.03;
const RRT_RED_WIDTH: f32 = 135.0;
const RRT_SAT_FACTOR: f32 = 0.96;

// ODT constants (ACESlib.ODT_Common.ctl).
const CINEMA_WHITE: f32 = 48.0;
const DIM_SURROUND_GAMMA: f32 = 0.9811;
const ODT_SAT_FACTOR: f32 = 0.93;

/// CTL `segmented_spline_c5_fwd` coefficient table for the RRT (`RRT_PARAMS`).
/// CTL spline coefficients shared with the GPU implementation.
pub const RRT_COEFS_LOW: [f32; 6] = [
    -4.0,
    -4.0,
    -3.1573765773,
    -0.4852499958,
    1.8477324706,
    1.8477324706,
];
/// CTL spline coefficients shared with the GPU implementation.
pub const RRT_COEFS_HIGH: [f32; 6] = [
    -0.7185482425,
    2.0810307172,
    3.6681241237,
    4.0,
    4.0,
    4.0,
];

/// CTL `segmented_spline_c9_fwd` coefficient table for the 48-nit ODT (`ODT_48nits`).
/// CTL spline coefficients shared with the GPU implementation.
pub const ODT_COEFS_LOW: [f32; 10] = [
    -1.6989700043,
    -1.6989700043,
    -1.4779,
    -1.2291,
    -0.8648,
    -0.4480,
    0.00518,
    0.4511080334,
    0.9113744414,
    0.9113744414,
];
/// CTL spline coefficients shared with the GPU implementation.
pub const ODT_COEFS_HIGH: [f32; 10] = [
    0.5154386965,
    0.8470437783,
    1.1358,
    1.3802,
    1.5197,
    1.5985,
    1.6467,
    1.6746091357,
    1.6878733390,
    1.6878733390,
];

/// CTL's textbook monomial matrix `M` (ACESlib.Tonescales).
const MONOMIAL_M: [[f32; 3]; 3] = [
    [0.5, -1.0, 0.5],
    [-1.0, 1.0, 0.5],
    [0.5, 0.0, 0.0],
];

/// A segmented spline with everything constant-folded: the CTL evaluates
/// `log10(minPoint.x)` etc. per call; hoisting them into a table changes nothing
/// numerically (the same f32 values) and keeps the per-pixel loop branch-light.
#[derive(Clone, Debug)]
struct SplineConsts {
    coefs_low: &'static [f32],
    coefs_high: &'static [f32],
    /// CTL's `N_KNOTS_LOW - 1` (equal to `N_KNOTS_HIGH - 1`).
    knot_scale: f32,
    log_min_x: f32,
    log_mid_x: f32,
    log_max_x: f32,
    inv_low_span: f32,
    inv_high_span: f32,
    /// `log10(minPoint.y) - slopeLow * log10(minPoint.x)`.
    low_intercept: f32,
    slope_low: f32,
    /// `log10(maxPoint.y) - slopeHigh * log10(maxPoint.x)`.
    high_intercept: f32,
    slope_high: f32,
}

impl SplineConsts {
    /// Build from the CTL knot points. The knots' *y* values only matter at the two
    /// ends (the linear extensions); `mid_y` is pinned by the spline itself, which
    /// passes through `(coefs[j]+coefs[j+1])/2` at each interior knot.
    // The argument list mirrors the CTL `SegmentedSplineParams` struct field-for-field,
    // which is worth more for traceability than bundling it into a struct here.
    #[allow(clippy::too_many_arguments)]
    fn new(
        coefs_low: &'static [f32],
        coefs_high: &'static [f32],
        knot_scale: f32,
        min_x: f32,
        min_y: f32,
        mid_x: f32,
        max_x: f32,
        max_y: f32,
        slope_low: f32,
        slope_high: f32,
    ) -> Self {
        let log_min_x = min_x.log10();
        let log_mid_x = mid_x.log10();
        let log_max_x = max_x.log10();
        SplineConsts {
            coefs_low,
            coefs_high,
            knot_scale,
            log_min_x,
            log_mid_x,
            log_max_x,
            inv_low_span: 1.0 / (log_mid_x - log_min_x),
            inv_high_span: 1.0 / (log_max_x - log_mid_x),
            low_intercept: min_y.log10() - slope_low * log_min_x,
            slope_low,
            high_intercept: max_y.log10() - slope_high * log_max_x,
            slope_high,
        }
    }

    /// The CTL `segmented_spline_cN_fwd` evaluation, shared by c5 and c9.
    #[inline]
    fn eval(&self, x: f32) -> f32 {
        // "Check for negatives or zero before taking the log."
        let logx = x.max(HALF_MIN).log10();
        let logy = if logx <= self.log_min_x {
            logx * self.slope_low + self.low_intercept
        } else if logx < self.log_mid_x {
            let knot_coord = self.knot_scale * (logx - self.log_min_x) * self.inv_low_span;
            self.spline_segment(self.coefs_low, knot_coord)
        } else if logx < self.log_max_x {
            let knot_coord = self.knot_scale * (logx - self.log_mid_x) * self.inv_high_span;
            self.spline_segment(self.coefs_high, knot_coord)
        } else {
            logx * self.slope_high + self.high_intercept
        };
        10f32.powf(logy)
    }

    /// One B-spline segment: CTL's `monomials { t*t, t, 1 } · (cf × M)`.
    #[inline]
    fn spline_segment(&self, coefs: &[f32], knot_coord: f32) -> f32 {
        let j = (knot_coord as i32).clamp(0, (coefs.len() - 3) as i32) as usize;
        let t = knot_coord - j as f32;
        let cf = [coefs[j], coefs[j + 1], coefs[j + 2]];
        let tmp = [
            cf[0] * MONOMIAL_M[0][0] + cf[1] * MONOMIAL_M[1][0] + cf[2] * MONOMIAL_M[2][0],
            cf[0] * MONOMIAL_M[0][1] + cf[1] * MONOMIAL_M[1][1] + cf[2] * MONOMIAL_M[2][1],
            cf[0] * MONOMIAL_M[0][2] + cf[1] * MONOMIAL_M[1][2] + cf[2] * MONOMIAL_M[2][2],
        ];
        t * t * tmp[0] + t * tmp[1] + tmp[2]
    }
}

/// The composed RRT + ODT front end, with every matrix and spline constant prepared.
///
/// Cheap to build but not free (matrix derivations and inversions); use
/// [`AcesRrtOdt::shared`] in per-pixel loops.
#[derive(Clone, Debug)]
pub struct AcesRrtOdt {
    ap1_to_ap0: Mat3f,
    ap0_to_ap1: Mat3f,
    ap1_to_xyz: Mat3f,
    xyz_to_ap1: Mat3f,
    ap1_luma: [f32; 3],
    c5: SplineConsts,
    c9: SplineConsts,
    cinema_black: f32,
    inv_cinema_range: f32,
}

impl Default for AcesRrtOdt {
    fn default() -> Self {
        Self::new()
    }
}

impl AcesRrtOdt {
    /// Build the transform from the published primaries and CTL parameter tables.
    pub fn new() -> Self {
        let ap1_to_xyz = acescg_to_xyz();
        let ap0_to_xyz = rgb_to_xyz_from_primaries(AP0_PRIMARIES, ACES_D60_XYZ)
            .expect("AP0 primaries are non-degenerate");
        let xyz_to_ap0 = ap0_to_xyz.inverse().expect("AP0 is invertible");
        let xyz_to_ap1 = ap1_to_xyz.inverse().expect("AP1 is invertible");

        // CTL: AP0_2_AP1_MAT = AP0_2_XYZ · XYZ_2_AP1 (row-vector convention); in the
        // column-vector convention used here the product order reverses.
        let ap0_to_ap1 = xyz_to_ap1.mul(&ap0_to_xyz).to_f32();
        let ap1_to_ap0 = xyz_to_ap0.mul(&ap1_to_xyz).to_f32();

        // RRT_PARAMS (ACESlib.Tonescales.ctl). The x knot points are exactly
        // representable scalings of 0.18 by powers of two.
        let c5 = SplineConsts::new(
            &RRT_COEFS_LOW,
            &RRT_COEFS_HIGH,
            3.0,
            0.18f32 * 2f32.powi(-15),
            0.0001,
            0.18,
            0.18f32 * 2f32.powi(18),
            10000.0,
            0.0,
            0.0,
        );

        // ODT_48nits: its x knot points are *defined* as c5-spline outputs, so they are
        // evaluated through the same c5 the CTL evaluates them with.
        let c9_min_x = c5.eval(0.18f32 * 2f32.powf(-6.5));
        let c9_mid_x = c5.eval(0.18);
        let c9_max_x = c5.eval(0.18f32 * 2f32.powf(6.5));
        let c9 = SplineConsts::new(
            &ODT_COEFS_LOW,
            &ODT_COEFS_HIGH,
            7.0,
            c9_min_x,
            0.02,
            c9_mid_x,
            c9_max_x,
            CINEMA_WHITE,
            0.0,
            0.04,
        );

        // CINEMA_BLACK is "defined in this roundabout manner in order to be exactly
        // equal to the result returned by the cinema 48-nit ODT tonescale" (CTL comment).
        let cinema_black = 10f32.powf(0.02f32.log10());

        AcesRrtOdt {
            ap1_to_ap0,
            ap0_to_ap1,
            ap1_to_xyz: ap1_to_xyz.to_f32(),
            xyz_to_ap1: xyz_to_ap1.to_f32(),
            ap1_luma: acescg_luma(),
            c5,
            c9,
            cinema_black,
            inv_cinema_range: 1.0 / (CINEMA_WHITE - cinema_black),
        }
    }

    /// The process-wide instance for per-pixel loops.
    pub fn shared() -> &'static AcesRrtOdt {
        static SHARED: OnceLock<AcesRrtOdt> = OnceLock::new();
        SHARED.get_or_init(AcesRrtOdt::new)
    }

    /// CTL `segmented_spline_c5_fwd` with `RRT_PARAMS`: scene light → RRT nits.
    #[inline]
    pub fn spline_c5(&self, x: f32) -> f32 {
        self.c5.eval(x)
    }

    /// CTL `segmented_spline_c9_fwd` with `ODT_48nits`: OCES → display nits.
    #[inline]
    pub fn spline_c9(&self, x: f32) -> f32 {
        self.c9.eval(x)
    }

    /// The full RRT: scene-linear ACES (AP0) in, OCES (AP0, display-referred nits) out.
    ///
    /// A line-by-line port of `RRT.ctl` including the glow module and red modifier.
    /// The glow module in the distributed CTL is **per-pixel** (it derives its gain from
    /// the pixel's own YC luminance proxy); no spatial blur is involved.
    pub fn rrt(&self, aces_in: [f32; 3]) -> [f32; 3] {
        let mut aces = aces_in;

        // --- Glow module ---
        let saturation = rgb_2_saturation(aces);
        let yc_in = rgb_2_yc(aces);
        let s = sigmoid_shaper((saturation - 0.4) / 0.2);
        let added_glow = 1.0 + glow_fwd(yc_in, RRT_GLOW_GAIN * s, RRT_GLOW_MID);
        for c in aces.iter_mut() {
            *c *= added_glow;
        }

        // --- Red modifier ---
        let hue = rgb_2_hue(aces);
        let centered_hue = center_hue(hue, 0.0);
        let hue_weight = cubic_basis_shaper(centered_hue, RRT_RED_WIDTH);
        aces[0] += hue_weight * saturation * (RRT_RED_PIVOT - aces[0]) * (1.0 - RRT_RED_SCALE);

        // --- ACES to RGB rendering space ---
        // "avoids saturated negative colors from becoming positive in the matrix"
        for c in aces.iter_mut() {
            *c = c.max(0.0);
        }
        let mut rgb_pre = self.ap0_to_ap1.transform(aces);
        for c in rgb_pre.iter_mut() {
            *c = c.clamp(0.0, HALF_MAX);
        }

        // --- Global desaturation ---
        rgb_pre = sat_adjust(rgb_pre, RRT_SAT_FACTOR, self.ap1_luma);

        // --- Tonescale independently per channel, then back to OCES (AP0) ---
        let rgb_post = [
            self.c5.eval(rgb_pre[0]),
            self.c5.eval(rgb_pre[1]),
            self.c5.eval(rgb_pre[2]),
        ];
        self.ap1_to_ap0.transform(rgb_post)
    }

    /// The sRGB ODT front end: OCES (AP0) in, display-referred linear AP1 out.
    ///
    /// Everything up to (but not including) the official ODT's output matrix, clamp and
    /// inverse EOTF, which Little CMS performs against the real display profile.
    pub fn odt_front(&self, oces: [f32; 3]) -> [f32; 3] {
        // OCES to RGB rendering space
        let rgb_pre = self.ap0_to_ap1.transform(oces);

        // Tonescale independently per channel
        let rgb_post = [
            self.c9.eval(rgb_pre[0]),
            self.c9.eval(rgb_pre[1]),
            self.c9.eval(rgb_pre[2]),
        ];

        // Scale luminance to linear code value
        let linear_cv = [
            (rgb_post[0] - self.cinema_black) * self.inv_cinema_range,
            (rgb_post[1] - self.cinema_black) * self.inv_cinema_range,
            (rgb_post[2] - self.cinema_black) * self.inv_cinema_range,
        ];

        // Dim-surround gamma, then luminance-difference desaturation
        let dimmed = self.dark_surround_to_dim_surround(linear_cv);
        sat_adjust(dimmed, ODT_SAT_FACTOR, self.ap1_luma)
    }

    /// The composed transform Latent renders with: scene-linear ACEScg (AP1) in,
    /// display-referred linear AP1 out (unclamped; the caller clamps and counts).
    #[inline]
    pub fn scene_ap1_to_display_ap1(&self, px: [f32; 3]) -> [f32; 3] {
        let aces = self.ap1_to_ap0.transform(px);
        self.odt_front(self.rrt(aces))
    }

    /// CTL `darkSurround_to_dimSurround`: `Y^0.9811` in xyY, which preserves chromaticity.
    fn dark_surround_to_dim_surround(&self, linear_cv: [f32; 3]) -> [f32; 3] {
        let xyz = self.ap1_to_xyz.transform(linear_cv);
        let mut divisor = xyz[0] + xyz[1] + xyz[2];
        if divisor == 0.0 {
            divisor = 1e-10;
        }
        let x = xyz[0] / divisor;
        let y = xyz[1] / divisor;
        let mut big_y = xyz[1].max(0.0);
        big_y = big_y.powf(DIM_SURROUND_GAMMA);
        let y_guarded = y.max(1e-10);
        let xyz_out = [
            x * big_y / y_guarded,
            big_y,
            (1.0 - x - y) * big_y / y_guarded,
        ];
        self.xyz_to_ap1.transform(xyz_out)
    }
}

/// CTL `rgb_2_saturation` (ACESlib.Transform_Common).
fn rgb_2_saturation(rgb: [f32; 3]) -> f32 {
    let max = rgb[0].max(rgb[1]).max(rgb[2]);
    let min = rgb[0].min(rgb[1]).min(rgb[2]);
    (max.max(TINY) - min.max(TINY)) / max.max(1e-2)
}

/// CTL `rgb_2_yc`: the luminance proxy `~Y + K·chroma` the glow module keys on.
fn rgb_2_yc(rgb: [f32; 3]) -> f32 {
    let [r, g, b] = rgb;
    let chroma = (b * (b - g) + g * (g - r) + r * (r - b)).max(0.0).sqrt();
    (b + g + r + 1.75 * chroma) / 3.0
}

/// CTL `rgb_2_hue`: geometric hue angle in degrees, NaN for exactly-neutral triplets
/// (the CTL documents the same NaN, and `cubic_basis_shaper` maps it to weight 0).
fn rgb_2_hue(rgb: [f32; 3]) -> f32 {
    let [r, g, b] = rgb;
    if r == g && g == b {
        return f32::NAN;
    }
    let mut hue = (180.0 / std::f32::consts::PI)
        * (3f32.sqrt() * (g - b)).atan2(2.0 * r - g - b);
    if hue < 0.0 {
        hue += 360.0;
    }
    hue
}

/// CTL `sigmoid_shaper`: a 0..1 sigmoid spanning input −2..+2.
fn sigmoid_shaper(x: f32) -> f32 {
    let t = (1.0 - (x / 2.0).abs()).max(0.0);
    let y = 1.0 + sign(x) * (1.0 - t * t);
    y / 2.0
}

/// CTL's integer signum (0 at exactly zero).
fn sign(x: f32) -> f32 {
    if x < 0.0 {
        -1.0
    } else if x > 0.0 {
        1.0
    } else {
        0.0
    }
}

/// CTL `glow_fwd` (ACESlib.RRT_Common): lifts dark, saturated regions.
fn glow_fwd(yc_in: f32, glow_gain_in: f32, glow_mid: f32) -> f32 {
    if yc_in <= 2.0 / 3.0 * glow_mid {
        glow_gain_in
    } else if yc_in >= 2.0 * glow_mid {
        0.0
    } else {
        glow_gain_in * (glow_mid / yc_in - 0.5)
    }
}

/// CTL `cubic_basis_shaper`: a uniform cubic B-spline bump of full width `w` degrees,
/// scaled to peak at 1.0. NaN and out-of-range inputs give 0, as in the CTL.
fn cubic_basis_shaper(x: f32, w: f32) -> f32 {
    const M: [[f32; 4]; 4] = [
        [-1.0 / 6.0, 3.0 / 6.0, -3.0 / 6.0, 1.0 / 6.0],
        [3.0 / 6.0, -6.0 / 6.0, 3.0 / 6.0, 0.0],
        [-3.0 / 6.0, 0.0, 3.0 / 6.0, 0.0],
        [1.0 / 6.0, 4.0 / 6.0, 1.0 / 6.0, 0.0],
    ];
    let half_w = w / 2.0;
    // NaN fails both comparisons, so a neutral pixel's undefined hue yields weight 0.
    if !(x > -half_w && x < half_w) {
        return 0.0;
    }
    let knot_coord = (x + half_w) * 4.0 / w;
    let j = knot_coord as i32;
    let t = knot_coord - j as f32;
    let col = match j {
        3 => 0,
        2 => 1,
        1 => 2,
        0 => 3,
        _ => return 0.0,
    };
    let y = t * t * t * M[0][col] + t * t * M[1][col] + t * M[2][col] + M[3][col];
    y * 3.0 / 2.0
}

/// CTL `center_hue`: wrap `hue - centerH` into (−180, 180].
fn center_hue(hue: f32, center_h: f32) -> f32 {
    let mut h = hue - center_h;
    if h < -180.0 {
        h += 360.0;
    } else if h > 180.0 {
        h -= 360.0;
    }
    h
}

/// CTL `calc_sat_adjust_matrix(sat, rgb2Y)` applied to a pixel:
/// `out = sat·v + (1−sat)·luminance(v)`.
#[inline]
fn sat_adjust(v: [f32; 3], sat: f32, rgb2y: [f32; 3]) -> [f32; 3] {
    let lum = rgb2y[0] * v[0] + rgb2y[1] * v[1] + rgb2y[2] * v[2];
    [
        sat * v[0] + (1.0 - sat) * lum,
        sat * v[1] + (1.0 - sat) * lum,
        sat * v[2] + (1.0 - sat) * lum,
    ]
}

/// `segmented_spline_c5_fwd` against the shared RRT parameter table.
pub fn segmented_spline_c5_fwd(x: f32) -> f32 {
    AcesRrtOdt::shared().spline_c5(x)
}

/// `segmented_spline_c9_fwd` against the shared 48-nit ODT parameter table.
pub fn segmented_spline_c9_fwd(x: f32) -> f32 {
    AcesRrtOdt::shared().spline_c9(x)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reference vectors produced by an independent pure-Python f32 transcription of
    /// the same CTL sources (see the module docs). Each entry:
    /// `(name, scene-linear AP1 in, OCES after the RRT, display-referred AP1 out)`.
    type RefVector = (&'static str, [f32; 3], [f32; 3], [f32; 3]);
    const CROSS_CHECK_VECTORS: &[RefVector] = &[
        ("grey_0.001", [1.000000047e-03, 1.000000047e-03, 1.000000047e-03], [1.186253503e-03, 1.186253503e-03, 1.186253503e-03], [0.000000000e+00, 0.000000000e+00, 0.000000000e+00]),
        ("grey_0.01", [9.999999776e-03, 9.999999776e-03, 9.999999776e-03], [4.145975038e-02, 4.145975038e-02, 4.145975411e-02], [9.933457477e-04, 9.933456313e-04, 9.933457477e-04]),
        ("grey_0.18", [1.800000072e-01, 1.800000072e-01, 1.800000072e-01], [4.799999237e+00, 4.799999237e+00, 4.799999714e+00], [1.040634960e-01, 1.040634960e-01, 1.040635109e-01]),
        ("grey_0.5", [5.000000000e-01, 5.000000000e-01, 5.000000000e-01], [2.149748039e+01, 2.149748039e+01, 2.149748039e+01], [3.764464855e-01, 3.764464259e-01, 3.764464557e-01]),
        ("grey_0.9", [8.999999762e-01, 8.999999762e-01, 8.999999762e-01], [4.719041824e+01, 4.719040680e+01, 4.719042587e+01], [5.916205645e-01, 5.916206241e-01, 5.916205645e-01]),
        ("grey_1.0", [1.000000000e+00, 1.000000000e+00, 1.000000000e+00], [5.401344299e+01, 5.401344299e+01, 5.401344681e+01], [6.243163943e-01, 6.243163347e-01, 6.243163347e-01]),
        ("grey_2.0", [2.000000000e+00, 2.000000000e+00, 2.000000000e+00], [1.255844421e+02, 1.255844345e+02, 1.255844498e+02], [7.948092222e-01, 7.948095202e-01, 7.948094606e-01]),
        ("grey_10", [1.000000000e+01, 1.000000000e+01, 1.000000000e+01], [6.605065918e+02, 6.605065918e+02, 6.605065918e+02], [9.787049294e-01, 9.787047505e-01, 9.787049890e-01]),
        ("grey_100", [1.000000000e+02, 1.000000000e+02, 1.000000000e+02], [3.387007080e+03, 3.387007080e+03, 3.387007568e+03], [1.048825622e+00, 1.048825741e+00, 1.048825741e+00]),
        ("ap1_red", [1.000000000e+00, 0.000000000e+00, 0.000000000e+00], [2.837321472e+01, 1.924768806e+00, -1.541159302e-01], [5.391585231e-01, 1.311443187e-02, 1.236898266e-02]),
        ("ap1_green", [0.000000000e+00, 1.000000000e+00, 0.000000000e+00], [7.665971279e+00, 4.569537735e+01, 4.380080700e-01], [3.404931724e-02, 6.107661724e-01, 3.404932469e-02]),
        ("ap1_blue", [0.000000000e+00, 0.000000000e+00, 1.000000000e+00], [8.428458214e+00, 4.915061474e+00, 5.149486923e+01], [2.433947055e-03, 2.433916554e-03, 6.044222713e-01]),
        ("ap1_yellow", [1.000000000e+00, 1.000000000e+00, 0.000000000e+00], [4.508834457e+01, 4.875017166e+01, 3.405317068e-01], [6.218788028e-01, 6.219456196e-01, 4.964850098e-02]),
        ("ap1_cyan", [0.000000000e+00, 1.000000000e+00, 1.000000000e+00], [1.639973068e+01, 5.089066696e+01, 5.355812454e+01], [3.697853535e-02, 6.128823757e-01, 6.128823757e-01]),
        ("ap1_magenta", [1.000000000e+00, 0.000000000e+00, 1.000000000e+00], [4.483390045e+01, 7.376338005e+00, 5.195317841e+01], [5.994784236e-01, 1.573886164e-02, 5.994782448e-01]),
        ("over_blue", [0.000000000e+00, 0.000000000e+00, 2.000000000e+00], [1.968309784e+01, 1.147903252e+01, 1.202466431e+02], [3.291785484e-03, 3.291727509e-03, 7.768952250e-01]),
        ("hot_red", [2.000000000e+00, 1.000000015e-01, 5.000000075e-02], [6.852088165e+01, 7.092961311e+00, 4.913445711e-01], [7.312951684e-01, 7.822594792e-02, 3.823489696e-02]),
        ("skin", [4.499999881e-01, 2.500000000e-01, 1.800000072e-01], [1.354023838e+01, 8.159057617e+00, 4.931017876e+00], [3.058407307e-01, 1.715589017e-01, 1.135212183e-01]),
        ("sky", [1.500000060e-01, 2.500000000e-01, 6.000000238e-01], [8.098294258e+00, 9.512406349e+00, 2.675882339e+01], [8.612083644e-02, 1.660690606e-01, 4.258179367e-01]),
        ("negative_r", [-5.000000075e-02, 3.000000119e-01, 3.000000119e-01], [3.131863594e+00, 9.753045082e+00, 1.026511288e+01], [1.136570796e-02, 2.058174461e-01, 2.058174312e-01]),
        ("tiny", [9.999999975e-07, 1.999999995e-06, 4.999999987e-07], [1.597273076e-04, 1.597273076e-04, 1.597273076e-04], [0.000000000e+00, 0.000000000e+00, 0.000000000e+00]),
        ("rand_00", [3.741981387e-01, 1.803619385e+00, 3.465435505e-01], [2.934019279e+01, 9.666437531e+01, 1.532243729e+01], [3.256158829e-01, 7.646579742e-01, 3.051050603e-01]),
        ("rand_01", [6.307806373e-01, 1.635618091e+00, -1.075614709e-02], [3.549135208e+01, 8.570051575e+01, 8.678349257e-01], [4.886043966e-01, 7.462689877e-01, 5.744580925e-02]),
        ("rand_02", [1.090811610e+00, 4.101919532e-01, 1.730679393e+00], [6.034852600e+01, 2.698030472e+01, 1.027967377e+02], [6.352015734e-01, 3.201730549e-01, 7.453263402e-01]),
        ("rand_03", [1.417048812e+00, -2.941387519e-02, 1.991083175e-01], [4.606029129e+01, 3.517096758e+00, 5.439586639e+00], [6.487362385e-01, 1.493390370e-02, 1.286215484e-01]),
        ("rand_04", [9.652392268e-01, 1.974040031e+00, 1.845677614e+00], [7.324230194e+01, 1.189116898e+02, 1.142665863e+02], [6.291379929e-01, 7.887816429e-01, 7.766169906e-01]),
        ("rand_05", [9.861221910e-01, 1.922271967e+00, 1.982949495e+00], [7.520368195e+01, 1.167138290e+02, 1.237919617e+02], [6.345511675e-01, 7.838757634e-01, 7.894426584e-01]),
        ("rand_06", [1.671976566e+00, -1.797961146e-01, 1.116934299e+00], [7.789131165e+01, 1.027311039e+01, 5.998098373e+01], [7.312998176e-01, 2.011438087e-02, 6.338642836e-01]),
        ("rand_07", [1.599342227e+00, 1.320095181e+00, 1.584274292e+00], [9.305637360e+01, 7.930144501e+01, 9.480962372e+01], [7.465078235e-01, 7.044100761e-01, 7.445805669e-01]),
        ("rand_08", [3.592503071e-01, 5.077466369e-01, 1.981311083e+00], [3.242976761e+01, 3.104759216e+01, 1.202310333e+02], [2.750556171e-01, 3.830063343e-01, 7.689263821e-01]),
        ("rand_09", [5.037365556e-01, 1.971284628e+00, 2.618350461e-02], [3.412263489e+01, 1.061130829e+02, 1.801232815e+00], [4.209999740e-01, 7.828032374e-01, 7.360046357e-02]),
        ("rand_10", [3.826923370e-01, 1.274345517e+00, 9.556860328e-01], [2.981521988e+01, 6.790181732e+01, 5.141595840e+01], [3.196626604e-01, 6.859757900e-01, 6.096724272e-01]),
        ("rand_11", [1.878468275e+00, -1.672388241e-02, 6.437871456e-01], [7.474130249e+01, 7.471737385e+00, 2.941173172e+01], [7.358892560e-01, 1.937450096e-02, 4.589713812e-01]),
    ];

    /// Tolerance against the Python CTL transcription: both compute in f32 but do not
    /// round at identical points, so allow a few ulps of accumulated drift. A real
    /// transcription error (wrong coefficient, wrong branch, wrong matrix) moves values
    /// by orders of magnitude more.
    fn assert_close(got: f32, want: f32, what: &str) {
        let tol = 1e-4 + 1e-5 * want.abs();
        assert!(
            (got - want).abs() <= tol,
            "{what}: got {got}, reference {want} (tolerance {tol})"
        );
    }

    #[test]
    fn rust_port_matches_the_python_ctl_transcription() {
        let aces = AcesRrtOdt::new();
        for (name, input, oces_ref, display_ref) in CROSS_CHECK_VECTORS {
            let oces = aces.rrt(aces.ap1_to_ap0.transform(*input));
            for i in 0..3 {
                assert_close(oces[i], oces_ref[i], &format!("{name} OCES[{i}]"));
            }
            let display = aces.scene_ap1_to_display_ap1(*input);
            for i in 0..3 {
                assert_close(display[i], display_ref[i], &format!("{name} display[{i}]"));
            }
        }
    }

    /// The CTL parameter tables define the spline knot points; hitting them is ground
    /// truth independent of any transcription: midPoint maps 0.18 → 4.8 nits, and the
    /// ODT's maxPoint maps to CINEMA_WHITE.
    #[test]
    fn splines_hit_their_published_knot_points() {
        let aces = AcesRrtOdt::shared();
        assert_close(segmented_spline_c5_fwd(0.18), 4.8, "c5(0.18)");
        assert_close(segmented_spline_c5_fwd(0.18 * 2f32.powi(18)), 10000.0, "c5(max)");
        assert_close(segmented_spline_c9_fwd(4.8), 4.8, "c9(mid)");
        // c9's maxPoint.x is *defined* as c5(0.18 · 2^6.5); at that knot the ODT
        // tonescale reaches CINEMA_WHITE = 48 nits.
        let max_x = 10f32.powf(aces.c9.log_max_x);
        assert_close(segmented_spline_c9_fwd(max_x), 48.0, "c9(max)");
    }

    #[test]
    fn splines_are_monotonic() {
        for name in ["c5", "c9"] {
            let f = if name == "c5" {
                segmented_spline_c5_fwd
            } else {
                segmented_spline_c9_fwd
            };
            let mut prev = -f32::INFINITY;
            // Sweep 18 orders of magnitude of scene light.
            let mut e = -16.0f32;
            while e <= 6.0 {
                let x = 10f32.powf(e);
                let y = f(x);
                assert!(
                    y >= prev,
                    "{name} not monotonic at 1e{e}: {y} < {prev}"
                );
                prev = y;
                e += 0.01;
            }
        }
    }

    /// The published AP0 ↔ AP1 matrices (column-vector convention), as published with
    /// the ACES documentation. Deriving them from the primaries and comparing is what
    /// catches a wrong AP0 blue primary (y = −0.0770, per SMPTE ST 2065-1).
    #[test]
    fn ap0_ap1_matrices_match_the_published_values() {
        let t = AcesRrtOdt::new();
        // AP0 -> AP1, published:
        let ap0_to_ap1_pub = [
            [1.4514393161f32, -0.23651074689, -0.21492856926],
            [-0.07655377339, 1.17622969983, -0.09967592644],
            [0.00831614844, -0.00603244979, 0.99771630135],
        ];
        // AP1 -> AP0, published:
        let ap1_to_ap0_pub = [
            [0.6954522414f32, 0.1406787208, 0.1638690379],
            [0.0447945638, 0.8596711185, 0.0955343177],
            [-0.0055258826, 0.0040252103, 1.0015006723],
        ];
        let got01 = columns_of(t.ap0_to_ap1);
        let got10 = columns_of(t.ap1_to_ap0);
        for i in 0..3 {
            for j in 0..3 {
                assert!(
                    (got01[i][j] - ap0_to_ap1_pub[i][j]).abs() < 2e-6,
                    "AP0→AP1 [{i}][{j}]: {} vs {}",
                    got01[i][j],
                    ap0_to_ap1_pub[i][j]
                );
                assert!(
                    (got10[i][j] - ap1_to_ap0_pub[i][j]).abs() < 2e-6,
                    "AP1→AP0 [{i}][{j}]: {} vs {}",
                    got10[i][j],
                    ap1_to_ap0_pub[i][j]
                );
            }
        }
    }

    /// Read a `Mat3f` back as rows by transforming the basis vectors (its columns).
    fn columns_of(m: Mat3f) -> [[f32; 3]; 3] {
        let mut out = [[0f32; 3]; 3];
        for j in 0..3 {
            let mut e = [0f32; 3];
            e[j] = 1.0;
            let col = m.transform(e);
            for i in 0..3 {
                out[i][j] = col[i];
            }
        }
        out
    }

    #[test]
    fn ap1_ap0_round_trip_is_the_identity() {
        let t = AcesRrtOdt::new();
        for v in [[0.42f32, 0.17, 0.63], [1.0, 0.5, 0.25], [0.0, 1.0, 1.0]] {
            let rt = t.ap0_to_ap1.transform(t.ap1_to_ap0.transform(v));
            for i in 0..3 {
                assert!(
                    (rt[i] - v[i]).abs() < 1e-5,
                    "round trip moved {v:?} to {rt:?}"
                );
            }
        }
    }

    #[test]
    fn neutrals_stay_neutral_through_the_whole_transform() {
        let t = AcesRrtOdt::new();
        for g in [0.001f32, 0.01, 0.18, 0.5, 1.0, 4.0] {
            let out = t.scene_ap1_to_display_ap1([g, g, g]);
            let spread = (out[0] - out[1]).abs().max((out[1] - out[2]).abs());
            assert!(
                spread < 2e-6,
                "neutral {g} became {out:?}; spread {spread} is a colour cast"
            );
        }
    }

    /// The ACES design point: scene 0.18 lands at ~10.4% display luminance, darker
    /// than a colorimetric transform (18%). This is the RRT's mid-grey, not a bug, and
    /// the exposure control is how a photographer moves it. Pinned so any drift in the
    /// port shows up as a changed anchor rather than a subtle look change.
    #[test]
    fn middle_grey_lands_on_the_aces_design_point() {
        let out = AcesRrtOdt::shared().scene_ap1_to_display_ap1([0.18, 0.18, 0.18]);
        assert!(
            (out[0] - 0.10406).abs() < 1e-3,
            "0.18 grey mapped to {}, expected ~0.10406 display-linear",
            out[0]
        );
        // Diffuse white (scene 1.0 at the reference white) lands at ~62%, leaving
        // highlight headroom above it — also by design.
        let white = AcesRrtOdt::shared().scene_ap1_to_display_ap1([1.0, 1.0, 1.0]);
        assert!(
            (white[0] - 0.62432).abs() < 1e-3,
            "scene 1.0 mapped to {}, expected ~0.62432",
            white[0]
        );
    }

    #[test]
    fn the_glow_module_only_lifts_dark_saturated_pixels() {
        // YC above 2*mid (0.16) gets no glow at all.
        assert_eq!(glow_fwd(0.2, 0.05, RRT_GLOW_MID), 0.0);
        // Deep dark gets the full gain.
        assert_eq!(glow_fwd(0.01, 0.05, RRT_GLOW_MID), 0.05);
        // In between it falls off continuously to zero at 2*mid.
        let mid = glow_fwd(0.08, 0.05, RRT_GLOW_MID);
        assert!(mid > 0.0 && mid < 0.05, "mid glow was {mid}");
        assert!(glow_fwd(0.159, 0.05, RRT_GLOW_MID) < mid);
    }

    #[test]
    fn the_red_modifier_hue_window_peaks_at_red_and_closes_outside_it() {
        // Hue 0 is red: the cubic basis shaper peaks at 1.
        assert!((cubic_basis_shaper(0.0, RRT_RED_WIDTH) - 1.0).abs() < 1e-6);
        // ±67.5° are the window edges: weight 0 there and beyond.
        assert_eq!(cubic_basis_shaper(67.5, RRT_RED_WIDTH), 0.0);
        assert_eq!(cubic_basis_shaper(-67.5, RRT_RED_WIDTH), 0.0);
        assert_eq!(cubic_basis_shaper(120.0, RRT_RED_WIDTH), 0.0);
        // A neutral pixel's NaN hue must produce zero weight, never NaN.
        let nan_weight = cubic_basis_shaper(f32::NAN, RRT_RED_WIDTH);
        assert_eq!(nan_weight, 0.0);
    }

    #[test]
    fn helpers_match_the_ctl_definitions() {
        // rgb_2_saturation: normalised so a neutral is 0 and a pure primary is ~1.
        assert_eq!(rgb_2_saturation([0.5, 0.5, 0.5]), 0.0);
        assert!((rgb_2_saturation([1.0, 0.0, 0.0]) - 1.0).abs() < 1e-6);
        // Denominator floor: tiny values must not blow the ratio up past 1.
        assert!(rgb_2_saturation([1e-4, 0.0, 0.0]) <= 1.0);
        // rgb_2_yc: normalised so (1,1,1) gives 1.
        assert!((rgb_2_yc([1.0, 1.0, 1.0]) - 1.0).abs() < 1e-6);
        // rgb_2_hue: pure red is 0, green 120, blue 240; a neutral is NaN.
        assert!((rgb_2_hue([1.0, 0.0, 0.0]) - 0.0).abs() < 1e-3);
        assert!((rgb_2_hue([0.0, 1.0, 0.0]) - 120.0).abs() < 1e-3);
        assert!((rgb_2_hue([0.0, 0.0, 1.0]) - 240.0).abs() < 1e-3);
        assert!(rgb_2_hue([0.2, 0.2, 0.2]).is_nan());
        // sigmoid_shaper spans 0..1 and is 0.5 at the centre.
        assert!((sigmoid_shaper(0.0) - 0.5).abs() < 1e-6);
        assert!(sigmoid_shaper(2.0) > 0.99);
        assert!(sigmoid_shaper(-2.0) < 0.01);
    }

    #[test]
    fn deep_shadows_and_black_stay_at_or_below_zero_before_the_clamp() {
        let t = AcesRrtOdt::shared();
        assert_eq!(t.scene_ap1_to_display_ap1([0.0, 0.0, 0.0]), [0.0, 0.0, 0.0]);
        // The RRT toe drives values below the cinema black point slightly negative;
        // the caller's clamp owns turning that into display black.
        let toe = t.scene_ap1_to_display_ap1([0.001, 0.001, 0.001]);
        assert!(toe[0] <= 1e-6, "deep shadow lifted to {toe:?}");
    }

    #[test]
    fn extreme_scene_light_rolls_off_to_just_above_display_white() {
        let t = AcesRrtOdt::shared();
        let out = t.scene_ap1_to_display_ap1([1000.0, 1000.0, 1000.0]);
        // The c9 high linear extension has slope 0.04, so even 1000x white cannot run
        // away: it lands barely above 1.0 and the caller's clamp handles the rest.
        assert!(
            out[0] > 1.0 && out[0] < 1.3,
            "1000x white rolled off to {}",
            out[0]
        );
    }
}
