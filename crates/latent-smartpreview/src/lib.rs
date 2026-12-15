//! The Latent smart preview format, `.lsp`.
//!
//! A smart preview is a **downsampled scene-linear ACEScg** image, not a rendered picture:
//! the same light the desktop renderer starts from, before white balance, exposure, tone
//! curve or display encoding. That is what lets the phone make RAW-like exposure and white
//! balance edits offline (spec §10). See `docs/decisions/0003-smart-preview-format.md` for
//! resolution, precision, size measurements and limitations.
//!
//! ## Container
//!
//! ```text
//! offset  size  field
//! 0       8     magic  "LATENTSP"
//! 8       4     u32 LE format version (1)
//! 12      4     u32 LE metadata length M
//! 16      M     metadata, UTF-8 JSON (`Metadata`)
//! 16+M    8     u64 LE payload length P
//! 24+M    P     payload (encoding from metadata)
//! ```
//!
//! ## Payload encodings
//!
//! - **`f16q-med-zigzag-deflate/v1`** (near-lossless): IEEE binary16 with mantissa rounding,
//!   MED predictor, zigzag, DEFLATE. Worst-case relative error ≈ 0.24 % (~0.0035 stops) at
//!   the default 8-bit mantissa. Still readable; new shares default to v2.
//! - **`log2q-haar-deflate/v1`** (lossy, default): signed log₂ of scene-linear samples, integer
//!   Haar DWT with band-wise quantisation, MED/zigzag, DEFLATE. Typical error ~0.02–0.05 stops;
//!   targets ~1–3 MB at 2048 px.
//!
//! Unknown container versions or encodings are refused (`Error::Unsupported`), never guessed.
//! `payload_blake3` is the BLAKE3 of the reconstructed little-endian f16 interleaved RGB,
//! checked on every read.

#![deny(missing_docs)]
#![warn(clippy::all)]

mod v1;
mod v2;

use serde::{Deserialize, Serialize};
use std::fmt;

/// File magic.
pub const MAGIC: &[u8; 8] = b"LATENTSP";
/// Container version written by this build.
pub const FORMAT_VERSION: u32 = 1;
/// Near-lossless v1 payload encoding (still decoded; opt-in on write via [`SourceInfo::force_v1`]).
pub const ENCODING_V1: &str = "f16q-med-zigzag-deflate/v1";
/// Lossy v2 payload encoding (default for new files).
pub const ENCODING_V2: &str = "log2q-haar-deflate/v1";
/// Payload encoding written by [`encode`] / [`encode_exact`] unless [`SourceInfo::force_v1`].
pub const ENCODING: &str = ENCODING_V2;
/// Default mantissa precision for v1 (bits kept of binary16's 10).
pub const DEFAULT_MANTISSA_BITS: u8 = 8;
/// Default long edge in pixels.
pub const DEFAULT_LONG_EDGE: u32 = 2048;
/// Default log₂ quantiser resolution for v2 (steps per stop). 48 → 1/48 stop ≈ 0.021 stops
/// of quantisation grain before DWT (≈ 1.4 % relative per step at midtones).
pub const DEFAULT_LOG_STEPS_PER_STOP: u16 = 48;
/// Default detail-band quantisation multiplier for v2. `1` keeps the Haar reversible (log quant
/// only); values ≥2 enable band quantisation for smaller files at the cost of chroma edges.
pub const DEFAULT_DETAIL_QSTEP: u16 = 1;
/// Default Haar decomposition depth for v2.
pub const DEFAULT_DWT_LEVELS: u8 = 5;
/// Log domain floor in stops (2^LOG_MIN_STOP). Deep enough that near-black chroma in
/// saturated hues (often ≪ 2^-16 after demosaic) is not lifted into mid-shadows.
pub const LOG_MIN_STOP: f32 = -28.0;
/// Log domain span in stops (covers up to 2^(LOG_MIN_STOP + LOG_SPAN_STOPS) = 2^16).
pub const LOG_SPAN_STOPS: f32 = 44.0;
/// Refuse to read metadata larger than this (defence against malformed files).
const MAX_METADATA: u32 = 1 << 20;
/// Refuse images larger than this many pixels (16384²).
const MAX_PIXELS: u64 = 1 << 28;

