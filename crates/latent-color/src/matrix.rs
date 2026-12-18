//! 3x3 matrix and 3-vector algebra for colour conversion.
//!
//! Colour-space conversion in phase 1 is entirely 3x3 matrix multiplication: every step
//! of the pipeline (camera RGB -> XYZ -> working space -> display primaries) is linear
//! in scene light, so matrices are exact and cheap. Matrices are *derived* in f64 and
//! then narrowed to f32 for the per-pixel loop, because the specification asks for
//! 32-bit float in the critical path (spec section 5) and deriving in f64 keeps the
//! inversion error far below one quantisation step of the pixel data.

/// A 3-vector, used for XYZ tristimulus values and RGB triplets.
pub type Vec3 = [f64; 3];

/// A 3x3 matrix in row-major form: `m[row][col]`.
///
/// `transform(v)` computes `result[i] = sum_j m[i][j] * v[j]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mat3([[f64; 3]; 3]);

impl Mat3 {
    /// Build a matrix from three rows.
    pub fn from_rows(r0: Vec3, r1: Vec3, r2: Vec3) -> Self {
        Mat3([r0, r1, r2])
    }

    /// The 3x3 identity.
    pub fn identity() -> Self {
        Mat3([
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 1.0],
        ])
    }

    /// A matrix with the given values on the diagonal.
    pub fn diagonal(d: Vec3) -> Self {
        Mat3([[d[0], 0.0, 0.0], [0.0, d[1], 0.0], [0.0, 0.0, d[2]]])
    }

    /// Access row `i`.
    pub fn row(&self, i: usize) -> Vec3 {
        self.0[i]
    }

    /// Determinant.
    pub fn determinant(&self) -> f64 {
        let m = &self.0;
        m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
            - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
            + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
    }

    /// Matrix inverse, or `None` if the matrix is singular.
    ///
    /// Uses the cofactor/adjugate method with an explicit singularity check rather than
    /// assuming invertibility: a degenerate camera matrix from a bad profile must be a
    /// reported error, not a set of NaNs.
    pub fn inverse(&self) -> Option<Self> {
        let det = self.determinant();
        if !det.is_finite() || det.abs() < 1e-12 {
            return None;
        }
        let m = &self.0;
        let inv_det = 1.0 / det;
        let mut out = [[0.0f64; 3]; 3];
        for i in 0..3 {
            for j in 0..3 {
                // inv[i][j] is the cofactor of element (j, i) divided by the determinant,
                // i.e. the adjugate: the cofactor matrix transposed. Taking the row
                // indices from `j` and the column indices from `i` is what performs that
                // transpose; the cyclic (i+1, i+2) indexing carries the (-1)^(i+j) sign.
                let (r1, r2) = ((j + 1) % 3, (j + 2) % 3);
                let (c1, c2) = ((i + 1) % 3, (i + 2) % 3);
                out[i][j] = (m[r1][c1] * m[r2][c2] - m[r1][c2] * m[r2][c1]) * inv_det;
            }
        }
        Some(Mat3(out))
    }

    /// Transpose.
    pub fn transpose(&self) -> Self {
        let m = &self.0;
        Mat3([
            [m[0][0], m[1][0], m[2][0]],
            [m[0][1], m[1][1], m[2][1]],
            [m[0][2], m[1][2], m[2][2]],
        ])
    }

    /// `self * other` (apply `other` first, then `self`).
    pub fn mul(&self, other: &Self) -> Self {
        let a = &self.0;
        let b = &other.0;
        let mut out = [[0.0f64; 3]; 3];
        for i in 0..3 {
            for j in 0..3 {
                out[i][j] = a[i][0] * b[0][j] + a[i][1] * b[1][j] + a[i][2] * b[2][j];
            }
        }
        Mat3(out)
    }

    /// Apply the matrix to a vector.
    pub fn transform(&self, v: Vec3) -> Vec3 {
        let m = &self.0;
        [
            m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
            m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
            m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
        ]
    }

    /// Narrow to f32 for the per-pixel loop.
    pub fn to_f32(self) -> Mat3f {
        Mat3f([
            [
                self.0[0][0] as f32,
                self.0[0][1] as f32,
                self.0[0][2] as f32,
            ],
            [
                self.0[1][0] as f32,
                self.0[1][1] as f32,
                self.0[1][2] as f32,
            ],
            [
                self.0[2][0] as f32,
                self.0[2][1] as f32,
                self.0[2][2] as f32,
            ],
        ])
    }
}

