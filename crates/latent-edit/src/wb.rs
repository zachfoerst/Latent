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
//! The as-shot illuminant's absolute temperature is not yet known to Latent (the decoder
//! shim does not expose the camera's WB multipliers), so the locus position is computed
//! around a nominal 5500 K reference. The effect of a given slider value is therefore
//! well defined and identical on every platform, but the UI must not label it in Kelvin.
//! See docs/decisions/0005-edit-params-v1.md.

use latent_color::{acescg_to_xyz, bradford_cat, xyz_to_acescg, Mat3, Mat3f, ACES_D60_XYZ};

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

    #[test]
    fn planckian_locus_matches_known_points() {
        // D65-ish CCT 6504 K: u≈0.1978, v≈0.3122 on the locus (Δuv of D65 itself is +0.003).
        let (u, v) = planckian_uv(6504.0);
        assert!((u - 0.1986).abs() < 0.002 && (v - 0.3093).abs() < 0.002, "{u} {v}");
    }
}
