//! `.cube` (1D & 3D) and `.3dl` LUT parsing, strict validation, and tetrahedral evaluation (P4-4).
//!
//! Pure Rust with zero I/O dependencies so LUT evaluation can run identically on desktop
//! and mobile. Malformed files (wrong dimensions, truncated rows, non-finite values, inverted
//! domain bounds, stray garbage) fail with explicit line-numbered [`LutError`] messages.

use std::fmt;

use latent_color::spaces::{acescg_to_xyz, srgb_eotf, srgb_oetf, srgb_to_xyz, xyz_to_acescg};
use serde::{Deserialize, Serialize};

/// Maximum 3D cube dimension accepted (`65×65×65` = 274,625 entries, ~3.3 MB).
pub const MAX_LUT_3D_SIZE: usize = 65;
/// Maximum 1D table length accepted.
pub const MAX_LUT_1D_SIZE: usize = 65_536;

/// Colour space and pipeline stage in which a LUT is defined.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LutColorSpace {
    /// Display-referred sRGB-encoded `[0, 1]` (standard creative `.cube` / `.3dl` grading LUTs).
    /// Applied after ACES RRT/ODT via exact AP1 → sRGB → LUT → AP1 round-trip.
    #[default]
    DisplaySrgb,
    /// Display-linear AP1 `[0, 1]` immediately after ACES RRT/ODT.
    DisplayLinearAp1,
    /// Scene-linear ACEScg (AP1) before ACES RRT/ODT (technical/calibration LUTs with custom domain).
    SceneLinearAp1,
}

impl LutColorSpace {
    /// Stable CLI/wire name.
    pub fn name(self) -> &'static str {
        match self {
            LutColorSpace::DisplaySrgb => "srgb",
            LutColorSpace::DisplayLinearAp1 => "ap1-display",
            LutColorSpace::SceneLinearAp1 => "ap1-scene",
        }
    }

    /// Parse from CLI/JSON string.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "srgb" | "display-srgb" | "rec709" => Some(LutColorSpace::DisplaySrgb),
            "ap1-display" | "display-linear-ap1" => Some(LutColorSpace::DisplayLinearAp1),
            "ap1-scene" | "scene-linear-ap1" | "acescg" => Some(LutColorSpace::SceneLinearAp1),
            _ => None,
        }
    }
}

/// Source format of a parsed LUT.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LutFormat {
    /// Adobe/Iridas 1D `.cube`.
    Cube1D,
    /// Adobe/Iridas 3D `.cube`.
    Cube3D,
    /// Autodesk/Lustre 3D `.3dl`.
    Autodesk3dl,
}

impl LutFormat {
    /// Short display label.
    pub fn label(self) -> &'static str {
        match self {
            LutFormat::Cube1D => "Adobe .cube (1D)",
            LutFormat::Cube3D => "Adobe .cube (3D)",
            LutFormat::Autodesk3dl => "Autodesk .3dl (3D)",
        }
    }
}

/// Validation or parsing error for `.cube` and `.3dl` files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LutError {
    /// Optional 1-based line number where the error occurred.
    pub line: Option<usize>,
    /// Clear diagnostic message explaining why the file was rejected.
    pub detail: String,
}

impl LutError {
    fn msg(detail: impl Into<String>) -> Self {
        LutError { line: None, detail: detail.into() }
    }

    fn at(line: usize, detail: impl Into<String>) -> Self {
        LutError { line: Some(line), detail: detail.into() }
    }
}

impl fmt::Display for LutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.line {
            Some(l) => write!(f, "LUT error at line {l}: {}", self.detail),
            None => write!(f, "LUT error: {}", self.detail),
        }
    }
}

impl std::error::Error for LutError {}

/// Backing table for a validated [`Lut`].
#[derive(Clone, Debug, PartialEq)]
pub enum LutTable {
    /// 1D per-channel lookup table (`len == size`, `[R, G, B]` per knot).
    OneD {
        /// Number of knots per channel (`2..=MAX_LUT_1D_SIZE`).
        size: usize,
        /// Interleaved `[r, g, b]` triplets.
        data: Vec<[f32; 3]>,
    },
    /// 3D cube lookup table in canonical R-fastest order (`idx = r + size * (g + size * b)`).
    ThreeD {
        /// Cube edge length (`2..=MAX_LUT_3D_SIZE`).
        size: usize,
        /// `size^3` `[r, g, b]` output triplets.
        data: Vec<[f32; 3]>,
    },
}

