//! Colour spaces, white points and the conversions between them.
//!
//! ## Source of truth
//!
//! Every matrix in this module is **derived** from published primaries and a white
//! point via [`rgb_to_xyz_from_primaries`](crate::matrix::rgb_to_xyz_from_primaries),
//! rather than transcribed as a table of numbers. The unit tests then assert that the
//! derived matrices agree with the published constant matrices. That ordering matters:
//! if a primary is mistyped the test fails, whereas a mistyped matrix element would
//! silently produce wrong colours.
//!
//! ## The phase-1 pipeline in colour terms
//!
//! ```text
//! LibRaw demosaic + camera matrix  ->  linear ProPhoto RGB         [16-bit]
//!        ProPhoto -> XYZ(D50)      [derived matrix; ProPhoto is a D50 space]
//!        XYZ(D50) -> XYZ(D60)      [Bradford CAT, as ACES specifies]
//!        XYZ(D60) -> ACEScg (AP1)  [derived matrix]
//!        ... working space: scene-linear AP1, unclipped ...
//!        tone map -> display-linear
//!        display-linear -> display ICC   [Little CMS]
//! ```
//!
//! ProPhoto is used as the hand-off space from LibRaw because it is the widest standard
//! RGB space LibRaw's `dcraw_process` can emit, so nothing visible is clipped before we
//! reach the working space. Its primaries are identical to ACES AP0, so the only
//! adaptation the trip needs is the D50 -> D60 white-point step.
//!
//! `crates/latent-app/tests/decoder_pipeline.rs` cross-checks this chain against
//! LibRaw's own XYZ output, so the hand-off is measured rather than assumed.

use crate::matrix::{bradford_cat, rgb_to_xyz_from_primaries, Mat3, Vec3};

/// CIE XYZ of the CIE standard illuminant D65, normalised so Y = 1.
pub const D65_XYZ: Vec3 = [0.95047, 1.0, 1.08883];

/// CIE XYZ of the white point the ACES system calls "D60", normalised so Y = 1.
///
/// This is not exactly CIE D60; it is the white point ACES itself uses, and AP0/AP1 are
/// defined relative to it. Using anything else here would shift every colour slightly.
///
/// Derived from the ACES white chromaticity (0.32168, 0.33767) as X = x/y, Y = 1,
/// Z = (1-x-y)/y, and carried at full precision: rounding these to five decimals shifts
/// the derived AP1 matrix by ~4e-6, which is enough to fail a comparison against the
/// published constants. Y **must** be 1.0: that is what makes the derived matrix equal the
/// published AP1 matrix and makes AP1's luma coefficients sum to 1. Some tables list the
/// ACES white as (0.95265, 1.00180, 1.00880); using that Y scales every colour by 1.0018
/// and breaks the luma sum, which the tests catch.
pub const ACES_D60_XYZ: Vec3 = [0.9526461, 1.0, 1.0088252];

/// CIE XYZ of standard illuminant D50, normalised so Y = 1.
///
/// Derived from the D50 chromaticity (0.3457, 0.3585) at full precision. This is
/// ProPhoto RGB's white point, and the white point ICC profiles are internally adapted
/// to.
pub const D50_XYZ: Vec3 = [0.9642957, 1.0, 0.8251046];

/// sRGB primaries in CIE xy: R, G, B.
pub const SRGB_PRIMARIES: [(f64, f64); 3] = [(0.64, 0.33), (0.30, 0.60), (0.15, 0.06)];

/// ProPhoto RGB (ROMM) primaries in CIE xy: R, G, B.
pub const PROPHOTO_PRIMARIES: [(f64, f64); 3] =
    [(0.7347, 0.2653), (0.1596, 0.8404), (0.0366, 0.0001)];

/// ACES AP1 primaries in CIE xy: R, G, B. AP1 is the primary set **ACEScg** uses.
///
/// Do not confuse these with AP0. AP0 (the ACES2065-1 primaries) is
/// `[(0.7347, 0.2653), (0.0, 1.0), (0.0001, -0.0770)]` — a much wider set used for
/// interchange, not for ACEScg. Mixing them up produces a matrix that still round-trips
/// and still maps white to white, so the error is invisible to most sanity checks and
/// shows up only as wrong colours; the test comparing against the published ACEScg
/// matrix is what catches it.
pub const AP1_PRIMARIES: [(f64, f64); 3] = [(0.713, 0.293), (0.165, 0.830), (0.128, 0.044)];

