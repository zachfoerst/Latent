//! The Latent smart preview format, `.lsp` version 1.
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
//! 24+M    P     payload (encoding `f16-planar-delta-deflate/v1`)
//! ```
//!
//! ## Payload `f16-planar-delta-deflate/v1`
//!
//! Samples are IEEE 754 binary16 (half float), so negative and >1.0 scene values survive.
//! The image is split into R, G, B planes; each row is delta-coded (u16 wrapping difference
//! from the left neighbour's bit pattern); each plane's 16-bit codes are split into a
//! high-byte plane and a low-byte plane; the concatenation is DEFLATE-compressed (raw
//! deflate, level 6). Lossless with respect to the f16 samples; `payload_blake3` in the
//! metadata is the BLAKE3 of the decoded little-endian f16 interleaved RGB data, checked on
//! every read.

#![deny(missing_docs)]
#![warn(clippy::all)]

use serde::{Deserialize, Serialize};
use std::fmt;

/// File magic.
pub const MAGIC: &[u8; 8] = b"LATENTSP";
/// Container version written by this build.
pub const FORMAT_VERSION: u32 = 1;
/// Payload encoding identifier.
pub const ENCODING: &str = "f16-planar-delta-deflate/v1";
/// Default long edge in pixels.
pub const DEFAULT_LONG_EDGE: u32 = 2560;
/// Refuse to read metadata larger than this (defence against malformed files).
const MAX_METADATA: u32 = 1 << 20;
/// Refuse images larger than this many pixels (16384²).
const MAX_PIXELS: u64 = 1 << 28;

/// Everything about the proxy except its pixels.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Metadata {
    /// Always "latent-smart-preview".
    pub format: String,
    /// Payload encoding, [`ENCODING`].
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
    /// BLAKE3 of the decoded f16 data.
    pub payload_blake3: String,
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

/// Encode an already-sized scene-linear image.
pub fn encode_exact(data: &[f32], w: u32, h: u32, source_w: u32, source_h: u32, info: &SourceInfo) -> Result<Vec<u8>, Error> {
    let n = w as usize * h as usize;
    if data.len() != n * 3 {
        return Err(Error::Malformed("buffer size".into()));
    }
    let halves: Vec<u16> = data.iter().map(|&v| f32_to_f16(v)).collect();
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
        encoding: ENCODING.into(),
        asset_id: info.asset_id.clone(),
        width: w,
        height: h,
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
        payload_blake3: blake3::hash(&le_bytes(&halves)).to_hex().to_string(),
    };

    // Planar, row-delta, byte-split.
    let mut hi_plane = Vec::with_capacity(n * 3);
    let mut lo_plane = Vec::with_capacity(n * 3);
    for c in 0..3 {
        for y in 0..h as usize {
            let mut prev = 0u16;
            for x in 0..w as usize {
                let v = halves[(y * w as usize + x) * 3 + c];
                let d = v.wrapping_sub(prev);
                prev = v;
                hi_plane.push((d >> 8) as u8);
                lo_plane.push(d as u8);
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

fn le_bytes(h: &[u16]) -> Vec<u8> {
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
    if meta.encoding != ENCODING {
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
    let (w, h) = (meta.width as usize, meta.height as usize);
    let n = w * h;
    let planes = miniz_oxide::inflate::decompress_to_vec_with_limit(payload, n * 6)
        .map_err(|e| Error::Corrupt(format!("inflate failed: {e:?}")))?;
    if planes.len() != n * 6 {
        return Err(Error::Corrupt("payload decompressed to the wrong size".into()));
    }
    let (hi, lo) = planes.split_at(n * 3);
    let mut halves = vec![0u16; n * 3];
    let mut i = 0;
    for c in 0..3 {
        for y in 0..h {
            let mut prev = 0u16;
            for x in 0..w {
                let d = ((hi[i] as u16) << 8) | lo[i] as u16;
                i += 1;
                let v = prev.wrapping_add(d);
                prev = v;
                halves[(y * w + x) * 3 + c] = v;
            }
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
        SourceInfo { asset_id: "00".repeat(16), reference_white: 0.8, working_space: "ACEScg".into(), ..Default::default() }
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
        let sp = decode(&encode(&data, 400, 300, 100, &info()).unwrap()).unwrap();
        assert_eq!((sp.meta.width, sp.meta.height), (100, 75));
        assert!(sp.data.iter().all(|v| (*v - 0.5).abs() < 1e-3));
    }
}
