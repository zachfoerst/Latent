//! Lossy smart-preview payload: `log-med-zigzag-deflate/v1`.
//!
//! Scene-linear ACEScg samples are mapped through a signed soft-log so a fixed quantiser
//! step is a nearly constant relative (stop) error — what an exposure push needs. The
//! quantised log planes then use the same MED / zigzag / DEFLATE path as the legacy
//! half-float codec, but with far fewer distinct codes, which is what reaches the
//! 1–3 MB target at 2048 px.
//!
//! See `docs/decisions/0003-smart-preview-format.md`.

use crate::{
    f32_to_f16, le_bytes, med, unzigzag, zigzag, Error, Metadata, SourceInfo, SmartPreview,
    ENCODING_LOSSY, FORMAT_VERSION, MAGIC, MAX_PIXELS,
};

/// Default units of the log domain per photographic stop. 128 → ≈ 0.0078 stops
/// (≈ 0.54 % relative for bright values).
pub const DEFAULT_UNITS_PER_STOP: u16 = 128;

/// Soft-log toe. Maps via `log2(1 + |x|/TOE)` so zero stays zero and small negatives survive.
const LOG_TOE: f32 = 1.0 / 1024.0;

/// Payload encoding id.
pub const ENCODING: &str = ENCODING_LOSSY;

/// Scene-linear → soft-log. For |x| ≫ [`LOG_TOE`], one unit ≈ one stop.
pub fn scene_to_log(x: f32) -> f32 {
    if !x.is_finite() {
        return 0.0;
    }
    let s = if x.is_sign_negative() { -1.0 } else { 1.0 };
    s * (1.0 + x.abs() / LOG_TOE).log2()
}

/// Soft-log → scene-linear.
pub fn log_to_scene(y: f32) -> f32 {
    if !y.is_finite() {
        return 0.0;
    }
    let s = if y.is_sign_negative() { -1.0 } else { 1.0 };
    s * LOG_TOE * (y.abs().exp2() - 1.0)
}

fn quantise_log(y: f32, units: u16) -> i32 {
    (y * f32::from(units)).round() as i32
}

fn dequantise_log(q: i32, units: u16) -> f32 {
    q as f32 / f32::from(units)
}

fn clamp_i16(v: i32) -> i16 {
    v.clamp(i16::MIN as i32, i16::MAX as i32) as i16
}

/// Levels helper kept for API stability with earlier drafts; the log-MED codec does not use Haar.
pub fn haar_levels_for(_w: u32, _h: u32) -> u8 {
    0
}