/// A validated 1D or 3D colour lookup table ready for evaluation.
#[derive(Clone, Debug, PartialEq)]
pub struct Lut {
    /// Optional title from the file header.
    pub title: Option<String>,
    /// Original format parsed.
    pub format: LutFormat,
    /// Input domain lower bound `[r, g, b]` (default `[0.0, 0.0, 0.0]`).
    pub domain_min: [f32; 3],
    /// Input domain upper bound `[r, g, b]` (default `[1.0, 1.0, 1.0]`).
    pub domain_max: [f32; 3],
    /// Colour space & stage this LUT expects.
    pub color_space: LutColorSpace,
    /// Validated lookup data.
    pub table: LutTable,
}

impl Lut {
    /// Grid size (`size` for 1D, edge length `N` for 3D `N×N×N`).
    pub fn size(&self) -> usize {
        match &self.table {
            LutTable::OneD { size, .. } | LutTable::ThreeD { size, .. } => *size,
        }
    }

    /// Number of RGB entries in the table.
    pub fn entry_count(&self) -> usize {
        match &self.table {
            LutTable::OneD { data, .. } | LutTable::ThreeD { data, .. } => data.len(),
        }
    }

    /// Parse and validate an Adobe/Iridas `.cube` LUT (1D or 3D).
    pub fn parse_cube(text: &str, color_space: LutColorSpace) -> Result<Self, LutError> {
        let mut title: Option<String> = None;
        let mut size_1d: Option<usize> = None;
        let mut size_3d: Option<usize> = None;
        let mut domain_min = [0.0f32; 3];
        let mut domain_max = [1.0f32; 3];
        let mut entries: Vec<[f32; 3]> = Vec::new();

        for (idx, raw_line) in text.lines().enumerate() {
            let line_no = idx + 1;
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            // Strip inline trailing comment if present outside quoted TITLE.
            let stripped = if line.starts_with("TITLE") {
                line
            } else {
                line.split('#').next().unwrap_or("").trim()
            };
            if stripped.is_empty() {
                continue;
            }

            let mut parts = stripped.split_whitespace();
            let first = parts.next().unwrap_or("");
            match first {
                "TITLE" => {
                    let rest = stripped["TITLE".len()..].trim();
                    let unquoted = rest.trim_matches('"').trim();
                    title = Some(unquoted.to_string());
                }
                "LUT_1D_SIZE" => {
                    if size_1d.is_some() || size_3d.is_some() {
                        return Err(LutError::at(line_no, "duplicate or conflicting LUT size declaration"));
                    }
                    let n_str = parts.next().ok_or_else(|| LutError::at(line_no, "missing LUT_1D_SIZE value"))?;
                    if parts.next().is_some() {
                        return Err(LutError::at(line_no, "extra tokens after LUT_1D_SIZE"));
                    }
                    let n: usize = n_str.parse().map_err(|_| LutError::at(line_no, format!("invalid LUT_1D_SIZE `{n_str}`")))?;
                    if !(2..=MAX_LUT_1D_SIZE).contains(&n) {
                        return Err(LutError::at(line_no, format!("LUT_1D_SIZE {n} out of supported range 2..={MAX_LUT_1D_SIZE}")));
                    }
                    size_1d = Some(n);
                }
                "LUT_3D_SIZE" => {
                    if size_1d.is_some() || size_3d.is_some() {
                        return Err(LutError::at(line_no, "duplicate or conflicting LUT size declaration"));
                    }
                    let n_str = parts.next().ok_or_else(|| LutError::at(line_no, "missing LUT_3D_SIZE value"))?;
                    if parts.next().is_some() {
                        return Err(LutError::at(line_no, "extra tokens after LUT_3D_SIZE"));
                    }
                    let n: usize = n_str.parse().map_err(|_| LutError::at(line_no, format!("invalid LUT_3D_SIZE `{n_str}`")))?;
                    if !(2..=MAX_LUT_3D_SIZE).contains(&n) {
                        return Err(LutError::at(line_no, format!("LUT_3D_SIZE {n} out of supported range 2..={MAX_LUT_3D_SIZE}")));
                    }
                    size_3d = Some(n);
                }
                "DOMAIN_MIN" => {
                    domain_min = parse_f32_triplet(parts, line_no, "DOMAIN_MIN")?;
                }
                "DOMAIN_MAX" => {
                    domain_max = parse_f32_triplet(parts, line_no, "DOMAIN_MAX")?;
                }
                "LUT_1D_INPUT_RANGE" | "LUT_3D_INPUT_RANGE" => {
                    let lo_s = parts.next().ok_or_else(|| LutError::at(line_no, "missing input range min"))?;
                    let hi_s = parts.next().ok_or_else(|| LutError::at(line_no, "missing input range max"))?;
                    let lo: f32 = lo_s.parse().map_err(|_| LutError::at(line_no, "invalid range min"))?;
                    let hi: f32 = hi_s.parse().map_err(|_| LutError::at(line_no, "invalid range max"))?;
                    if !lo.is_finite() || !hi.is_finite() {
                        return Err(LutError::at(line_no, "non-finite input range"));
                    }
                    domain_min = [lo; 3];
                    domain_max = [hi; 3];
                }
                _ => {
                    // Must be a numeric RGB triplet.
                    let r: f32 = first.parse().map_err(|_| {
                        LutError::at(line_no, format!("unrecognised keyword or invalid float `{first}`"))
                    })?;
                    let g_s = parts.next().ok_or_else(|| LutError::at(line_no, "expected 3 RGB floats per row"))?;
                    let b_s = parts.next().ok_or_else(|| LutError::at(line_no, "expected 3 RGB floats per row"))?;
                    if parts.next().is_some() {
                        return Err(LutError::at(line_no, "expected exactly 3 RGB floats per row"));
                    }
                    let g: f32 = g_s.parse().map_err(|_| LutError::at(line_no, format!("invalid float `{g_s}`")))?;
                    let b: f32 = b_s.parse().map_err(|_| LutError::at(line_no, format!("invalid float `{b_s}`")))?;
                    if !r.is_finite() || !g.is_finite() || !b.is_finite() {
                        return Err(LutError::at(line_no, "non-finite RGB value in LUT table"));
                    }
                    entries.push([r, g, b]);
                }
            }
        }

        validate_domain(domain_min, domain_max, color_space)?;

        match (size_1d, size_3d) {
            (Some(n), None) => {
                if entries.len() != n {
                    return Err(LutError::msg(format!(
                        "LUT_1D_SIZE declared {n} rows, found {}",
                        entries.len()
                    )));
                }
                Ok(Lut {
                    title,
                    format: LutFormat::Cube1D,
                    domain_min,
                    domain_max,
                    color_space,
                    table: LutTable::OneD { size: n, data: entries },
                })
            }
            (None, Some(n)) => {
                let expected = n * n * n;
                if entries.len() != expected {
                    return Err(LutError::msg(format!(
                        "LUT_3D_SIZE {n} requires {expected} rows ({n}^3), found {}",
                        entries.len()
                    )));
                }
                Ok(Lut {
                    title,
                    format: LutFormat::Cube3D,
                    domain_min,
                    domain_max,
                    color_space,
                    table: LutTable::ThreeD { size: n, data: entries },
                })
            }
            (None, None) => Err(LutError::msg(
                "missing LUT_1D_SIZE or LUT_3D_SIZE header in .cube file",
            )),
            (Some(_), Some(_)) => Err(LutError::msg(
                "cannot specify both LUT_1D_SIZE and LUT_3D_SIZE",
            )),
        }
    }

