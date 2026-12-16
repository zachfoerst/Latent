//! The Latent smart preview format, `.lsp` (container version 1).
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
//! 24+M    P     payload (encoding named in metadata)
//! ```
//!
//! ## Default payload `log-med-zigzag-deflate/v1` (P3-7)
//!
//! Soft-log → uniform stop quantiser → MED/zigzag → DEFLATE. Targets **1–3 MB** at
//! 2048 px while keeping ~0.5 % relative error in the midtones (see the decision record).
//!
//! ## Legacy payload `f16q-med-zigzag-deflate/v1`
//!
//! Half-float with optional mantissa rounding, MED/zigzag, DEFLATE. Still decoded; write it
//! with [`SourceInfo::force_v1`].

#![deny(missing_docs)]
#![warn(clippy::all)]

mod lossy;

use serde::{Deserialize, Serialize};
use std::fmt;

pub use lossy::{haar_levels_for, log_to_scene, scene_to_log, DEFAULT_UNITS_PER_STOP};

/// File magic.
pub const MAGIC: &[u8; 8] = b"LATENTSP";
/// Container version written by this build.
pub const FORMAT_VERSION: u32 = 1;
/// Default (lossy) payload encoding identifier.
pub const ENCODING: &str = "log-med-zigzag-deflate/v1";
/// Alias of [`ENCODING`].
pub const ENCODING_LOSSY: &str = ENCODING;
/// Legacy near-lossless half-float encoding (still decoded).
pub const ENCODING_V1: &str = "f16q-med-zigzag-deflate/v1";
/// Default mantissa precision for the legacy encoding (bits kept of binary16's 10).
pub const DEFAULT_MANTISSA_BITS: u8 = 8;
/// Default long edge in pixels.
pub const DEFAULT_LONG_EDGE: u32 = 2048;
/// Refuse to read metadata larger than this (defence against malformed files).
pub(crate) const MAX_METADATA: u32 = 1 << 20;
/// Refuse images larger than this many pixels (16384²).
pub(crate) const MAX_PIXELS: u64 = 1 << 28;

/// Everything about the proxy except its pixels.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Metadata {
    /// Always "latent-smart-preview".
    pub format: String,
    /// Payload encoding, [`ENCODING`].
    pub encoding: String,
    /// Stable asset id (the desktop catalog's photo id, 32 hex chars).
    pub asset_id: String,
    /// Proxy width (logical / display size).
    pub width: u32,
    /// Proxy height (logical / display size).
    pub height: u32,
    /// Reserved storage width (lossy drafts); 0 means same as [`Self::width`].
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub storage_width: u32,
    /// Reserved storage height (lossy drafts); 0 means same as [`Self::height`].
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub storage_height: u32,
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
    /// Minimum and maximum scene-linear sample in the proxy.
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
    /// Mantissa bits kept for [`ENCODING_V1`] (7..=10; 10 = lossless binary16). Zero for lossy.
    pub mantissa_bits: u8,
    /// Log-domain units per stop for [`ENCODING_LOSSY`]. Zero for the legacy encoding.
    #[serde(default, skip_serializing_if = "is_zero_u16")]
    pub units_per_stop: u16,
    /// Unused by the current lossy codec (0). Kept so older drafts remain readable.
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    pub haar_levels: u8,
    /// Estimated as-shot correlated colour temperature (Kelvin) from camera WB multipliers,
    /// for display labelling only; absent when the original has no usable WB metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_shot_kelvin: Option<f64>,
    /// BLAKE3 of the reconstructed little-endian f16 interleaved RGB (canonical decode).
    pub payload_blake3: String,
}

fn is_zero_u32(v: &u32) -> bool {
    *v == 0
}
fn is_zero_u16(v: &u16) -> bool {
    *v == 0
}
fn is_zero_u8(v: &u8) -> bool {
    *v == 0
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
        r += 1; // may carry into the exponent, which is the correct rounding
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
            // Subnormal: normalise.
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
    /// Mantissa precision for the legacy encoding; 0 means [`DEFAULT_MANTISSA_BITS`].
    pub mantissa_bits: u8,
    /// Log-domain units per stop for the lossy encoding; 0 means [`DEFAULT_UNITS_PER_STOP`].
    pub units_per_stop: u16,
    /// Unused for the current lossy codec (kept for metadata compatibility). 0 = none.
    pub haar_levels: u8,
    /// When true, write [`ENCODING_V1`] instead of the default lossy encoding.
    pub force_v1: bool,
    /// Estimated as-shot colour temperature in Kelvin, if available.
    pub as_shot_kelvin: Option<f64>,
}