/// Everything about the proxy except its pixels.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Metadata {
    /// Always "latent-smart-preview".
    pub format: String,
    /// Payload encoding, [`ENCODING_V1`] or [`ENCODING_V2`].
    pub encoding: String,
    /// Stable asset id (the desktop catalog's photo id, 32 hex chars).
    pub asset_id: String,
    /// Proxy width.
    pub width: u32,
    /// Proxy height.
    pub height: u32,
    /// Oriented size of the decoded original.
    pub source_width: u32,
    /// Oriented size of the decoded original.
    pub source_height: u32,
    /// Working-space name, e.g. "ACEScg (AP1, D60) scene-linear".
    pub working_space: String,
    /// Working-space conversion version, e.g. "latent-working/v1".
    pub working_space_version: String,
    /// Reference white measured on the **full-resolution** working image, so exposure 0 on
    /// the phone matches exposure 0 on the desktop.
    pub reference_white: f32,
    /// Minimum and maximum scene-linear sample in the proxy (after reconstruction).
    pub scene_range: [f32; 2],
    /// BLAKE3 of the original file's bytes (hex).
    pub source_content_hash: String,
    /// Original file name (no directory).
    pub source_file_name: String,
    /// Camera string.
    pub camera: String,
    /// Lens string, may be empty.
    pub lens: String,
    /// ISO.
    pub iso: f32,
    /// Shutter, seconds.
    pub shutter_seconds: f32,
    /// f-number.
    pub aperture: f32,
    /// Focal length, mm.
    pub focal_length_mm: f32,
    /// Capture time, Unix seconds, if recorded.
    pub capture_time_unix: Option<i64>,
    /// How the scene-linear data was produced (decoder + settings), for provenance.
    pub produced_by: String,
    /// Mantissa bits kept for v1 (7..=10; 10 = lossless binary16). Zero on v2 files.
    pub mantissa_bits: u8,
    /// Estimated as-shot correlated colour temperature (Kelvin) from camera WB multipliers,
    /// for display labelling only; absent when the original has no usable WB metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_shot_kelvin: Option<f64>,
    /// BLAKE3 of the reconstructed f16 data.
    pub payload_blake3: String,
    /// v2: log₂ quantiser steps per stop. Absent on v1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_steps_per_stop: Option<u16>,
    /// v2: detail-band quantisation multiplier. Absent on v1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail_qstep: Option<u16>,
    /// v2: Haar decomposition levels. Absent on v1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dwt_levels: Option<u8>,
}

/// A decoded smart preview.
#[derive(Clone, Debug)]
pub struct SmartPreview {
    /// Metadata.
    pub meta: Metadata,
    /// Scene-linear ACEScg interleaved RGB, widened from f16 to f32.
    pub data: Vec<f32>,
}

/// Errors reading or writing a smart preview.
#[derive(Debug)]
pub enum Error {
    /// Not a smart preview, or truncated/corrupt.
    Malformed(String),
    /// A newer or unknown container/encoding version.
    Unsupported(String),
    /// Integrity hash mismatch.
    Corrupt(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Malformed(s) => write!(f, "malformed smart preview: {s}"),
            Error::Unsupported(s) => write!(f, "unsupported smart preview: {s}"),
            Error::Corrupt(s) => write!(f, "corrupt smart preview: {s}"),
        }
    }
}
impl std::error::Error for Error {}