/// A 3x3 matrix in f32, for per-pixel work.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mat3f([[f32; 3]; 3]);

impl Mat3f {
    /// Construct from row-major 3×3 elements.
    #[inline]
    pub const fn from_rows(rows: [[f32; 3]; 3]) -> Self {
        Self(rows)
    }

    /// Row-major 3×3 elements.
    #[inline]
    pub fn rows(&self) -> [[f32; 3]; 3] {
        self.0
    }

    /// Apply the matrix to an RGB triplet.
    #[inline]
    pub fn transform(&self, v: [f32; 3]) -> [f32; 3] {
        let m = &self.0;
        [
            m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
            m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
            m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
        ]
    }

    /// Compose `self * other` so a whole chain can be folded into one per-pixel pass.
    pub fn mul(&self, other: &Self) -> Self {
        let a = &self.0;
        let b = &other.0;
        let mut out = [[0.0f32; 3]; 3];
        for i in 0..3 {
            for j in 0..3 {
                out[i][j] = a[i][0] * b[0][j] + a[i][1] * b[1][j] + a[i][2] * b[2][j];
            }
        }
        Mat3f(out)
    }
}

/// Bradford chromatic adaptation matrix mapping `src_white` to `dst_white`.
///
/// Bradford is the CAT the ACES system specifies, so using it keeps our conversion into
/// ACEScg consistent with how ACES itself defines the D65 -> D60 step.
///
/// Returns `None` if either white point is degenerate (non-positive Y, or a channel that
/// would divide by zero).
pub fn bradford_cat(src_white: Vec3, dst_white: Vec3) -> Option<Mat3> {
    const BRADFORD: Mat3 = Mat3([
        [0.8951, 0.2664, -0.1614],
        [-0.7502, 1.7135, 0.0367],
        [0.0389, -0.0685, 1.0296],
    ]);

    if src_white[1] <= 0.0 || dst_white[1] <= 0.0 {
        return None;
    }
    let cone_src = BRADFORD.transform(src_white);
    let cone_dst = BRADFORD.transform(dst_white);
    for c in &cone_src {
        if !c.is_finite() || c.abs() < 1e-9 {
            return None;
        }
    }
    let scale = Mat3::diagonal([
        cone_dst[0] / cone_src[0],
        cone_dst[1] / cone_src[1],
        cone_dst[2] / cone_src[2],
    ]);
    let inv = BRADFORD.inverse()?;
    Some(inv.mul(&scale).mul(&BRADFORD))
}