    /// Parse and validate an Autodesk/Lustre `.3dl` 3D LUT.
    ///
    /// `.3dl` stores integer RGB triplets in **B-fastest** order (`R` outer, `G` middle, `B`
    /// inner), preceded by an optional 1D shaper header line (e.g. `0 64 128 ... 1023`).
    pub fn parse_3dl(text: &str, color_space: LutColorSpace) -> Result<Self, LutError> {
        let mut numeric_lines: Vec<(usize, Vec<u32>)> = Vec::new();

        for (idx, raw_line) in text.lines().enumerate() {
            let line_no = idx + 1;
            let line = raw_line.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            // Skip Autodesk metadata keywords like `3DMESH` / `Mesh`.
            if line.starts_with("3DMESH") || line.starts_with("Mesh") {
                continue;
            }
            let mut vals = Vec::new();
            for tok in line.split_whitespace() {
                let v: u32 = tok.parse().map_err(|_| {
                    LutError::at(line_no, format!("invalid non-negative integer `{tok}` in .3dl file"))
                })?;
                vals.push(v);
            }
            if !vals.is_empty() {
                numeric_lines.push((line_no, vals));
            }
        }

        if numeric_lines.is_empty() {
            return Err(LutError::msg(".3dl file contains no LUT entries"));
        }

        // Determine whether line 0 is a 1D shaper header (handles N = 3 where the shaper also
        // has 3 tokens!).
        let has_shaper = if numeric_lines[0].1.len() != 3 {
            true
        } else {
            let total = numeric_lines.len();
            let rest = total - 1;
            let n_rest = (rest as f64).cbrt().round() as usize;
            let n_all = (total as f64).cbrt().round() as usize;
            // If peeling line 0 yields N^3 with N == line0.len() and total is not a cube,
            // line 0 is unambiguously the shaper header.
            n_all * n_all * n_all != total
                && n_rest == numeric_lines[0].1.len()
                && n_rest * n_rest * n_rest == rest
        };

        let (shaper, triplet_lines) = if has_shaper {
            let (shaper_line, ref stops) = numeric_lines[0];
            if stops.len() < 2 {
                return Err(LutError::at(shaper_line, ".3dl shaper header needs at least 2 entries"));
            }
            for pair in stops.windows(2) {
                if pair[1] < pair[0] {
                    return Err(LutError::at(shaper_line, "non-monotonic .3dl shaper header"));
                }
            }
            (Some(stops.clone()), &numeric_lines[1..])
        } else {
            (None, &numeric_lines[..])
        };

        let mut raw_triplets: Vec<[u32; 3]> = Vec::with_capacity(triplet_lines.len());
        let mut max_val: u32 = 0;
        for (line_no, vals) in triplet_lines {
            if vals.len() != 3 {
                return Err(LutError::at(
                    *line_no,
                    format!("expected 3 integer RGB values per .3dl row, found {}", vals.len()),
                ));
            }
            let rgb = [vals[0], vals[1], vals[2]];
            max_val = max_val.max(rgb[0]).max(rgb[1]).max(rgb[2]);
            raw_triplets.push(rgb);
        }

        if raw_triplets.is_empty() {
            return Err(LutError::msg(".3dl file contains no LUT entries"));
        }

        // Determine cube edge size N from N^3 == raw_triplets.len().
        let count = raw_triplets.len();
        let n = (count as f64).cbrt().round() as usize;
        if n < 2 || n > MAX_LUT_3D_SIZE || n * n * n != count {
            return Err(LutError::msg(format!(
                ".3dl entry count {count} is not a valid cube N^3 (2 <= N <= {MAX_LUT_3D_SIZE})"
            )));
        }
        if let Some(ref stops) = shaper {
            if stops.len() != n {
                return Err(LutError::msg(format!(
                    ".3dl shaper header has {} entries but cube has edge size {n}",
                    stops.len()
                )));
            }
        }

        // Output bit-depth normalisation (standard .3dl scales: 10-bit 1023, 12-bit 4095,
        // 14-bit 16383, 16-bit 65535).
        let denom: f32 = if max_val <= 1023 {
            1023.0
        } else if max_val <= 4095 {
            4095.0
        } else if max_val <= 16383 {
            16383.0
        } else if max_val <= 65535 {
            65535.0
        } else {
            return Err(LutError::msg(format!(
                ".3dl sample value {max_val} exceeds 16-bit maximum 65535"
            )));
        };

        // Reorder from .3dl (B-fastest: r*n*n + g*n + b) into canonical R-fastest (r + n*(g + n*b)).
        let mut data = vec![[0.0f32; 3]; count];
        for r in 0..n {
            for g in 0..n {
                for b in 0..n {
                    let src_idx = (r * n + g) * n + b;
                    let dst_idx = r + n * (g + n * b);
                    let t = raw_triplets[src_idx];
                    data[dst_idx] = [t[0] as f32 / denom, t[1] as f32 / denom, t[2] as f32 / denom];
                }
            }
        }

        validate_domain([0.0; 3], [1.0; 3], color_space)?;

        Ok(Lut {
            title: None,
            format: LutFormat::Autodesk3dl,
            domain_min: [0.0; 3],
            domain_max: [1.0; 3],
            color_space,
            table: LutTable::ThreeD { size: n, data },
        })
    }