/// Convert f32 to IEEE binary16 bits, round to nearest even; overflow saturates to ±inf,
/// NaN stays NaN.
pub fn f32_to_f16(v: f32) -> u16 {
    let x = v.to_bits();
    let sign = ((x >> 16) & 0x8000) as u16;
    let exp = ((x >> 23) & 0xff) as i32;
    let mant = x & 0x7f_ffff;
    if exp == 0xff {
        return sign | 0x7c00 | if mant != 0 { 0x200 } else { 0 };
    }
    let e = exp - 127 + 15;
    if e >= 0x1f {
        return sign | 0x7c00;
    }
    if e <= 0 {
        if e < -10 {
            return sign;
        }
        let m = mant | 0x80_0000;
        let shift = (14 - e) as u32;
        let half = 1u32 << (shift - 1);
        let rest = m & ((1 << shift) - 1);
        let mut r = m >> shift;
        if rest > half || (rest == half && (r & 1) == 1) {
            r += 1;
        }
        return sign | r as u16;
    }
    let mut r = ((e as u32) << 10) | (mant >> 13);
    let rest = mant & 0x1fff;
    if rest > 0x1000 || (rest == 0x1000 && (r & 1) == 1) {
        r += 1;
    }
    sign | r as u16
}

/// Convert IEEE binary16 bits to f32 (exact).
pub fn f16_to_f32(h: u16) -> f32 {
    let sign = ((h & 0x8000) as u32) << 16;
    let exp = ((h >> 10) & 0x1f) as u32;
    let mant = (h & 0x3ff) as u32;
    let bits = if exp == 0 {
        if mant == 0 {
            sign
        } else {
            let mut e = 127 - 15 + 1;
            let mut m = mant;
            while m & 0x400 == 0 {
                m <<= 1;
                e -= 1;
            }
            sign | ((e as u32) << 23) | ((m & 0x3ff) << 13)
        }
    } else if exp == 0x1f {
        sign | 0x7f80_0000 | (mant << 13)
    } else {
        sign | ((exp + 127 - 15) << 23) | (mant << 13)
    };
    f32::from_bits(bits)
}

pub(crate) fn le_bytes(h: &[u16]) -> Vec<u8> {
    h.iter().flat_map(|v| v.to_le_bytes()).collect()
}

/// Inputs for [`encode`], apart from pixels.
#[derive(Clone, Debug, Default)]
pub struct SourceInfo {
    /// Asset id.
    pub asset_id: String,
    /// See [`Metadata::reference_white`].
    pub reference_white: f32,
    /// See [`Metadata::source_content_hash`].
    pub source_content_hash: String,
    /// See [`Metadata::source_file_name`].
    pub source_file_name: String,
    /// Camera.
    pub camera: String,
    /// Lens.
    pub lens: String,
    /// ISO.
    pub iso: f32,
    /// Shutter.
    pub shutter_seconds: f32,
    /// Aperture.
    pub aperture: f32,
    /// Focal length.
    pub focal_length_mm: f32,
    /// Capture time.
    pub capture_time_unix: Option<i64>,
    /// Provenance.
    pub produced_by: String,
    /// Working-space name.
    pub working_space: String,
    /// Working-space version.
    pub working_space_version: String,
    /// Mantissa precision for v1; 0 means [`DEFAULT_MANTISSA_BITS`]. Ignored for v2.
    pub mantissa_bits: u8,
    /// Estimated as-shot colour temperature in Kelvin, if available.
    pub as_shot_kelvin: Option<f64>,
    /// When true, write [`ENCODING_V1`] instead of the default lossy v2.
    pub force_v1: bool,
    /// v2 log steps per stop; 0 means [`DEFAULT_LOG_STEPS_PER_STOP`].
    pub log_steps_per_stop: u16,
    /// v2 detail quantisation; 0 means [`DEFAULT_DETAIL_QSTEP`].
    pub detail_qstep: u16,
    /// v2 DWT levels; 0 means [`DEFAULT_DWT_LEVELS`].
    pub dwt_levels: u8,
}