/// Downsample a full-resolution scene-linear image (box filter) to at most `long_edge`
/// on its longer side and encode it. Never upsamples.
pub fn encode(full: &[f32], width: u32, height: u32, long_edge: u32, info: &SourceInfo) -> Result<Vec<u8>, Error> {
    if width == 0 || height == 0 || full.len() != width as usize * height as usize * 3 {
        return Err(Error::Malformed("source geometry does not match its buffer".into()));
    }
    let s = (long_edge as f32 / width.max(height) as f32).min(1.0);
    let (w, h) = (((width as f32 * s).round() as u32).max(1), ((height as f32 * s).round() as u32).max(1));
    let small = latent_edit::render::resample_region(full, width, height, (0.0, 0.0, width as f32, height as f32), w, h);
    encode_exact(&small, w, h, width, height, info)
}

/// Encode an already-sized scene-linear image (lossy by default; see [`SourceInfo::force_v1`]).
pub fn encode_exact(data: &[f32], w: u32, h: u32, source_w: u32, source_h: u32, info: &SourceInfo) -> Result<Vec<u8>, Error> {
    if !info.force_v1 {
        return lossy::encode_lossy(data, w, h, source_w, source_h, info);
    }
    encode_exact_v1(data, w, h, source_w, source_h, info)
}

/// Encode with the legacy near-lossless half-float payload.
pub fn encode_exact_v1(data: &[f32], w: u32, h: u32, source_w: u32, source_h: u32, info: &SourceInfo) -> Result<Vec<u8>, Error> {
    let n = w as usize * h as usize;
    if data.len() != n * 3 {
        return Err(Error::Malformed("buffer size".into()));
    }
    let bits = if info.mantissa_bits == 0 { DEFAULT_MANTISSA_BITS } else { info.mantissa_bits };
    if !(7..=10).contains(&bits) {
        return Err(Error::Unsupported(format!("mantissa_bits {bits} (supported 7..=10)")));
    }
    let drop = 10 - bits as u32;
    let codes: Vec<u16> = data.iter().map(|&v| quantise(f32_to_f16(v), drop)).collect();
    let halves: Vec<u16> = codes.iter().map(|&c| c << drop).collect();
    let (mut lo, mut hi) = (f32::INFINITY, f32::NEG_INFINITY);
    for &hv in &halves {
        let v = f16_to_f32(hv);
        if v.is_finite() {
            lo = lo.min(v);
            hi = hi.max(v);
        }
    }
    let meta = Metadata {
        format: "latent-smart-preview".into(),
        encoding: ENCODING_V1.into(),
        asset_id: info.asset_id.clone(),
        width: w,
        height: h,
        storage_width: 0,
        storage_height: 0,
        source_width: source_w,
        source_height: source_h,
        working_space: info.working_space.clone(),
        working_space_version: info.working_space_version.clone(),
        reference_white: info.reference_white,
        scene_range: [lo, hi],
        source_content_hash: info.source_content_hash.clone(),
        source_file_name: info.source_file_name.clone(),
        camera: info.camera.clone(),
        lens: info.lens.clone(),
        iso: info.iso,
        shutter_seconds: info.shutter_seconds,
        aperture: info.aperture,
        focal_length_mm: info.focal_length_mm,
        capture_time_unix: info.capture_time_unix,
        produced_by: info.produced_by.clone(),
        mantissa_bits: bits,
        units_per_stop: 0,
        haar_levels: 0,
        as_shot_kelvin: info.as_shot_kelvin.filter(|k| k.is_finite() && *k > 0.0),
        payload_blake3: blake3::hash(&le_bytes(&halves)).to_hex().to_string(),
    };

    let (wu, hu) = (w as usize, h as usize);
    let mut hi_plane = Vec::with_capacity(n * 3);
    let mut lo_plane = Vec::with_capacity(n * 3);
    let mut plane = vec![0u16; n];
    for c in 0..3 {
        for i in 0..n {
            plane[i] = codes[i * 3 + c];
        }
        for y in 0..hu {
            for x in 0..wu {
                let z = zigzag(plane[y * wu + x].wrapping_sub(med(&plane, wu, x, y)));
                hi_plane.push((z >> 8) as u8);
                lo_plane.push(z as u8);
            }
        }
    }
    hi_plane.extend_from_slice(&lo_plane);
    let payload = miniz_oxide::deflate::compress_to_vec(&hi_plane, 6);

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

/// Round a binary16 bit pattern to `16 - drop` significant bits (sign-magnitude, so adding
/// half a step to the pattern rounds the magnitude; a carry into the exponent is correct
/// rounding). Inf/NaN patterns are kept as they are.
fn quantise(h: u16, drop: u32) -> u16 {
    if drop == 0 || (h & 0x7fff) >= 0x7c00 {
        return h >> drop;
    }
    let mag = (((h & 0x7fff) as u32 + (1 << (drop - 1))) >> drop).min(0x7bff >> drop); // never round up into inf
    ((h & 0x8000) >> drop) | mag as u16
}

/// LOCO-I median edge detector predictor on a plane of codes.
pub(crate) fn med(p: &[u16], w: usize, x: usize, y: usize) -> u16 {
    let a = if x > 0 { p[y * w + x - 1] as i32 } else if y > 0 { p[(y - 1) * w + x] as i32 } else { 0 };
    let b = if y > 0 { p[(y - 1) * w + x] as i32 } else { a };
    let c = if x > 0 && y > 0 { p[(y - 1) * w + x - 1] as i32 } else { b };
    (a + b - c).clamp(a.min(b), a.max(b)) as u16
}

pub(crate) fn zigzag(d: u16) -> u16 {
    let d = d as i16;
    ((d << 1) ^ (d >> 15)) as u16
}

pub(crate) fn unzigzag(z: u16) -> u16 {
    ((z >> 1) ^ (z & 1).wrapping_neg()) as u16
}

pub(crate) fn le_bytes(h: &[u16]) -> Vec<u8> {
    h.iter().flat_map(|v| v.to_le_bytes()).collect()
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
        return Err(Error::Unsupported(format!("container version {version}, this build reads {FORMAT_VERSION}")));
    }
    let m = u32::from_le_bytes(bytes[12..16].try_into().unwrap());
    if m > MAX_METADATA || bytes.len() < 24 + m as usize {
        return Err(Error::Malformed("metadata length out of range".into()));
    }
    let meta: Metadata = serde_json::from_slice(&bytes[16..16 + m as usize]).map_err(|e| Error::Malformed(e.to_string()))?;
    if meta.encoding != ENCODING_LOSSY && meta.encoding != ENCODING_V1 {
        return Err(Error::Unsupported(format!("payload encoding `{}`", meta.encoding)));
    }
    if meta.width == 0 || meta.height == 0 || (meta.width as u64 * meta.height as u64) > MAX_PIXELS {
        return Err(Error::Malformed("image size out of range".into()));
    }
    let off = 16 + m as usize;
    let p = u64::from_le_bytes(bytes[off..off + 8].try_into().unwrap());
    if (bytes.len() - off - 8) as u64 != p {
        return Err(Error::Malformed(format!("payload is {} bytes, header says {p}", bytes.len() - off - 8)));
    }
    Ok((meta, &bytes[off + 8..]))
}