    /// Evaluate the LUT for one input `[r, g, b]` triplet in the LUT's declared colour space.
    ///
    /// Uses **tetrahedral interpolation** for 3D LUTs and linear interpolation for 1D LUTs.
    #[inline]
    pub fn evaluate(&self, rgb: [f32; 3]) -> [f32; 3] {
        let mut u = [0.0f32; 3];
        for c in 0..3 {
            let span = (self.domain_max[c] - self.domain_min[c]).max(1e-6);
            u[c] = ((rgb[c] - self.domain_min[c]) / span).clamp(0.0, 1.0);
        }

        match &self.table {
            LutTable::OneD { size, data } => {
                let max_i = (*size - 1) as f32;
                let mut out = [0.0f32; 3];
                for c in 0..3 {
                    let pos = u[c] * max_i;
                    let i0 = (pos.floor() as usize).min(*size - 1);
                    let i1 = (i0 + 1).min(*size - 1);
                    let f = pos - i0 as f32;
                    out[c] = data[i0][c] + (data[i1][c] - data[i0][c]) * f;
                }
                out
            }
            LutTable::ThreeD { size, data } => {
                tetrahedral_sample(data, *size, u[0], u[1], u[2])
            }
        }
    }

    /// Apply this LUT in place to an interleaved display-linear AP1 buffer (`DisplaySrgb` or
    /// `DisplayLinearAp1`) with `intensity` in `0.0..=1.0`.
    pub fn apply_display_ap1_in_place(&self, buf: &mut [f32], intensity: f32) {
        let k = intensity.clamp(0.0, 1.0);
        if k <= 0.0 || self.color_space == LutColorSpace::SceneLinearAp1 {
            return;
        }
        match self.color_space {
            LutColorSpace::DisplayLinearAp1 => {
                for px in buf.chunks_exact_mut(3) {
                    let orig = [px[0], px[1], px[2]];
                    let mapped = self.evaluate(orig);
                    for c in 0..3 {
                        px[c] = orig[c] + (mapped[c] - orig[c]) * k;
                    }
                }
            }
            LutColorSpace::DisplaySrgb => {
                let ap1_to_srgb = ap1_to_srgb_matrix();
                let srgb_to_ap1 = srgb_to_ap1_matrix();
                for px in buf.chunks_exact_mut(3) {
                    let orig_ap1 = [px[0], px[1], px[2]];
                    let lin_srgb = ap1_to_srgb.transform(orig_ap1);
                    let enc_srgb = [
                        srgb_oetf(lin_srgb[0].clamp(0.0, 1.0)),
                        srgb_oetf(lin_srgb[1].clamp(0.0, 1.0)),
                        srgb_oetf(lin_srgb[2].clamp(0.0, 1.0)),
                    ];
                    let mapped_enc = self.evaluate(enc_srgb);
                    let mapped_lin = [
                        srgb_eotf(mapped_enc[0].clamp(0.0, 1.0)),
                        srgb_eotf(mapped_enc[1].clamp(0.0, 1.0)),
                        srgb_eotf(mapped_enc[2].clamp(0.0, 1.0)),
                    ];
                    let mapped_ap1 = srgb_to_ap1.transform(mapped_lin);
                    for c in 0..3 {
                        px[c] = orig_ap1[c] + (mapped_ap1[c] - orig_ap1[c]) * k;
                    }
                }
            }
            LutColorSpace::SceneLinearAp1 => {}
        }
    }