/// Downsample a full-resolution scene-linear image (box filter) to at most `long_edge`
/// on its longer side and encode it. Never upsamples. Writes the default encoding (v2)
/// unless [`SourceInfo::force_v1`] is set.
pub fn encode(full: &[f32], width: u32, height: u32, long_edge: u32, info: &SourceInfo) -> Result<Vec<u8>, Error> {
    if width == 0 || height == 0 || full.len() != width as usize * height as usize * 3 {
        return Err(Error::Malformed("source geometry does not match its buffer".into()));
    }
    let s = (long_edge as f32 / width.max(height) as f32).min(1.0);
    let (w, h) = (((width as f32 * s).round() as u32).max(1), ((height as f32 * s).round() as u32).max(1));
    let small = latent_edit::render::resample_region(full, width, height, (0.0, 0.0, width as f32, height as f32), w, h);
    encode_exact(&small, w, h, width, height, info)
}

/// Encode an already-sized scene-linear image with the default encoding (v2), or v1 when
/// [`SourceInfo::force_v1`] is set.
pub fn encode_exact(data: &[f32], w: u32, h: u32, source_w: u32, source_h: u32, info: &SourceInfo) -> Result<Vec<u8>, Error> {
    let (meta, payload, _) = if info.force_v1 {
        v1::encode_exact(data, w, h, source_w, source_h, info)?
    } else {
        v2::encode_exact(data, w, h, source_w, source_h, info)?
    };
    wrap(meta, payload)
}

/// Encode with the near-lossless v1 payload (test / comparison helper).
pub fn encode_exact_v1(data: &[f32], w: u32, h: u32, source_w: u32, source_h: u32, info: &SourceInfo) -> Result<Vec<u8>, Error> {
    let mut info = info.clone();
    info.force_v1 = true;
    encode_exact(data, w, h, source_w, source_h, &info)
}

