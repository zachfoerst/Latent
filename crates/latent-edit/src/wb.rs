//! White balance for `latent-edit/v1`: temperature / tint as a chromatic adaptation in
//! the working space, relative to the as-shot balance.
//!
//! The decoder has already applied the camera's recorded white balance, so the as-shot
//! illuminant sits at the working-space white (ACES D60). Moving the temperature slider
//! says "the light was actually a different colour": the assumed illuminant moves along
//! the Planckian locus by `temperature` mireds (bluer for positive values), tint moves it
//! perpendicular to the locus, and a Bradford adaptation maps that illuminant back to
//! white. Positive temperature therefore renders warmer and positive tint more magenta,
//! the photographic convention.
//!
//! The locus position is always computed around a nominal 5500 K reference, so the effect
//! of a given slider value is well defined and identical on every platform, whether or not
//! that platform knows the as-shot temperature. Kelvin is a **label only**: on the Mac the
//! decoder exposes the camera's WB multipliers (`cam_mul`), [`as_shot_kelvin`] estimates
//! the as-shot correlated colour temperature from them, and [`kelvin_label`] shows "as-shot
//! K moved by the slider's mireds". The parameter and the pixels never depend on it, so a
//! phone without the measurement renders the same document identically.
//! See docs/decisions/0005-edit-params-v1.md.

use latent_color::{acescg_to_xyz, bradford_cat, xyz_to_acescg, Mat3, Mat3f, ACES_D60_XYZ};

/// Widest Δuv from the Planckian locus for which [`as_shot_kelvin`] still reports a
/// temperature. Beyond it (strongly green or magenta light: fluorescent, mixed, LED) a CCT
/// would be a misleading number, so the UI falls back to the relative label.
pub const MAX_KELVIN_DUV: f64 = 0.02;

/// Nominal as-shot reference temperature, Kelvin.
pub const REFERENCE_K: f64 = 5500.0;
/// Mireds per temperature slider unit.
pub const MIRED_PER_UNIT: f64 = 1.0;
/// CIE 1960 Δuv per tint slider unit.
pub const DUV_PER_UNIT: f64 = 0.0002;

/// Planckian locus in CIE 1960 (u, v), Krystek's rational approximation (1000-15000 K).
pub fn planckian_uv(t: f64) -> (f64, f64) {
    let t = t.clamp(1000.0, 15000.0);
    let u = (0.860117757 + 1.54118254e-4 * t + 1.28641212e-7 * t * t)
        / (1.0 + 8.42420235e-4 * t + 7.08145163e-7 * t * t);
    let v = (0.317398726 + 4.22806245e-5 * t + 4.20481691e-8 * t * t)
        / (1.0 - 2.89741816e-5 * t + 1.61456053e-7 * t * t);
    (u, v)
}

fn uv_to_xyz(u: f64, v: f64) -> [f64; 3] {
    let d = 2.0 * u - 8.0 * v + 4.0;
    let x = 3.0 * u / d;
    let y = 2.0 * v / d;
    [x / y, 1.0, (1.0 - x - y) / y]
}

/// The illuminant (XYZ, Y = 1) assumed for the given slider values, in absolute terms
/// relative to the nominal reference.
fn assumed_illuminant(temperature: f64, tint: f64) -> [f64; 3] {
    let mired = 1.0e6 / REFERENCE_K - temperature * MIRED_PER_UNIT;
    let t = 1.0e6 / mired.max(1.0e6 / 15000.0);
    let (u, v) = planckian_uv(t);
    // Unit normal to the locus pointing towards green (+v side).
    let (u1, v1) = planckian_uv(t + 1.0);
    let (du, dv) = (u1 - u, v1 - v);
    let len = (du * du + dv * dv).sqrt().max(1e-12);
    let (mut nu, mut nv) = (-dv / len, du / len);
    if nv < 0.0 {
        nu = -nu;
        nv = -nv;
    }
    // Positive tint = image more magenta = assume a greener illuminant.
    let duv = tint * DUV_PER_UNIT;
    uv_to_xyz(u + nu * duv, v + nv * duv)
}