    /// Apply this LUT in place to a scene-linear ACEScg buffer (when `color_space == SceneLinearAp1`).
    pub fn apply_scene_ap1_in_place(&self, buf: &mut [f32], intensity: f32) {
        let k = intensity.clamp(0.0, 1.0);
        if k <= 0.0 || self.color_space != LutColorSpace::SceneLinearAp1 {
            return;
        }
        for px in buf.chunks_exact_mut(3) {
            let orig = [px[0], px[1], px[2]];
            let mapped = self.evaluate(orig);
            for c in 0..3 {
                px[c] = orig[c] + (mapped[c] - orig[c]) * k;
            }
        }
    }
}

/// Exact tetrahedral interpolation inside a unit cube cell `[0, size-1]^3` (R-fastest layout).
#[inline]
fn tetrahedral_sample(data: &[[f32; 3]], n: usize, r: f32, g: f32, b: f32) -> [f32; 3] {
    let max_i = (n - 1) as f32;
    let rf = r * max_i;
    let gf = g * max_i;
    let bf = b * max_i;

    let r0 = (rf.floor() as usize).min(n - 1);
    let g0 = (gf.floor() as usize).min(n - 1);
    let b0 = (bf.floor() as usize).min(n - 1);
    let r1 = (r0 + 1).min(n - 1);
    let g1 = (g0 + 1).min(n - 1);
    let b1 = (b0 + 1).min(n - 1);

    let dr = rf - r0 as f32;
    let dg = gf - g0 as f32;
    let db = bf - b0 as f32;

    let at = |ri: usize, gi: usize, bi: usize| data[ri + n * (gi + n * bi)];
    let c000 = at(r0, g0, b0);
    let c111 = at(r1, g1, b1);

    // 6-tetrahedra decomposition sharing the main neutral diagonal (0,0,0) -> (1,1,1).
    let (v1, v2, w1, w2, w3) = if dr >= dg {
        if dg >= db {
            // dr >= dg >= db
            (at(r1, g0, b0), at(r1, g1, b0), dr - dg, dg - db, db)
        } else if dr >= db {
            // dr >= db > dg
            (at(r1, g0, b0), at(r1, g0, b1), dr - db, db - dg, dg)
        } else {
            // db > dr >= dg
            (at(r0, g0, b1), at(r1, g0, b1), db - dr, dr - dg, dg)
        }
    } else if db >= dg {
        // db >= dg > dr
        (at(r0, g0, b1), at(r0, g1, b1), db - dg, dg - dr, dr)
    } else if db >= dr {
        // dg > db >= dr
        (at(r0, g1, b0), at(r0, g1, b1), dg - db, db - dr, dr)
    } else {
        // dg > dr > db
        (at(r0, g1, b0), at(r1, g1, b0), dg - dr, dr - db, db)
    };

    let w0 = 1.0 - w1 - w2 - w3;
    [
        w0 * c000[0] + w1 * v1[0] + w2 * v2[0] + w3 * c111[0],
        w0 * c000[1] + w1 * v1[1] + w2 * v2[1] + w3 * c111[1],
        w0 * c000[2] + w1 * v1[2] + w2 * v2[2] + w3 * c111[2],
    ]
}

