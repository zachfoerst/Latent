//! Tone curves and Levels for `latent-edit/v2`.
//!
//! Both Levels and Tone Curves operate in a perceptual log-tone domain `t ∈ [0, 1]` spanning
//! `[-8 EV, +4 EV]` around 18% middle grey (`0.18`). Operating in log-luminance means smooth
//! tonal curves work identically on wide-dynamic-range scene-linear RAW data and smart
//! previews without highlight clipping before ACES RRT/ODT.

use serde::de::{SeqAccess, Visitor};
use serde::ser::SerializeSeq;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;

/// Maximum number of control points per curve channel.
pub const MAX_CURVE_POINTS: usize = 16;

/// Size of the baked 1D curve lookup table shared between CPU and GPU.
pub const CURVE_LUT_SIZE: usize = 256;

/// Lower EV bound of the perceptual log-tone domain (relative to 18% grey).
pub const LOG_TONE_MIN_EV: f32 = -8.0;
/// Span in stops of the perceptual log-tone domain (`-8 EV .. +4 EV` = 12 stops).
pub const LOG_TONE_SPAN_EV: f32 = 12.0;
/// Middle grey anchor matching `CONTRAST_PIVOT`.
pub const LOG_TONE_PIVOT: f32 = 0.18;

fn q(v: f32) -> f32 {
    ((v as f64 * 10_000.0).round() / 10_000.0) as f32
}

/// Encode scene-linear light `v > 0` into `[0, 1]` perceptual log-tone space.
#[inline]
pub fn log_encode_tone(v: f32) -> f32 {
    let ev = (v.max(1e-6) / LOG_TONE_PIVOT).log2();
    ((ev - LOG_TONE_MIN_EV) / LOG_TONE_SPAN_EV).clamp(0.0, 1.0)
}

/// Inverse of [`log_encode_tone`]: `[0, 1]` perceptual log-tone back to scene-linear light.
#[inline]
pub fn log_decode_tone(t: f32) -> f32 {
    let ev = t.clamp(0.0, 1.0) * LOG_TONE_SPAN_EV + LOG_TONE_MIN_EV;
    LOG_TONE_PIVOT * ev.exp2()
}

/// Capture One–style input levels in perceptual log-tone space `[0, 1]`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Levels {
    /// Input black point, `0.0..0.98` (default `0.0`).
    pub black: f32,
    /// Midtone gamma, `0.1..5.0` (default `1.0`; `> 1` lifts midtones, `< 1` darkens).
    pub gamma: f32,
    /// Input white point, `0.02..1.0` (default `1.0`, always `>= black + 0.02`).
    pub white: f32,
}

impl Default for Levels {
    fn default() -> Self {
        Levels {
            black: 0.0,
            gamma: 1.0,
            white: 1.0,
        }
    }
}

impl Levels {
    /// Clamp values into safe, non-degenerate ranges and quantise to `1e-4`.
    pub fn sanitised(self) -> Levels {
        let black = if self.black.is_finite() {
            q(self.black.clamp(0.0, 0.98))
        } else {
            0.0
        };
        let white_raw = if self.white.is_finite() {
            self.white.clamp(0.02, 1.0)
        } else {
            1.0
        };
        let white = q(white_raw.max((black + 0.02).min(1.0)));
        let gamma = if self.gamma.is_finite() {
            q(self.gamma.clamp(0.1, 5.0))
        } else {
            1.0
        };
        Levels { black, gamma, white }
    }

    /// True when levels perform no change.
    pub fn is_identity(&self) -> bool {
        *self == Levels::default()
    }

    /// Evaluate levels on a perceptual log-tone value `t ∈ [0, 1]`.
    #[inline]
    pub fn apply_tone(&self, t: f32) -> f32 {
        let span = (self.white - self.black).max(0.02);
        let u = ((t - self.black) / span).clamp(0.0, 1.0);
        if u <= 0.0 {
            0.0
        } else if u >= 1.0 {
            1.0
        } else {
            u.powf(1.0 / self.gamma)
        }
    }
}

/// One tone-curve channel stored as up to [`MAX_CURVE_POINTS`] sorted `[x, y]` knots in `[0, 1]`.
///
/// Serialises on the wire as a plain JSON array `[[0.0, 0.0], ..., [1.0, 1.0]]` while
/// staying `Copy` and heap-free inside `EditParams`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CurveChannel {
    len: u8,
    pts: [[f32; 2]; MAX_CURVE_POINTS],
}

impl Default for CurveChannel {
    fn default() -> Self {
        Self::identity()
    }
}

impl CurveChannel {
    /// Straight identity curve `[(0, 0), (1, 1)]`.
    pub fn identity() -> Self {
        let mut pts = [[0.0, 0.0]; MAX_CURVE_POINTS];
        pts[0] = [0.0, 0.0];
        pts[1] = [1.0, 1.0];
        CurveChannel { len: 2, pts }
    }