/// Estimate the as-shot illuminant's correlated colour temperature from the camera's
/// recorded WB multipliers (LibRaw `color.cam_mul`) and its XYZ→camera matrix (LibRaw
/// `color.cam_xyz`, the Adobe/DNG ColorMatrix convention: rows are camera channels).
///
/// The multipliers are the gains that make the as-shot illuminant neutral, so that
/// illuminant's camera RGB is proportional to their reciprocals; the inverse of the
/// XYZ→camera matrix takes it to XYZ, and the CCT is the nearest point on the Planckian
/// locus in CIE 1960 uv. Returns `None` when the inputs are missing or degenerate, or when
/// the illuminant lies more than [`MAX_KELVIN_DUV`] off the locus. The callers then show
/// the relative (mired) label, which is always correct.
pub fn as_shot_kelvin(cam_mul: &[f32; 4], cam_xyz: &[[f32; 3]; 4]) -> Option<f64> {
    let mul = [f64::from(cam_mul[0]), f64::from(cam_mul[1]), f64::from(cam_mul[2])];
    if !mul.iter().all(|m| m.is_finite() && *m > 0.0) {
        return None;
    }
    let row = |i: usize| [f64::from(cam_xyz[i][0]), f64::from(cam_xyz[i][1]), f64::from(cam_xyz[i][2])];
    let xyz_to_cam = Mat3::from_rows(row(0), row(1), row(2));
    let cam_to_xyz = xyz_to_cam.inverse()?;
    let xyz = cam_to_xyz.transform([1.0 / mul[0], 1.0 / mul[1], 1.0 / mul[2]]);
    if !xyz.iter().all(|v| v.is_finite()) || xyz[1] <= 0.0 {
        return None;
    }
    let denom = xyz[0] + 15.0 * xyz[1] + 3.0 * xyz[2];
    if denom <= 0.0 {
        return None;
    }
    let (u, v) = (4.0 * xyz[0] / denom, 6.0 * xyz[1] / denom);
    let dist2 = |t: f64| {
        let (pu, pv) = planckian_uv(t);
        (pu - u).powi(2) + (pv - v).powi(2)
    };
    // Search in mireds, where the locus is close to uniformly spaced: a ternary search on
    // the (unimodal) distance, 1000..15000 K.
    let (mut lo, mut hi) = (1.0e6 / 15000.0, 1.0e6 / 1000.0);
    for _ in 0..100 {
        let m1 = lo + (hi - lo) / 3.0;
        let m2 = hi - (hi - lo) / 3.0;
        if dist2(1.0e6 / m1) < dist2(1.0e6 / m2) {
            hi = m2;
        } else {
            lo = m1;
        }
    }
    let t = 1.0e6 / ((lo + hi) / 2.0);
    if dist2(t).sqrt() > MAX_KELVIN_DUV || !(1000.5..=14999.5).contains(&t) {
        return None;
    }
    Some(t)
}

/// The Kelvin value a UI shows for a temperature slider at `temperature` when the as-shot
/// balance is `as_shot_k`: the as-shot temperature moved by the slider's mireds in the
/// same direction as the assumed illuminant. Raising the slider renders warmer and raises
/// the number, the photographic convention. Display only; see the module docs.
pub fn kelvin_label(as_shot_k: f64, temperature: f64) -> f64 {
    let mired = (1.0e6 / as_shot_k - temperature * MIRED_PER_UNIT).max(1.0e6 / 50000.0);
    1.0e6 / mired
}

/// The 3x3 working-space (ACEScg) white-balance matrix for the given slider values.
/// Identity (to f64 precision) at (0, 0).
pub fn wb_matrix(temperature: f32, tint: f32) -> Mat3 {
    let reference = assumed_illuminant(0.0, 0.0);
    let target = assumed_illuminant(temperature as f64, tint as f64);
    // Where the assumed illuminant lands in the as-shot-balanced data.
    let to_balanced = bradford_cat(reference, ACES_D60_XYZ).expect("valid whites");
    let src = to_balanced.transform(target);
    let adapt = bradford_cat(src, ACES_D60_XYZ).unwrap_or_else(Mat3::identity);
    xyz_to_acescg().mul(&adapt).mul(&acescg_to_xyz())
}