fn parse_f32_triplet<'a>(
    mut parts: impl Iterator<Item = &'a str>,
    line_no: usize,
    keyword: &str,
) -> Result<[f32; 3], LutError> {
    let mut out = [0.0f32; 3];
    for slot in &mut out {
        let tok = parts
            .next()
            .ok_or_else(|| LutError::at(line_no, format!("{keyword} requires 3 float values")))?;
        let v: f32 = tok
            .parse()
            .map_err(|_| LutError::at(line_no, format!("invalid float `{tok}` in {keyword}")))?;
        if !v.is_finite() {
            return Err(LutError::at(line_no, format!("non-finite value in {keyword}")));
        }
        *slot = v;
    }
    if parts.next().is_some() {
        return Err(LutError::at(line_no, format!("extra tokens after {keyword}")));
    }
    Ok(out)
}

fn validate_domain(min: [f32; 3], max: [f32; 3], space: LutColorSpace) -> Result<(), LutError> {
    for c in 0..3 {
        if !min[c].is_finite() || !max[c].is_finite() || max[c] <= min[c] {
            return Err(LutError::msg(format!(
                "invalid LUT domain on channel {c}: [{}, {}] (must be finite with min < max)",
                min[c], max[c]
            )));
        }
        if space == LutColorSpace::DisplaySrgb && (min[c] < -0.5 || max[c] > 2.0) {
            return Err(LutError::msg(format!(
                "display sRGB LUT domain [{}, {}] is outside display range; use --lut-space ap1-scene for HDR scene-linear LUTs",
                min[c], max[c]
            )));
        }
    }
    Ok(())
}

fn ap1_to_srgb_matrix() -> latent_color::Mat3f {
    let d60_to_d65 = latent_color::bradford_cat(
        latent_color::ACES_D60_XYZ,
        latent_color::D65_XYZ,
    )
    .expect("D60->D65 CAT");
    let xyz_to_srgb = srgb_to_xyz().inverse().expect("sRGB->XYZ invertible");
    xyz_to_srgb.mul(&d60_to_d65.mul(&acescg_to_xyz())).to_f32()
}