fn wrap(meta: Metadata, payload: Vec<u8>) -> Result<Vec<u8>, Error> {
    let meta_json = serde_json::to_vec(&meta).map_err(|e| Error::Malformed(e.to_string()))?;
    let mut out = Vec::with_capacity(24 + meta_json.len() + payload.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
    out.extend_from_slice(&(meta_json.len() as u32).to_le_bytes());
    out.extend_from_slice(&meta_json);
    out.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    out.extend_from_slice(&payload);
    Ok(out)
}

/// Read only the metadata (cheap; no decompression).
pub fn read_metadata(bytes: &[u8]) -> Result<Metadata, Error> {
    Ok(split(bytes)?.0)
}

fn split(bytes: &[u8]) -> Result<(Metadata, &[u8]), Error> {
    if bytes.len() < 24 || &bytes[..8] != MAGIC {
        return Err(Error::Malformed("missing LATENTSP magic".into()));
    }
    let version = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
    if version != FORMAT_VERSION {
        return Err(Error::Unsupported(format!(
            "container version {version}, this build reads {FORMAT_VERSION}"
        )));
    }
    let m = u32::from_le_bytes(bytes[12..16].try_into().unwrap());
    if m > MAX_METADATA || bytes.len() < 24 + m as usize {
        return Err(Error::Malformed("metadata length out of range".into()));
    }
    let meta: Metadata = serde_json::from_slice(&bytes[16..16 + m as usize])
        .map_err(|e| Error::Malformed(e.to_string()))?;
    if meta.encoding != ENCODING_V1 && meta.encoding != ENCODING_V2 {
        return Err(Error::Unsupported(format!("payload encoding `{}`", meta.encoding)));
    }
    if meta.width == 0 || meta.height == 0 || (meta.width as u64 * meta.height as u64) > MAX_PIXELS {
        return Err(Error::Malformed("image size out of range".into()));
    }
    let off = 16 + m as usize;
    let p = u64::from_le_bytes(bytes[off..off + 8].try_into().unwrap());
    if (bytes.len() - off - 8) as u64 != p {
        return Err(Error::Malformed(format!(
            "payload is {} bytes, header says {p}",
            bytes.len() - off - 8
        )));
    }
    Ok((meta, &bytes[off + 8..]))
}

/// Decode a complete smart preview, verifying its integrity hash. Accepts v1 and v2
/// encodings; refuses unknown encodings.
pub fn decode(bytes: &[u8]) -> Result<SmartPreview, Error> {
    let (meta, payload) = split(bytes)?;
    let halves = match meta.encoding.as_str() {
        ENCODING_V1 => v1::decode_payload(&meta, payload)?,
        ENCODING_V2 => v2::decode_payload(&meta, payload)?,
        other => {
            return Err(Error::Unsupported(format!("payload encoding `{other}`")));
        }
    };
    let hash = blake3::hash(&le_bytes(&halves)).to_hex().to_string();
    if hash != meta.payload_blake3 {
        return Err(Error::Corrupt("payload hash does not match metadata".into()));
    }
    let data = halves.into_iter().map(f16_to_f32).collect();
    Ok(SmartPreview { meta, data })
}

impl SmartPreview {
    /// Borrow as a renderer input.
    pub fn scene(&self) -> latent_edit::SceneImage<'_> {
        latent_edit::SceneImage {
            width: self.meta.width,
            height: self.meta.height,
            data: &self.data,
            reference_white: self.meta.reference_white,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn f16_conversion_matches_known_values_and_round_trips() {
        assert_eq!(f32_to_f16(1.0), 0x3c00);
        assert_eq!(f32_to_f16(-2.0), 0xc000);
        assert_eq!(f32_to_f16(65504.0), 0x7bff);
        assert_eq!(f32_to_f16(1e6), 0x7c00);
        assert_eq!(f32_to_f16(5.960_464_5e-8), 0x0001);
        assert!(f16_to_f32(f32_to_f16(f32::NAN)).is_nan());
        for h in 0u16..=0xffff {
            let f = f16_to_f32(h);
            if f.is_nan() {
                continue;
            }
            assert_eq!(f32_to_f16(f), h, "round trip of {h:#06x}");
        }
        for i in 1..2000 {
            let v = i as f32 * 0.000731;
            let r = f16_to_f32(f32_to_f16(v));
            assert!(((r - v) / v).abs() <= 1.0 / 2048.0 + 1e-7, "{v} -> {r}");
        }
    }

    fn info() -> SourceInfo {
        SourceInfo {
            asset_id: "00".repeat(16),
            reference_white: 0.8,
            working_space: "ACEScg".into(),
            mantissa_bits: 10,
            force_v1: true,
            ..Default::default()
        }
    }

    fn info_v2() -> SourceInfo {
        SourceInfo {
            asset_id: "00".repeat(16),
            reference_white: 0.8,
            working_space: "ACEScg".into(),
            force_v1: false,
            ..Default::default()
        }
    }

    #[test]
    fn default_precision_bounds_relative_error_and_keeps_huge_and_negative_values() {
        let (w, h) = (64u32, 48u32);
        let data: Vec<f32> = (0..w * h * 3)
            .map(|i| match i % 5 {
                0 => -0.03,
                1 => 60000.0,
                _ => 1e-4 + (i as f32 * 0.013).sin().abs() * 3.0,
            })
            .collect();
        let inf = SourceInfo {
            mantissa_bits: 0,
            force_v1: true,
            ..info()
        };
        let sp = decode(&encode_exact(&data, w, h, w, h, &inf).unwrap()).unwrap();
        assert_eq!(sp.meta.mantissa_bits, DEFAULT_MANTISSA_BITS);
        assert_eq!(sp.meta.encoding, ENCODING_V1);
        for (a, b) in data.iter().zip(&sp.data) {
            assert!(b.is_finite(), "{a} became {b}");
            assert!(
                ((a - b) / a).abs() <= 1.0 / 512.0 + 1.0 / 2048.0,
                "{a} -> {b}"
            );
        }
    }

    #[test]
    fn encode_decode_v1_is_lossless_wrt_f16_and_preserves_out_of_range_values() {
        let (w, h) = (37u32, 23u32);
        let data: Vec<f32> = (0..w * h * 3)
            .map(|i| ((i as f32 * 0.37).sin() * 1.6) - 0.1)
            .collect();
        let bytes = encode_exact(&data, w, h, w * 4, h * 4, &info()).unwrap();
        let sp = decode(&bytes).unwrap();
        assert_eq!(sp.meta.encoding, ENCODING_V1);
        assert_eq!((sp.meta.width, sp.meta.height, sp.meta.source_width), (w, h, w * 4));
        for (a, b) in data.iter().zip(&sp.data) {
            assert_eq!(f32_to_f16(*a), f32_to_f16(*b));
        }
        assert!(
            sp.meta.scene_range[0] < 0.0 && sp.meta.scene_range[1] > 1.0,
            "{:?}",
            sp.meta.scene_range
        );
        assert_eq!(read_metadata(&bytes).unwrap(), sp.meta);
    }

    #[test]
    fn encode_decode_v2_round_trips_with_bounded_stop_error() {
        let (w, h) = (64u32, 48u32);
        let data: Vec<f32> = (0..w * h * 3)
            .map(|i| match i % 11 {
                0 => -0.02, // demosaic-like ringing; sign must survive
                _ => 1e-4 + (i as f32 * 0.013).sin().abs() * 3.0 + (i % 7) as f32 * 0.05,
            })
            .collect();
        let bytes = encode_exact(&data, w, h, w, h, &info_v2()).unwrap();
        let sp = decode(&bytes).unwrap();
        assert_eq!(sp.meta.encoding, ENCODING_V2);
        assert_eq!(sp.meta.log_steps_per_stop, Some(DEFAULT_LOG_STEPS_PER_STOP));
        assert!(sp.data.iter().any(|v| *v < 0.0), "expected preserved negatives");
        let mut worst_stops = 0.0f32;
        let mut sum_stops = 0.0f64;
        let mut n = 0u64;
        for (a, b) in data.iter().zip(&sp.data) {
            assert!(b.is_finite(), "{a} -> {b}");
            if a.abs() > 1e-3 {
                let stops = (a.abs() / b.abs().max(1e-30)).log2().abs();
                worst_stops = worst_stops.max(stops);
                sum_stops += stops as f64;
                n += 1;
                if *a < 0.0 {
                    assert!(*b < 0.0, "sign flipped: {a} -> {b}");
                }
            }
        }
        let mean_stops = sum_stops / n as f64;
        // Log quant alone is ~1/48 stop; DWT detail quant adds more on edges.
        assert!(
            mean_stops < 0.08 && worst_stops < 0.40,
            "mean {mean_stops:.4} stops, worst {worst_stops:.4}"
        );
    }

    #[test]
    fn default_encode_writes_v2() {
        let data = vec![0.25f32; 16 * 16 * 3];
        let sp = decode(&encode_exact(&data, 16, 16, 16, 16, &info_v2()).unwrap()).unwrap();
        assert_eq!(sp.meta.encoding, ENCODING_V2);
        assert_eq!(ENCODING, ENCODING_V2);
    }

    #[test]
    fn unknown_encoding_is_refused() {
        let data = vec![0.25f32; 16 * 16 * 3];
        let mut bytes = encode_exact(&data, 16, 16, 16, 16, &info_v2()).unwrap();
        // Patch the JSON metadata encoding field.
        let meta_len = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
        let meta_slice = &mut bytes[16..16 + meta_len];
        let mut meta: Metadata = serde_json::from_slice(meta_slice).unwrap();
        meta.encoding = "nope-not-a-codec/v9".into();
        let new_json = serde_json::to_vec(&meta).unwrap();
        let payload = bytes[16 + meta_len + 8..].to_vec();
        let mut out = Vec::new();
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
        out.extend_from_slice(&(new_json.len() as u32).to_le_bytes());
        out.extend_from_slice(&new_json);
        out.extend_from_slice(&(payload.len() as u64).to_le_bytes());
        out.extend_from_slice(&payload);
        assert!(matches!(decode(&out), Err(Error::Unsupported(_))));
    }

    #[test]
    fn corruption_and_truncation_are_detected() {
        let data = vec![0.25f32; 16 * 16 * 3];
        let mut bytes = encode_exact(&data, 16, 16, 16, 16, &info()).unwrap();
        assert!(matches!(decode(&bytes[..bytes.len() - 3]), Err(Error::Malformed(_))));
        let last = bytes.len() - 1;
        bytes[last] ^= 0x5a;
        assert!(decode(&bytes).is_err());
        assert!(matches!(
            decode(b"NOTAPREVIEW-at-all-really"),
            Err(Error::Malformed(_))
        ));
        let mut v2 = encode_exact(&data, 16, 16, 16, 16, &info()).unwrap();
        v2[8] = 2;
        assert!(matches!(decode(&v2), Err(Error::Unsupported(_))));
    }

    #[test]
    fn encode_downsamples_to_the_long_edge() {
        let data = vec![0.5f32; 400 * 300 * 3];
        let sp = decode(&encode(&data, 400, 300, 100, &info_v2()).unwrap()).unwrap();
        assert_eq!((sp.meta.width, sp.meta.height), (100, 75));
        assert!(sp.data.iter().all(|v| (*v - 0.5).abs() < 0.05));
    }

    #[test]
    fn as_shot_kelvin_round_trips_and_sanitises() {
        let data = vec![0.25f32; 16 * 16 * 3];
        let with_k = SourceInfo {
            as_shot_kelvin: Some(5480.0),
            ..info_v2()
        };
        let sp = decode(&encode_exact(&data, 16, 16, 16, 16, &with_k).unwrap()).unwrap();
        assert_eq!(sp.meta.as_shot_kelvin, Some(5480.0));

        let invalid = SourceInfo {
            as_shot_kelvin: Some(-100.0),
            ..info_v2()
        };
        let sp2 = decode(&encode_exact(&data, 16, 16, 16, 16, &invalid).unwrap()).unwrap();
        assert_eq!(sp2.meta.as_shot_kelvin, None);
    }

    /// Photographic-like frame: smooth tone, soft chroma, sparse edges, mild correlated grain.
    fn photo_like(w: u32, h: u32) -> Vec<f32> {
        let mut data = vec![0f32; (w * h * 3) as usize];
        for y in 0..h {
            for x in 0..w {
                let fx = x as f32 / w as f32;
                let fy = y as f32 / h as f32;
                let base = 0.02 + 0.5 * fx + 0.28 * (1.0 + (fy * 2.2).sin()) * 0.5;
                let edge = if (x + y) % 110 < 2 { 0.45 } else { 0.0 };
                // Mild low-frequency grain (not white): averages out under Haar.
                let grain = ((x / 3 + y / 2) as f32 * 0.17).sin() * 0.03;
                let chroma = (fx - 0.5) * 0.04;
                let v = (base + edge + grain).max(1e-5);
                let i = ((y * w + x) * 3) as usize;
                data[i] = (v * (1.06 + chroma)).max(1e-5);
                data[i + 1] = v;
                data[i + 2] = (v * (0.94 - chroma)).max(1e-5);
            }
        }
        data
    }

    #[test]
    fn v2_is_much_smaller_than_v1_at_2048() {
        let (w, h) = (2048u32, 1365u32);
        let data = photo_like(w, h);
        let v1 = encode_exact(&data, w, h, w, h, &info()).unwrap();
        let v2 = encode_exact(&data, w, h, w, h, &info_v2()).unwrap();
        let v1_mb = v1.len() as f64 / (1024.0 * 1024.0);
        let v2_mb = v2.len() as f64 / (1024.0 * 1024.0);
        println!("2048×1365 synthetic: v1={v1_mb:.2} MB, v2={v2_mb:.2} MB");
        assert!(
            v2.len() < v1.len() * 85 / 100,
            "v2 ({v2_mb:.2} MB) should be under 85% of v1 ({v1_mb:.2} MB) on this fixture"
        );
        // Upper bound is the product goal (1–3 MB on real RW2; smoother synthetic may be smaller).
        assert!(
            v2_mb <= 3.0,
            "v2 size {v2_mb:.2} MB exceeds 3.0 MB upper target on this fixture"
        );
    }

}