/// f32 form of [`wb_matrix`].
pub fn wb_matrix_f32(temperature: f32, tint: f32) -> Mat3f {
    wb_matrix(temperature, tint).to_f32()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neutral_is_identity() {
        let m = wb_matrix(0.0, 0.0);
        for i in 0..3 {
            for j in 0..3 {
                let e = if i == j { 1.0 } else { 0.0 };
                assert!((m.row(i)[j] - e).abs() < 1e-9, "{:?}", m);
            }
        }
    }

    #[test]
    fn positive_temperature_warms_and_positive_tint_adds_magenta() {
        let grey = [0.18f32, 0.18, 0.18];
        let warm = wb_matrix_f32(40.0, 0.0).transform(grey);
        assert!(warm[0] > warm[2], "warmer means more red than blue: {warm:?}");
        let cool = wb_matrix_f32(-40.0, 0.0).transform(grey);
        assert!(cool[2] > cool[0], "{cool:?}");
        let magenta = wb_matrix_f32(0.0, 40.0).transform(grey);
        assert!(magenta[1] < magenta[0] && magenta[1] < magenta[2], "{magenta:?}");
    }

    /// XYZ→camera matrix for a "camera" whose channels are linear sRGB (D65): then the
    /// multipliers that neutralise an illuminant are the reciprocals of its sRGB values.
    fn srgb_camera() -> [[f32; 3]; 4] {
        let m = latent_color::srgb_to_xyz().inverse().unwrap();
        let r = |i: usize| [m.row(i)[0] as f32, m.row(i)[1] as f32, m.row(i)[2] as f32];
        [r(0), r(1), r(2), [0.0; 3]]
    }

    fn mul_for(t: f64, cam: &[[f32; 3]; 4]) -> [f32; 4] {
        let (u, v) = planckian_uv(t);
        let xyz = uv_to_xyz(u, v);
        let row = |i: usize| [f64::from(cam[i][0]), f64::from(cam[i][1]), f64::from(cam[i][2])];
        let rgb = Mat3::from_rows(row(0), row(1), row(2)).transform(xyz);
        [(rgb[1] / rgb[0]) as f32, 1.0, (rgb[1] / rgb[2]) as f32, 0.0]
    }

    #[test]
    fn as_shot_kelvin_recovers_locus_temperatures() {
        let cam = srgb_camera();
        for t in [2850.0, 4000.0, 5500.0, 6500.0, 9000.0] {
            let k = as_shot_kelvin(&mul_for(t, &cam), &cam).expect("on the locus");
            assert!((k - t).abs() / t < 0.005, "{t} K estimated as {k}");
        }
    }

    #[test]
    fn as_shot_kelvin_refuses_missing_or_off_locus_input() {
        let cam = srgb_camera();
        assert_eq!(as_shot_kelvin(&[0.0, 1.0, 1.0, 0.0], &cam), None, "no multipliers");
        assert_eq!(as_shot_kelvin(&[2.0, 1.0, 1.5, 0.0], &[[0.0; 3]; 4]), None, "no matrix");
        // Strongly green light: neutralising it needs low green gain relative to R and B.
        assert_eq!(as_shot_kelvin(&[3.0, 1.0, 3.0, 0.0], &cam), None, "far off the locus");
    }

    #[test]
    fn kelvin_label_moves_with_the_slider_in_mireds() {
        assert!((kelvin_label(5000.0, 0.0) - 5000.0).abs() < 1e-9);
        // +50 mireds of slider = assumed illuminant 50 mireds bluer: 200 -> 150 mired.
        assert!((kelvin_label(5000.0, 50.0) - 1.0e6 / 150.0).abs() < 1e-6);
        assert!(kelvin_label(5000.0, -50.0) < 5000.0);
        assert!(kelvin_label(5000.0, 100.0).is_finite());
    }

    #[test]
    fn planckian_locus_matches_known_points() {
        // D65-ish CCT 6504 K: u≈0.1978, v≈0.3122 on the locus (Δuv of D65 itself is +0.003).
        let (u, v) = planckian_uv(6504.0);
        assert!((u - 0.1986).abs() < 0.002 && (v - 0.3093).abs() < 0.002, "{u} {v}");
    }
}