/// ACES AP0 (ACES2065-1) primaries, for the RRT's AP1 ↔ AP0 conversions and future
/// AP0 interchange work.
///
/// The blue primary is `(0.0001, -0.0770)` per SMPTE ST 2065-1 and the Academy's own
/// CTL (`ACESlib.Utilities_Color.ctl`). A widely copied variant lists `-0.0001`, which
/// is wrong: it changes the derived AP0 matrix enough to shift saturated blues. The
/// `ap0_ap1_matrices_match_the_published_values` test in [`crate::aces`] pins the
/// matrices derived from these primaries against the published constants.
pub const AP0_PRIMARIES: [(f64, f64); 3] = [(0.7347, 0.2653), (0.0, 1.0), (0.0001, -0.0770)];

fn derive(primaries: [(f64, f64); 3], white: Vec3) -> Mat3 {
    rgb_to_xyz_from_primaries(primaries, white)
        .expect("published primaries and white points are non-degenerate")
}

/// sRGB (D65) -> XYZ (D65).
pub fn srgb_to_xyz() -> Mat3 {
    derive(SRGB_PRIMARIES, D65_XYZ)
}

/// ProPhoto RGB -> XYZ (D50).
///
/// ProPhoto RGB (ROMM) is defined against D50, and that is what LibRaw's
/// `output_color = ProPhoto` emits. Check: the published ROMM -> XYZ matrix has row sums
/// (0.96430, 1.00000, 0.82510), which is D50's chromaticity (0.3457, 0.3585) — not D65's
/// (0.3127, 0.3290). Deriving the matrix from D65 instead would shift every colour.
pub fn prophoto_to_xyz() -> Mat3 {
    derive(PROPHOTO_PRIMARIES, D50_XYZ)
}

/// ACEScg (AP1, D60) -> XYZ (D60).
pub fn acescg_to_xyz() -> Mat3 {
    derive(AP1_PRIMARIES, ACES_D60_XYZ)
}

/// XYZ (D60) -> ACEScg (AP1, D60).
pub fn xyz_to_acescg() -> Mat3 {
    acescg_to_xyz()
        .inverse()
        .expect("AP1 primaries are non-degenerate")
}

/// XYZ (D50) -> ProPhoto RGB.
pub fn xyz_to_prophoto() -> Mat3 {
    prophoto_to_xyz()
        .inverse()
        .expect("ProPhoto primaries are non-degenerate")
}

/// Bradford chromatic adaptation from D50 to the ACES D60 white point.
pub fn d50_to_d60() -> Mat3 {
    bradford_cat(D50_XYZ, ACES_D60_XYZ).expect("D50 and ACES D60 are valid white points")
}

/// Bradford chromatic adaptation from the ACES D60 white point back to D50.
pub fn d60_to_d50() -> Mat3 {
    bradford_cat(ACES_D60_XYZ, D50_XYZ).expect("ACES D60 and D50 are valid white points")
}

/// Bradford chromatic adaptation from D65 to D50.
///
/// LibRaw's `output_color = XYZ` emits XYZ referenced to **D65**, while its
/// `output_color = ProPhoto` emits a **D50** space. Converting between the two decoder
/// outputs — which the cross-check in `latent-app`'s integration tests does — needs this
/// step, and forgetting it is what produced a 0.29 disagreement before it was added.
pub fn d65_to_d50() -> Mat3 {
    bradford_cat(D65_XYZ, D50_XYZ).expect("D65 and D50 are valid white points")
}

/// Bradford chromatic adaptation from D50 to D65.
pub fn d50_to_d65() -> Mat3 {
    bradford_cat(D50_XYZ, D65_XYZ).expect("D50 and D65 are valid white points")
}

/// Bradford chromatic adaptation from D65 to the ACES D60 white point.
///
/// Used when the decoder hands back XYZ rather than ProPhoto, and by the cross-check
/// test that compares LibRaw's own XYZ output against Latent's matrix chain.
pub fn d65_to_d60() -> Mat3 {
    bradford_cat(D65_XYZ, ACES_D60_XYZ).expect("D65 and ACES D60 are valid white points")
}