/// Decode a complete smart preview, verifying its integrity hash.
pub fn decode(bytes: &[u8]) -> Result<SmartPreview, Error> {
    let (meta, payload) = split(bytes)?;
    if meta.encoding == ENCODING_LOSSY {
        return lossy::decode_lossy(meta, payload);
    }
    decode_v1(meta, payload)
}

fn decode_v1(meta: Metadata, payload: &[u8]) -> Result<SmartPreview, Error> {
    let (w, h) = (meta.width as usize, meta.height as usize);
    let n = w * h;
    let planes = miniz_oxide::inflate::decompress_to_vec_with_limit(payload, n * 6)
        .map_err(|e| Error::Corrupt(format!("inflate failed: {e:?}")))?;
    if planes.len() != n * 6 {
        return Err(Error::Corrupt("payload decompressed to the wrong size".into()));
    }
    if !(7..=10).contains(&meta.mantissa_bits) {
        return Err(Error::Unsupported(format!("mantissa_bits {}", meta.mantissa_bits)));
    }
    let drop = 10 - meta.mantissa_bits as u32;
    let (hi, lo) = planes.split_at(n * 3);
    let mut halves = vec![0u16; n * 3];
    let mut plane = vec![0u16; n];
    for c in 0..3 {
        let base = c * n;
        for y in 0..h {
            for x in 0..w {
                let i = y * w + x;
                let z = ((hi[base + i] as u16) << 8) | lo[base + i] as u16;
                plane[i] = med(&plane, w, x, y).wrapping_add(unzigzag(z));
            }
        }
        for i in 0..n {
            halves[i * 3 + c] = plane[i] << drop;
        }
    }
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
        assert_eq!(f32_to_f16(5.960_464_5e-8), 0x0001); // smallest subnormal
        assert!(f16_to_f32(f32_to_f16(f32::NAN)).is_nan());
        for h in 0u16..=0xffff {
            let f = f16_to_f32(h);
            if f.is_nan() {
                continue;
            }
            assert_eq!(f32_to_f16(f), h, "round trip of {h:#06x}");
        }
        // Relative error bound for normal range: 2^-11.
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

    fn info_lossy() -> SourceInfo {
        SourceInfo {
            asset_id: "00".repeat(16),
            reference_white: 0.8,
            working_space: "ACEScg".into(),
            ..Default::default()
        }
    }

    #[test]
    fn default_precision_bounds_relative_error_and_keeps_huge_and_negative_values() {
        let (w, h) = (64u32, 48u32);
        let data: Vec<f32> = (0..w * h * 3)
            .map(|i| match i % 5 { 0 => -0.03, 1 => 60000.0, _ => 1e-4 + (i as f32 * 0.013).sin().abs() * 3.0 })
            .collect();
        let inf = SourceInfo { mantissa_bits: 0, force_v1: true, ..info() };
        let sp = decode(&encode_exact(&data, w, h, w, h, &inf).unwrap()).unwrap();
        assert_eq!(sp.meta.mantissa_bits, DEFAULT_MANTISSA_BITS);
        assert_eq!(sp.meta.encoding, ENCODING_V1);
        for (a, b) in data.iter().zip(&sp.data) {
            assert!(b.is_finite(), "{a} became {b}");
            // half-float rounding (2^-11) followed by mantissa rounding (2^-9)
            assert!(((a - b) / a).abs() <= 1.0 / 512.0 + 1.0 / 2048.0, "{a} -> {b}");
        }
    }

    #[test]
    fn encode_decode_is_lossless_wrt_f16_and_preserves_out_of_range_values() {
        let (w, h) = (37u32, 23u32);
        let data: Vec<f32> = (0..w * h * 3).map(|i| ((i as f32 * 0.37).sin() * 1.6) - 0.1).collect();
        let bytes = encode_exact(&data, w, h, w * 4, h * 4, &info()).unwrap();
        let sp = decode(&bytes).unwrap();
        assert_eq!((sp.meta.width, sp.meta.height, sp.meta.source_width), (w, h, w * 4));
        for (a, b) in data.iter().zip(&sp.data) {
            assert_eq!(f32_to_f16(*a), f32_to_f16(*b));
        }
        assert!(sp.meta.scene_range[0] < 0.0 && sp.meta.scene_range[1] > 1.0, "{:?}", sp.meta.scene_range);
        assert_eq!(read_metadata(&bytes).unwrap(), sp.meta);
    }

    #[test]
    fn corruption_and_truncation_are_detected() {
        let data = vec![0.25f32; 16 * 16 * 3];
        let mut bytes = encode_exact(&data, 16, 16, 16, 16, &info()).unwrap();
        assert!(matches!(decode(&bytes[..bytes.len() - 3]), Err(Error::Malformed(_))));
        let last = bytes.len() - 1;
        bytes[last] ^= 0x5a;
        assert!(decode(&bytes).is_err());
        assert!(matches!(decode(b"NOTAPREVIEW-at-all-really"), Err(Error::Malformed(_))));
        let mut v2 = encode_exact(&data, 16, 16, 16, 16, &info()).unwrap();
        v2[8] = 2;
        assert!(matches!(decode(&v2), Err(Error::Unsupported(_))));
    }

    #[test]
    fn encode_downsamples_to_the_long_edge() {
        let data = vec![0.5f32; 400 * 300 * 3];
        let sp = decode(&encode(&data, 400, 300, 100, &info_lossy()).unwrap()).unwrap();
        assert_eq!((sp.meta.width, sp.meta.height), (100, 75));
        assert_eq!(sp.meta.encoding, ENCODING_LOSSY);
        assert!(sp.data.iter().all(|v| (*v - 0.5).abs() < 0.02));
    }

    #[test]
    fn as_shot_kelvin_round_trips_and_sanitises() {
        let data = vec![0.25f32; 16 * 16 * 3];
        let with_k = SourceInfo { as_shot_kelvin: Some(5480.0), ..info_lossy() };
        let sp = decode(&encode_exact(&data, 16, 16, 16, 16, &with_k).unwrap()).unwrap();
        assert_eq!(sp.meta.as_shot_kelvin, Some(5480.0));

        let invalid = SourceInfo { as_shot_kelvin: Some(-100.0), ..info_lossy() };
        let sp2 = decode(&encode_exact(&data, 16, 16, 16, 16, &invalid).unwrap()).unwrap();
        assert_eq!(sp2.meta.as_shot_kelvin, None);
    }

    #[test]
    fn default_encode_writes_lossy_and_still_reads_legacy_v1() {
        let data = vec![0.4f32; 32 * 24 * 3];
        let lossy = encode_exact(&data, 32, 24, 32, 24, &info_lossy()).unwrap();
        assert_eq!(read_metadata(&lossy).unwrap().encoding, ENCODING_LOSSY);
        let legacy = encode_exact_v1(&data, 32, 24, 32, 24, &info()).unwrap();
        assert_eq!(read_metadata(&legacy).unwrap().encoding, ENCODING_V1);
        assert!(decode(&legacy).is_ok());
        assert!(decode(&lossy).is_ok());
    }
}