    /// Construct from arbitrary `[x, y]` knots, clamping, sorting, deduplicating X, and
    /// ensuring at least 2 valid knots.
    pub fn from_points(input: &[[f32; 2]]) -> Self {
        let mut clean: Vec<[f32; 2]> = input
            .iter()
            .filter(|p| p[0].is_finite() && p[1].is_finite())
            .map(|p| [q(p[0].clamp(0.0, 1.0)), q(p[1].clamp(0.0, 1.0))])
            .collect();
        if clean.len() < 2 {
            return Self::identity();
        }
        clean.sort_by(|a, b| a[0].total_cmp(&b[0]));
        let mut dedup: Vec<[f32; 2]> = Vec::with_capacity(clean.len().min(MAX_CURVE_POINTS));
        for pt in clean {
            if let Some(last) = dedup.last_mut() {
                if (pt[0] - last[0]).abs() < 1e-3 {
                    *last = pt;
                    continue;
                }
            }
            if dedup.len() < MAX_CURVE_POINTS {
                dedup.push(pt);
            }
        }
        if dedup.len() < 2 {
            return Self::identity();
        }
        let mut pts = [[0.0, 0.0]; MAX_CURVE_POINTS];
        for (i, pt) in dedup.iter().enumerate() {
            pts[i] = *pt;
        }
        CurveChannel {
            len: dedup.len() as u8,
            pts,
        }
    }

    /// Active control points in ascending `x` order.
    pub fn points(&self) -> &[[f32; 2]] {
        &self.pts[..(self.len as usize).min(MAX_CURVE_POINTS)]
    }

    /// Return a sanitised copy.
    pub fn sanitised(self) -> Self {
        Self::from_points(self.points())
    }

    /// True when this channel is the exact identity line `y = x`.
    pub fn is_identity(&self) -> bool {
        let pts = self.points();
        pts.len() >= 2
            && pts[0][0] == 0.0
            && pts[0][1] == 0.0
            && pts[pts.len() - 1][0] == 1.0
            && pts[pts.len() - 1][1] == 1.0
            && pts.iter().all(|p| (p[0] - p[1]).abs() < 1e-4)
    }

    /// Bake this channel into a 256-entry LUT using Fritsch-Carlson monotone cubic Hermite
    /// interpolation (zero overshoot/ringing on monotone segments).
    pub fn bake_lut(&self) -> [f32; CURVE_LUT_SIZE] {
        let mut lut = [0.0f32; CURVE_LUT_SIZE];
        if self.is_identity() {
            for (i, v) in lut.iter_mut().enumerate() {
                *v = i as f32 / (CURVE_LUT_SIZE - 1) as f32;
            }
            return lut;
        }
        let pts = self.points();
        let n = pts.len();
        let mut d = [0.0f32; MAX_CURVE_POINTS];
        let mut h = [0.0f32; MAX_CURVE_POINTS];
        for i in 0..n - 1 {
            h[i] = (pts[i + 1][0] - pts[i][0]).max(1e-5);
            d[i] = (pts[i + 1][1] - pts[i][1]) / h[i];
        }
        let mut m = [0.0f32; MAX_CURVE_POINTS];
        m[0] = d[0];
        m[n - 1] = d[n - 2];
        for i in 1..n - 1 {
            if d[i - 1] * d[i] <= 0.0 {
                m[i] = 0.0;
            } else {
                m[i] = 0.5 * (d[i - 1] + d[i]);
            }
        }
        // Fritsch-Carlson monotonicity constraint on tangents.
        for i in 0..n - 1 {
            if d[i].abs() < 1e-6 {
                m[i] = 0.0;
                m[i + 1] = 0.0;
            } else {
                let a = m[i] / d[i];
                let b = m[i + 1] / d[i];
                let r2 = a * a + b * b;
                if r2 > 9.0 {
                    let tau = 3.0 / r2.sqrt();
                    m[i] = tau * a * d[i];
                    m[i + 1] = tau * b * d[i];
                }
            }
        }

        for (idx, out) in lut.iter_mut().enumerate() {
            let x = idx as f32 / (CURVE_LUT_SIZE - 1) as f32;
            if x <= pts[0][0] {
                *out = pts[0][1].clamp(0.0, 1.0);
                continue;
            }
            if x >= pts[n - 1][0] {
                *out = pts[n - 1][1].clamp(0.0, 1.0);
                continue;
            }
            let mut seg = 0;
            while seg + 1 < n - 1 && x > pts[seg + 1][0] {
                seg += 1;
            }
            let t = ((x - pts[seg][0]) / h[seg]).clamp(0.0, 1.0);
            let t2 = t * t;
            let t3 = t2 * t;
            let h00 = 2.0 * t3 - 3.0 * t2 + 1.0;
            let h10 = t3 - 2.0 * t2 + t;
            let h01 = -2.0 * t3 + 3.0 * t2;
            let h11 = t3 - t2;
            let y = h00 * pts[seg][1]
                + h10 * h[seg] * m[seg]
                + h01 * pts[seg + 1][1]
                + h11 * h[seg] * m[seg + 1];
            *out = y.clamp(0.0, 1.0);
        }
        lut
    }
}