/// The single matrix taking linear ProPhoto RGB, as emitted by LibRaw, into the
/// scene-linear ACEScg working space.
///
/// Composing the three steps here means the per-pixel loop does one 3x3 multiply instead
/// of three, which matters on a 44 MP image and also avoids accumulating f32 rounding
/// error across stages.
///
/// The white-point adaptation step is real, not a formality: ProPhoto is D50 and ACEScg
/// is D60, so skipping the Bradford CAT would leave a visible warm/green shift on every
/// neutral in every photograph.
pub fn prophoto_to_acescg() -> Mat3 {
    xyz_to_acescg().mul(&d50_to_d60()).mul(&prophoto_to_xyz())
}

/// Luminance coefficients for ACEScg (AP1).
///
/// These are the Y row of [`acescg_to_xyz`], which is the definition of luminance in a
/// linear RGB space. Used by the exposure normalisation and by the tone curve, which
/// operates on luminance so that hue and saturation ratios survive highlight roll-off.
pub fn acescg_luma() -> [f32; 3] {
    let m = acescg_to_xyz();
    [
        m.row(1)[0] as f32,
        m.row(1)[1] as f32,
        m.row(1)[2] as f32,
    ]
}

/// Identity of the working space, recorded with every render so an image can be traced
/// back to the colour pipeline that produced it (spec section 5: "Record deterministic
/// processing versions").
pub const WORKING_SPACE_NAME: &str = "ACEScg (AP1, D60) scene-linear";

/// Version of the working-space conversion. Bump this when the matrices, the CAT or the
/// hand-off space from LibRaw change, so cached renders can be invalidated.
pub const WORKING_SPACE_VERSION: &str = "latent-working/v1";

/// sRGB opto-electronic -> display encoding (the OETF).
///
/// Phase 1 only uses this in tests, to check that a Little CMS transform to sRGB agrees
/// with the standard formula; the real display encoding is done by the ICC profile lcms2
/// builds the transform from, so that a non-sRGB display is handled correctly too.
pub fn srgb_oetf(linear: f32) -> f32 {
    let l = linear.max(0.0);
    if l <= 0.0031308 {
        l * 12.92
    } else {
        1.055 * l.powf(1.0 / 2.4) - 0.055
    }
}