fn srgb_to_ap1_matrix() -> latent_color::Mat3f {
    let d65_to_d60 = latent_color::bradford_cat(
        latent_color::D65_XYZ,
        latent_color::ACES_D60_XYZ,
    )
    .expect("D65->D60 CAT");
    xyz_to_acescg().mul(&d65_to_d60.mul(&srgb_to_xyz())).to_f32()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity_cube_3d(n: usize) -> String {
        let mut s = format!("TITLE \"Identity {n}\"\nLUT_3D_SIZE {n}\nDOMAIN_MIN 0.0 0.0 0.0\nDOMAIN_MAX 1.0 1.0 1.0\n");
        for b in 0..n {
            for g in 0..n {
                for r in 0..n {
                    let rf = r as f32 / (n - 1) as f32;
                    let gf = g as f32 / (n - 1) as f32;
                    let bf = b as f32 / (n - 1) as f32;
                    s.push_str(&format!("{rf:.6} {gf:.6} {bf:.6}\n"));
                }
            }
        }
        s
    }

    #[test]
    fn identity_3d_cube_evaluates_exactly_with_tetrahedral_interpolation() {
        let text = identity_cube_3d(5);
        let lut = Lut::parse_cube(&text, LutColorSpace::DisplaySrgb).unwrap();
        assert_eq!(lut.title.as_deref(), Some("Identity 5"));
        assert_eq!(lut.size(), 5);
        assert_eq!(lut.entry_count(), 125);

        for sample in [
            [0.0, 0.0, 0.0],
            [0.18, 0.18, 0.18],
            [0.37, 0.62, 0.14],
            [0.85, 0.21, 0.93],
            [1.0, 1.0, 1.0],
        ] {
            let out = lut.evaluate(sample);
            for c in 0..3 {
                assert!(
                    (out[c] - sample[c]).abs() < 1e-5,
                    "sample {sample:?} -> {out:?}"
                );
            }
        }
    }

    #[test]
    fn autodesk_3dl_reorders_b_fastest_and_normalises_10bit_cleanly() {
        // 3x3x3 .3dl swapping R and B channels so indexing order is verified rigorously.
        let mut s = String::from("# test 3dl\n0 512 1023\n");
        let vals = [0u32, 512, 1023];
        for &r in &vals {
            for &g in &vals {
                for &b in &vals {
                    // Output = (B, G, R)
                    s.push_str(&format!("{b} {g} {r}\n"));
                }
            }
        }
        let lut = Lut::parse_3dl(&s, LutColorSpace::DisplaySrgb).unwrap();
        assert_eq!(lut.format, LutFormat::Autodesk3dl);
        assert_eq!(lut.size(), 3);
        let out = lut.evaluate([0.8, 0.25, 0.1]);
        assert!((out[0] - 0.1).abs() < 0.01);
        assert!((out[1] - 0.25).abs() < 0.01);
        assert!((out[2] - 0.8).abs() < 0.01);
    }

    #[test]
    fn malformed_cube_and_3dl_files_are_rejected_with_clear_errors() {
        // Truncated 3D cube.
        assert!(Lut::parse_cube("LUT_3D_SIZE 3\n0 0 0\n1 1 1\n", LutColorSpace::DisplaySrgb).is_err());
        // Inverted domain.
        assert!(Lut::parse_cube(
            "LUT_1D_SIZE 2\nDOMAIN_MIN 1.0 0.0 0.0\nDOMAIN_MAX 0.0 1.0 1.0\n0 0 0\n1 1 1\n",
            LutColorSpace::DisplaySrgb
        )
        .is_err());
        // NaN entry.
        assert!(Lut::parse_cube(
            "LUT_1D_SIZE 2\n0 0 0\nNaN 1 1\n",
            LutColorSpace::DisplaySrgb
        )
        .is_err());
        // Non-cube .3dl count.
        assert!(Lut::parse_3dl("0 512 1023\n0 0 0\n1 1 1\n", LutColorSpace::DisplaySrgb).is_err());
        // HDR scene domain rejected when user claims DisplaySrgb.
        assert!(Lut::parse_cube(
            "LUT_1D_SIZE 2\nDOMAIN_MIN 0.0 0.0 0.0\nDOMAIN_MAX 16.0 16.0 16.0\n0 0 0\n1 1 1\n",
            LutColorSpace::DisplaySrgb
        )
        .is_err());
        // Same HDR domain accepted for SceneLinearAp1!
        assert!(Lut::parse_cube(
            "LUT_1D_SIZE 2\nDOMAIN_MIN 0.0 0.0 0.0\nDOMAIN_MAX 16.0 16.0 16.0\n0 0 0\n1 1 1\n",
            LutColorSpace::SceneLinearAp1
        )
        .is_ok());
    }
}