impl Serialize for CurveChannel {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let pts = self.points();
        let mut seq = serializer.serialize_seq(Some(pts.len()))?;
        for pt in pts {
            seq.serialize_element(&[
                (pt[0] as f64 * 10_000.0).round() / 10_000.0,
                (pt[1] as f64 * 10_000.0).round() / 10_000.0,
            ])?;
        }
        seq.end()
    }
}

impl<'de> Deserialize<'de> for CurveChannel {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct CurveVisitor;
        impl<'de> Visitor<'de> for CurveVisitor {
            type Value = CurveChannel;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an array of [x, y] curve control points")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<CurveChannel, A::Error> {
                let mut pts = Vec::new();
                while let Some(pt) = seq.next_element::<[f32; 2]>()? {
                    pts.push(pt);
                }
                Ok(CurveChannel::from_points(&pts))
            }
        }
        deserializer.deserialize_seq(CurveVisitor)
    }
}

/// Complete Luma + RGB tone curve set.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ToneCurve {
    /// Master luminance curve (hue-preserving).
    pub luma: CurveChannel,
    /// Red channel curve.
    pub red: CurveChannel,
    /// Green channel curve.
    pub green: CurveChannel,
    /// Blue channel curve.
    pub blue: CurveChannel,
}

impl ToneCurve {
    /// Sanitise every channel.
    pub fn sanitised(self) -> Self {
        ToneCurve {
            luma: self.luma.sanitised(),
            red: self.red.sanitised(),
            green: self.green.sanitised(),
            blue: self.blue.sanitised(),
        }
    }

    /// True when all four channels are identity.
    pub fn is_identity(&self) -> bool {
        self.luma.is_identity()
            && self.red.is_identity()
            && self.green.is_identity()
            && self.blue.is_identity()
    }

    /// True when any of R, G, or B curves is non-identity.
    pub fn has_rgb_curves(&self) -> bool {
        !self.red.is_identity() || !self.green.is_identity() || !self.blue.is_identity()
    }

    /// Bake all four channels into packed `[luma, r, g, b]` LUT entries (ready for GPU upload).
    pub fn bake_packed_lut(&self) -> [[f32; 4]; CURVE_LUT_SIZE] {
        let l = self.luma.bake_lut();
        let r = self.red.bake_lut();
        let g = self.green.bake_lut();
        let b = self.blue.bake_lut();
        let mut out = [[0.0f32; 4]; CURVE_LUT_SIZE];
        for i in 0..CURVE_LUT_SIZE {
            out[i] = [l[i], r[i], g[i], b[i]];
        }
        out
    }
}

/// Linearly interpolate one channel `ch` (`0=luma, 1=r, 2=g, 3=b`) from a baked curve LUT.
#[inline]
pub fn sample_curve_lut(lut: &[[f32; 4]; CURVE_LUT_SIZE], ch: usize, x: f32) -> f32 {
    let f = x.clamp(0.0, 1.0) * (CURVE_LUT_SIZE - 1) as f32;
    let i = (f as usize).min(CURVE_LUT_SIZE - 2);
    let frac = f - i as f32;
    lut[i][ch] + (lut[i + 1][ch] - lut[i][ch]) * frac
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fritsch_carlson_s_curve_is_strictly_monotone_without_overshoot() {
        let ch = CurveChannel::from_points(&[[0.0, 0.0], [0.25, 0.15], [0.75, 0.85], [1.0, 1.0]]);
        let lut = ch.bake_lut();
        assert!((lut[0] - 0.0).abs() < 1e-5);
        assert!((lut[CURVE_LUT_SIZE - 1] - 1.0).abs() < 1e-5);
        for i in 1..CURVE_LUT_SIZE {
            assert!(
                lut[i] >= lut[i - 1] - 1e-6,
                "curve decreased at {i}: {} < {}",
                lut[i],
                lut[i - 1]
            );
            assert!(lut[i] <= 1.0 && lut[i] >= 0.0);
        }
    }

    #[test]
    fn log_tone_round_trips_inside_range() {
        for ev in [-7.5f32, -4.0, -1.0, 0.0, 1.5, 3.5] {
            let y = LOG_TONE_PIVOT * ev.exp2();
            let t = log_encode_tone(y);
            let y2 = log_decode_tone(t);
            assert!((y2 - y).abs() / y < 1e-5, "ev={ev}: {y} -> {t} -> {y2}");
        }
    }

    #[test]
    fn levels_clamps_degenerate_white_above_black() {
        let lv = Levels { black: 0.7, gamma: 1.5, white: 0.5 }.sanitised();
        assert!(lv.white >= lv.black + 0.02 - 1e-4);
    }
}