/// Inverse of [`srgb_oetf`].
pub fn srgb_eotf(encoded: f32) -> f32 {
    let e = encoded.max(0.0);
    if e <= 0.04045 {
        e / 12.92
    } else {
        ((e + 0.055) / 1.055).powf(2.4)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::matrix::Mat3;

    fn assert_matrix_close(derived: Mat3, published: Mat3, tol: f64, what: &str) {
        for i in 0..3 {
            for j in 0..3 {
                let (d, p) = (derived.row(i)[j], published.row(i)[j]);
                assert!(
                    (d - p).abs() <= tol,
                    "{what} [{i}][{j}]: derived {d} differs from published {p} by more than {tol}"
                );
            }
        }
    }

    #[test]
    fn derived_srgb_matrix_matches_the_published_one() {
        assert_matrix_close(
            srgb_to_xyz(),
            Mat3::from_rows(
                [0.4124564, 0.3575761, 0.1804375],
                [0.2126729, 0.7151522, 0.0721750],
                [0.0193339, 0.1191920, 0.9503041],
            ),
            1e-6,
            "sRGB -> XYZ(D65)",
        );
    }

    #[test]
    fn derived_prophoto_matrix_matches_the_published_one() {
        assert_matrix_close(
            prophoto_to_xyz(),
            Mat3::from_rows(
                [0.7977605, 0.1351858, 0.0313493],
                [0.2880711, 0.7118432, 0.0000857],
                [0.0, 0.0, 0.8251046],
            ),
            1e-5,
            "ProPhoto -> XYZ(D50)",
        );
    }

    /// The published ROMM matrix has row sums equal to the D50 white point, not D65.
    /// This pins *why* ProPhoto is adapted from D50 here, so the choice cannot be
    /// "corrected" back to D65 without failing a test.
    #[test]
    fn prophoto_white_point_is_d50_not_d65() {
        let white = prophoto_to_xyz().transform([1.0, 1.0, 1.0]);
        for i in 0..3 {
            assert!(
                (white[i] - D50_XYZ[i]).abs() < 1e-5,
                "ProPhoto white mapped to {white:?}, expected D50 {D50_XYZ:?}"
            );
        }
        // X and Z separate D50 from D65; both whites are normalised to Y = 1, so the Y
        // component is identical and says nothing.
        for i in [0usize, 2] {
            assert!(
                (white[i] - D65_XYZ[i]).abs() > 1e-3,
                "ProPhoto white is suspiciously close to D65 at channel {i}"
            );
        }
        // Chromaticity is what distinguishes D50 from D65; both are normalised to Y = 1,
        // so comparing the Y component would be comparing 1.0 with 1.0.
        let sum = white[0] + white[1] + white[2];
        let (x, y) = (white[0] / sum, white[1] / sum);
        assert!((x - 0.3457).abs() < 1e-3 && (y - 0.3585).abs() < 1e-3, "got xy = ({x}, {y})");
        let d65 = D65_XYZ;
        let d65_sum = d65[0] + d65[1] + d65[2];
        assert!(
            (x - d65[0] / d65_sum).abs() > 1e-3,
            "ProPhoto white chromaticity {x} is indistinguishable from D65"
        );
    }

    #[test]
    fn derived_acescg_matrix_matches_the_published_ap1_matrix() {
        assert_matrix_close(
            acescg_to_xyz(),
            Mat3::from_rows(
                [0.6624542, 0.1340042, 0.1561877],
                [0.2722287, 0.6740818, 0.0536895],
                [-0.0055746, 0.0040607, 1.0103391],
            ),
            1e-6,
            "ACEScg(AP1) -> XYZ(D60)",
        );
    }

    #[test]
    fn derived_xyz_to_ap1_matches_the_published_inverse() {
        assert_matrix_close(
            xyz_to_acescg(),
            Mat3::from_rows(
                [1.6410234, -0.3248033, -0.2364247],
                [-0.6636629, 1.6153316, 0.0167563],
                [0.0117219, -0.0082844, 0.9883949],
            ),
            1e-6,
            "XYZ(D60) -> ACEScg(AP1)",
        );
    }

    /// AP0 and AP1 are different primary sets and must not be interchangeable. This is
    /// the regression test for the mistake the phase-1 spike actually made.
    #[test]
    fn ap1_and_ap0_are_distinct_primary_sets() {
        assert_ne!(AP1_PRIMARIES, AP0_PRIMARIES);
        let ap0 = derive(AP0_PRIMARIES, ACES_D60_XYZ);
        let ap1 = acescg_to_xyz();
        assert!(
            (ap0.row(0)[0] - ap1.row(0)[0]).abs() > 0.1,
            "AP0 and AP1 matrices came out the same; the primaries are probably confused"
        );
        // Cross-check AP0 against its own definition rather than against transcribed
        // constants: its columns must reproduce the AP0 chromaticities and its rows must
        // sum to the ACES white point.
        for (i, (px, py)) in AP0_PRIMARIES.iter().enumerate() {
            let mut v = [0.0; 3];
            v[i] = 1.0;
            let xyz = ap0.transform(v);
            let sum = xyz[0] + xyz[1] + xyz[2];
            assert!(sum.abs() > 1e-9, "AP0 primary {i} has degenerate XYZ {xyz:?}");
            let (cx, cy) = (xyz[0] / sum, xyz[1] / sum);
            assert!(
                (cx - px).abs() < 1e-6 && (cy - py).abs() < 1e-6,
                "AP0 primary {i}: got ({cx}, {cy}), expected ({px}, {py})"
            );
        }
        let w = ap0.transform([1.0, 1.0, 1.0]);
        for i in 0..3 {
            assert!(
                (w[i] - ACES_D60_XYZ[i]).abs() < 1e-9,
                "AP0 white mapped to {w:?}, expected {ACES_D60_XYZ:?}"
            );
        }
    }

    /// Each space's white must be reproduced by summing the matrix columns, i.e. by
    /// mapping RGB (1,1,1). This is an independent check on primaries *and* white point.
    #[test]
    fn rgb_white_maps_to_the_space_white_point() {
        for (name, m, white) in [
            ("sRGB", srgb_to_xyz(), D65_XYZ),
            ("ProPhoto", prophoto_to_xyz(), D50_XYZ),
            ("ACEScg", acescg_to_xyz(), ACES_D60_XYZ),
        ] {
            let got = m.transform([1.0, 1.0, 1.0]);
            for i in 0..3 {
                assert!(
                    (got[i] - white[i]).abs() < 1e-6,
                    "{name}: RGB white mapped to {got:?}, expected {white:?}"
                );
            }
        }
    }

    #[test]
    fn primaries_recover_their_published_chromaticities() {
        // Converting the AP1 primaries through the matrix and back to xy must return the
        // chromaticities the space is defined by.
        for (i, (x, y)) in AP1_PRIMARIES.iter().enumerate() {
            let mut v = [0.0; 3];
            v[i] = 1.0;
            let xyz = acescg_to_xyz().transform(v);
            let sum = xyz[0] + xyz[1] + xyz[2];
            assert!(sum.abs() > 1e-9, "AP1 primary {i} has degenerate XYZ {xyz:?}");
            let (cx, cy) = (xyz[0] / sum, xyz[1] / sum);
            assert!(
                (cx - x).abs() < 1e-6 && (cy - y).abs() < 1e-6,
                "AP1 primary {i}: got ({cx}, {cy}), expected ({x}, {y})"
            );
        }
    }

    #[test]
    fn the_working_space_conversion_is_a_well_behaved_linear_map() {
        let m = prophoto_to_acescg();

        // Linearity: the transform of a sum is the sum of the transforms.
        let a = [0.2, 0.5, 0.1];
        let b = [0.05, 0.1, 0.6];
        let summed = m.transform([a[0] + b[0], a[1] + b[1], a[2] + b[2]]);
        let ta = m.transform(a);
        let tb = m.transform(b);
        for i in 0..3 {
            assert!(
                (summed[i] - (ta[i] + tb[i])).abs() < 1e-9,
                "working-space matrix is not linear in channel {i}"
            );
        }

        // Neutrality: a neutral ProPhoto value must stay neutral in ACEScg, otherwise the
        // conversion would tint every grey in every photograph.
        let neutral = m.transform([0.5, 0.5, 0.5]);
        let spread = (neutral[0] - neutral[1]).abs().max((neutral[1] - neutral[2]).abs());
        assert!(
            spread < 1e-6,
            "neutral grey became {neutral:?}; spread {spread} is a colour cast"
        );

        // A ProPhoto neutral at 0.5 carries half the energy of the ProPhoto white point,
        // so it must land on half the ACES D60 white in XYZ(D60). This checks the
        // chromatic adaptation and both matrices against an absolute reference at once.
        let white_xyz = acescg_to_xyz().transform(neutral);
        let expected = [
            ACES_D60_XYZ[0] * 0.5,
            ACES_D60_XYZ[1] * 0.5,
            ACES_D60_XYZ[2] * 0.5,
        ];
        for i in 0..3 {
            assert!(
                (white_xyz[i] - expected[i]).abs() < 1e-6,
                "ProPhoto 50% neutral became XYZ(D60) {white_xyz:?}, expected {expected:?}"
            );
        }
    }

    #[test]
    fn conversion_round_trips() {
        let forward = prophoto_to_acescg();
        // The exact inverse chain: AP1 -> XYZ(D60) -> XYZ(D50) -> ProPhoto. Using
        // prophoto_to_xyz() in place of xyz_to_prophoto() here would square the matrix
        // instead of inverting it.
        let back = xyz_to_prophoto().mul(&d60_to_d50()).mul(&acescg_to_xyz());
        // back is AP1 -> XYZ(D60) -> XYZ(D65) -> ProPhoto
        let v = [0.42, 0.17, 0.63];
        let rt = back.mul(&forward).transform(v);
        for i in 0..3 {
            assert!(
                (rt[i] - v[i]).abs() < 1e-6,
                "round trip moved channel {i} from {} to {}",
                v[i],
                rt[i]
            );
        }
    }

    #[test]
    fn luma_coefficients_are_the_y_row_and_sum_to_one() {
        let l = acescg_luma();
        let row = acescg_to_xyz().row(1);
        for i in 0..3 {
            assert!((f64::from(l[i]) - row[i]).abs() < 1e-6);
        }
        let sum = f64::from(l[0] + l[1] + l[2]);
        assert!(
            (sum - 1.0).abs() < 1e-6,
            "ACEScg luma coefficients must sum to 1 so that a neutral maps to itself, got {sum}"
        );
    }

    #[test]
    fn srgb_transfer_functions_are_inverses() {
        for v in [0.0f32, 0.001, 0.0031308, 0.02, 0.18, 0.5, 0.9, 1.0] {
            let rt = srgb_eotf(srgb_oetf(v));
            assert!(
                (rt - v).abs() < 1e-5,
                "sRGB round trip moved {v} to {rt}"
            );
        }
        // Known anchor: 18% scene grey encodes to ~0.4613 in sRGB.
        assert!((srgb_oetf(0.18) - 0.4613).abs() < 1e-3);
    }
}