/// Derive an RGB -> XYZ matrix from an RGB white point and three primary chromaticities.
///
/// This is the standard "primaries to matrix" derivation, and it is what lets the tests
/// check a published matrix against the published chromaticities of its colour space
/// instead of trusting a transcription of the matrix itself.
///
/// `primaries` is `[(rx, ry), (gx, gy), (bx, by)]` in CIE xy; `white` is the XYZ of the
/// space's white point (Y = 1).
pub fn rgb_to_xyz_from_primaries(primaries: [(f64, f64); 3], white: Vec3) -> Option<Mat3> {
    // xy -> XYZ at Y = 1. A primary on the y = 0 line has no finite XYZ; AP1's blue
    // primary is at y = -0.0001, which is finite but very small, so guard on |y| too.
    let mut xyz = [[0.0f64; 3]; 3];
    for (i, (x, y)) in primaries.iter().enumerate() {
        if y.abs() < 1e-6 {
            return None;
        }
        xyz[i] = [x / y, 1.0, (1.0 - x - y) / y];
    }
    // `m` has the primary XYZ vectors as its *columns*, i.e. m = P. The RGB->XYZ matrix
    // is P scaled per column so that the columns sum to the white point:
    // M = P . diag(S), where S = P^-1 . white. Getting the multiplication order wrong
    // here would scale the rows instead, which produces a matrix that still looks
    // plausible but shifts every colour.
    let m = Mat3([
        [xyz[0][0], xyz[1][0], xyz[2][0]],
        [xyz[0][1], xyz[1][1], xyz[2][1]],
        [xyz[0][2], xyz[1][2], xyz[2][2]],
    ]);
    let minv = m.inverse()?;
    let s = minv.transform(white);
    Some(m.mul(&Mat3::diagonal(s)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx_eq(a: Vec3, b: Vec3, tol: f64) -> bool {
        a.iter()
            .zip(b.iter())
            .all(|(x, y)| (x - y).abs() <= tol)
    }

    #[test]
    fn inverse_round_trips() {
        let m = Mat3::from_rows([0.5, 0.2, 0.1], [0.0, 0.9, 0.05], [0.3, 0.0, 1.2]);
        let inv = m.inverse().expect("non-singular");
        let prod = m.mul(&inv);
        for i in 0..3 {
            for j in 0..3 {
                let expected = if i == j { 1.0 } else { 0.0 };
                assert!(
                    (prod.row(i)[j] - expected).abs() < 1e-12,
                    "m*m^-1 [{i}][{j}] = {} (expected {expected})",
                    prod.row(i)[j]
                );
            }
        }
    }

    #[test]
    fn singular_matrix_is_rejected_rather_than_producing_nans() {
        let m = Mat3::from_rows([1.0, 2.0, 3.0], [2.0, 4.0, 6.0], [0.0, 0.0, 1.0]);
        assert!(m.inverse().is_none());
    }

    #[test]
    fn multiplication_composes_in_the_right_order() {
        let a = Mat3::from_rows([1.0, 1.0, 0.0], [0.0, 1.0, 1.0], [1.0, 0.0, 1.0]);
        let b = Mat3::from_rows([2.0, 0.0, 0.0], [0.0, 3.0, 0.0], [0.0, 0.0, 4.0]);
        // (a * b) applied to v must equal a applied to (b applied to v).
        let v = [1.0, 2.0, 3.0];
        let composed = a.mul(&b).transform(v);
        let stepped = a.transform(b.transform(v));
        assert!(approx_eq(composed, stepped, 1e-12));
    }

    #[test]
    fn bradford_maps_source_white_to_destination_white() {
        let src = [0.95047, 1.0, 1.08883]; // D65
        let dst = [0.95265, 1.00180, 1.00880]; // ACES D60
        let cat = bradford_cat(src, dst).expect("valid whites");
        let mapped = cat.transform(src);
        assert!(
            approx_eq(mapped, dst, 1e-9),
            "Bradford CAT must map the source white exactly onto the destination white, got {mapped:?}"
        );
    }

    #[test]
    fn bradford_is_identity_for_equal_whites() {
        let w = [0.95047, 1.0, 1.08883];
        let cat = bradford_cat(w, w).unwrap();
        let id = Mat3::identity();
        for i in 0..3 {
            assert!(approx_eq(cat.row(i), id.row(i), 1e-12));
        }
    }

    #[test]
    fn bradford_rejects_degenerate_whites() {
        assert!(bradford_cat([1.0, 0.0, 1.0], [0.95, 1.0, 1.09]).is_none());
    }

    #[test]
    fn primaries_derivation_reproduces_a_published_matrix() {
        // sRGB primaries and D65 white; the derived matrix must match the published
        // sRGB -> XYZ(D65) matrix to within float transcription error.
        let derived = rgb_to_xyz_from_primaries(
            [(0.64, 0.33), (0.30, 0.60), (0.15, 0.06)],
            [0.95047, 1.0, 1.08883],
        )
        .expect("valid sRGB primaries");
        let published = Mat3::from_rows(
            [0.4124564, 0.3575761, 0.1804375],
            [0.2126729, 0.7151522, 0.0721750],
            [0.0193339, 0.1191920, 0.9503041],
        );
        for i in 0..3 {
            for j in 0..3 {
                assert!(
                    (derived.row(i)[j] - published.row(i)[j]).abs() < 1e-6,
                    "[{i}][{j}]: derived {} vs published {}",
                    derived.row(i)[j],
                    published.row(i)[j]
                );
            }
        }
    }

    #[test]
    fn f32_narrowing_preserves_the_mapping() {
        let m = Mat3::from_rows([0.7977605, 0.1351858, 0.0313493], [0.2880711, 0.7118432, 0.0000857], [0.0, 0.0, 0.8251046]);
        let v64 = [0.3, 0.6, 0.1];
        let v32 = [0.3f32, 0.6, 0.1];
        let a = m.transform(v64);
        let b = m.to_f32().transform(v32);
        for i in 0..3 {
            assert!((a[i] as f32 - b[i]).abs() < 1e-6, "channel {i}: {a:?} vs {b:?}");
        }
    }
}