/// Encode already-sized scene-linear RGB with the lossy codec.
pub fn encode_lossy(
    data: &[f32],
    w: u32,
    h: u32,
    source_w: u32,
    source_h: u32,
    info: &SourceInfo,
) -> Result<Vec<u8>, Error> {
    let n = w as usize * h as usize;
    if data.len() != n * 3 {
        return Err(Error::Malformed("buffer size".into()));
    }
    let units = if info.units_per_stop == 0 {
        DEFAULT_UNITS_PER_STOP
    } else {
        info.units_per_stop
    };
    if !(32..=1024).contains(&units) {
        return Err(Error::Unsupported(format!(
            "units_per_stop {units} (supported 32..=1024)"
        )));
    }

    let (wu, hu) = (w as usize, h as usize);
    let mut planes = [vec![0u16; n], vec![0u16; n], vec![0u16; n]];
    let (mut lo, mut hi_s) = (f32::INFINITY, f32::NEG_INFINITY);
    for i in 0..n {
        for c in 0..3 {
            let v = data[i * 3 + c];
            if v.is_finite() {
                lo = lo.min(v);
                hi_s = hi_s.max(v);
            }
            planes[c][i] = clamp_i16(quantise_log(scene_to_log(v), units)) as u16;
        }
    }

    let mut hi_bytes = Vec::with_capacity(n * 3);
    let mut lo_bytes = Vec::with_capacity(n * 3);
    for src in &planes {
        let mut plane = vec![0u16; n];
        for y in 0..hu {
            for x in 0..wu {
                let i = y * wu + x;
                let pred = med(&plane, wu, x, y);
                let code = src[i];
                plane[i] = code;
                let z = zigzag(code.wrapping_sub(pred));
                hi_bytes.push((z >> 8) as u8);
                lo_bytes.push(z as u8);
            }
        }
    }
    hi_bytes.extend_from_slice(&lo_bytes);

    let mut reconstructed = vec![0f32; n * 3];
    for i in 0..n {
        for c in 0..3 {
            reconstructed[i * 3 + c] =
                log_to_scene(dequantise_log(planes[c][i] as i16 as i32, units));
        }
    }
    let halves: Vec<u16> = reconstructed.iter().map(|&v| f32_to_f16(v)).collect();

    let meta = Metadata {
        format: "latent-smart-preview".into(),
        encoding: ENCODING.into(),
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
        scene_range: [lo, hi_s],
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
        mantissa_bits: 0,
        units_per_stop: units,
        haar_levels: 0,
        as_shot_kelvin: info.as_shot_kelvin.filter(|k| k.is_finite() && *k > 0.0),
        payload_blake3: blake3::hash(&le_bytes(&halves)).to_hex().to_string(),
    };

    let payload = miniz_oxide::deflate::compress_to_vec(&hi_bytes, 6);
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

/// Decode a `log-med-zigzag-deflate/v1` payload.
pub fn decode_lossy(meta: Metadata, payload: &[u8]) -> Result<SmartPreview, Error> {
    let (w, h) = (meta.width as usize, meta.height as usize);
    let n = w * h;
    if meta.width == 0 || meta.height == 0 || (meta.width as u64 * meta.height as u64) > MAX_PIXELS {
        return Err(Error::Malformed("image size out of range".into()));
    }
    let units = if meta.units_per_stop == 0 {
        DEFAULT_UNITS_PER_STOP
    } else {
        meta.units_per_stop
    };
    if !(32..=1024).contains(&units) {
        return Err(Error::Unsupported(format!("units_per_stop {units}")));
    }

    let planes_bytes = miniz_oxide::inflate::decompress_to_vec_with_limit(payload, n * 6)
        .map_err(|e| Error::Corrupt(format!("inflate failed: {e:?}")))?;
    if planes_bytes.len() != n * 6 {
        return Err(Error::Corrupt("payload decompressed to the wrong size".into()));
    }
    let (hi, lo) = planes_bytes.split_at(n * 3);
    let mut data = vec![0f32; n * 3];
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
            data[i * 3 + c] = log_to_scene(dequantise_log(plane[i] as i16 as i32, units));
        }
    }

    let halves: Vec<u16> = data.iter().map(|&v| f32_to_f16(v)).collect();
    let hash = blake3::hash(&le_bytes(&halves)).to_hex().to_string();
    if hash != meta.payload_blake3 {
        return Err(Error::Corrupt("payload hash does not match metadata".into()));
    }
    Ok(SmartPreview { meta, data })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{decode, encode_exact, SourceInfo, ENCODING_V1};

    fn info() -> SourceInfo {
        SourceInfo {
            asset_id: "00".repeat(16),
            reference_white: 0.8,
            working_space: "ACEScg".into(),
            ..Default::default()
        }
    }

    #[test]
    fn soft_log_round_trips_through_zero() {
        for x in [-2.0f32, -0.05, -1e-4, 0.0, 1e-4, 0.18, 1.0, 16.0, 100.0] {
            let back = log_to_scene(scene_to_log(x));
            assert!((back - x).abs() <= 1e-5 * x.abs().max(1.0), "{x} -> {back}");
        }
    }

    #[test]
    fn lossy_encode_keeps_relative_error_small() {
        let (w, h) = (64u32, 48u32);
        let data: Vec<f32> = (0..w * h * 3)
            .map(|i| {
                let t = (i as f32 * 0.017).sin().abs();
                match i % 7 {
                    0 => -0.02 * t,
                    1 => 1e-4 + t * 0.05,
                    _ => 0.05 + t * 4.0,
                }
            })
            .collect();
        let bytes = encode_lossy(&data, w, h, w, h, &info()).unwrap();
        let sp = decode(&bytes).unwrap();
        assert_eq!(sp.meta.encoding, ENCODING);
        let mut worst_rel = 0.0f32;
        for (a, b) in data.iter().zip(&sp.data) {
            if a.abs() < 0.02 {
                assert!((a - b).abs() < 0.03, "{a} -> {b}");
            } else {
                let rel = ((a - b) / a).abs();
                worst_rel = worst_rel.max(rel);
                // One log unit at 128/stop ≈ 0.54 %; allow a little headroom.
                assert!(rel < 0.02, "{a} -> {b} rel {rel}");
            }
        }
        assert!(worst_rel < 0.015, "worst relative {worst_rel}");
    }

    #[test]
    fn lossy_proxy_beats_v1_and_hits_size_target_at_2048() {
        let (w, h) = (2048u32, 1365u32);
        let data: Vec<f32> = (0..w * h * 3)
            .map(|i| {
                let x = (i / 3) % w as u32;
                let y = (i / 3) / w as u32;
                let fx = x as f32 / w as f32;
                let fy = y as f32 / h as f32;
                let base = 0.12 + 0.55 * fx + 0.25 * fy;
                let edge = if (x % 64 < 2) || (y % 48 < 2) { 0.35 } else { 0.0 };
                let grain = (((x.wrapping_mul(1103515245).wrapping_add(y)) >> 16) & 0x3f) as f32
                    / 255.0;
                let g = (base + edge + grain).clamp(0.0, 4.0);
                match i % 3 {
                    0 => g * 1.08,
                    1 => g,
                    _ => g * 0.94,
                }
            })
            .collect();
        let lossy = encode_lossy(&data, w, h, 8000, 5000, &info()).unwrap();
        let mut v1_info = info();
        v1_info.force_v1 = true;
        v1_info.mantissa_bits = 8;
        let v1 = encode_exact(&data, w, h, 8000, 5000, &v1_info).unwrap();
        assert_eq!(decode(&lossy).unwrap().meta.encoding, ENCODING);
        assert_eq!(decode(&v1).unwrap().meta.encoding, ENCODING_V1);
        assert!(
            lossy.len() < 3_000_000,
            "lossy {} bytes, want < 3 MB",
            lossy.len()
        );
        assert!(
            lossy.len() < v1.len(),
            "lossy {} should beat v1 {}",
            lossy.len(),
            v1.len()
        );
        println!(
            "2048×1365: lossy {} KB, v1 {} KB ({:.0}% of v1)",
            lossy.len() / 1024,
            v1.len() / 1024,
            100.0 * lossy.len() as f64 / v1.len() as f64
        );
    }
}
