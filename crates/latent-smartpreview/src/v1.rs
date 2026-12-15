//! Near-lossless payload `f16q-med-zigzag-deflate/v1`.

use crate::{
    f16_to_f32, f32_to_f16, le_bytes, Error, Metadata, SourceInfo, ENCODING_V1,
    DEFAULT_MANTISSA_BITS,
};

/// Encode scene-linear f32 RGB with the v1 near-lossless payload.
pub(crate) fn encode_exact(
    data: &[f32],
    w: u32,
    h: u32,
    source_w: u32,
    source_h: u32,
    info: &SourceInfo,
) -> Result<(Metadata, Vec<u8>, Vec<u16>), Error> {
    let n = w as usize * h as usize;
    if data.len() != n * 3 {
        return Err(Error::Malformed("buffer size".into()));
    }
    let bits = if info.mantissa_bits == 0 {
        DEFAULT_MANTISSA_BITS
    } else {
        info.mantissa_bits
    };
    if !(7..=10).contains(&bits) {
        return Err(Error::Unsupported(format!(
            "mantissa_bits {bits} (supported 7..=10)"
        )));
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
        as_shot_kelvin: info.as_shot_kelvin.filter(|k| k.is_finite() && *k > 0.0),
        payload_blake3: blake3::hash(&le_bytes(&halves)).to_hex().to_string(),
        log_steps_per_stop: None,
        detail_qstep: None,
        dwt_levels: None,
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
    Ok((meta, payload, halves))
}

/// Decode a v1 payload into reconstructed half-float codes (widened later).
pub(crate) fn decode_payload(meta: &Metadata, payload: &[u8]) -> Result<Vec<u16>, Error> {
    let (w, h) = (meta.width as usize, meta.height as usize);
    let n = w * h;
    let planes = miniz_oxide::inflate::decompress_to_vec_with_limit(payload, n * 6)
        .map_err(|e| Error::Corrupt(format!("inflate failed: {e:?}")))?;
    if planes.len() != n * 6 {
        return Err(Error::Corrupt(
            "payload decompressed to the wrong size".into(),
        ));
    }
    if !(7..=10).contains(&meta.mantissa_bits) {
        return Err(Error::Unsupported(format!(
            "mantissa_bits {}",
            meta.mantissa_bits
        )));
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
    Ok(halves)
}

fn quantise(h: u16, drop: u32) -> u16 {
    if drop == 0 || (h & 0x7fff) >= 0x7c00 {
        return h >> drop;
    }
    let mag = (((h & 0x7fff) as u32 + (1 << (drop - 1))) >> drop).min(0x7bff >> drop);
    ((h & 0x8000) >> drop) | mag as u16
}

fn med(p: &[u16], w: usize, x: usize, y: usize) -> u16 {
    let a = if x > 0 {
        p[y * w + x - 1] as i32
    } else if y > 0 {
        p[(y - 1) * w + x] as i32
    } else {
        0
    };
    let b = if y > 0 {
        p[(y - 1) * w + x] as i32
    } else {
        a
    };
    let c = if x > 0 && y > 0 {
        p[(y - 1) * w + x - 1] as i32
    } else {
        b
    };
    (a + b - c).clamp(a.min(b), a.max(b)) as u16
}

fn zigzag(d: u16) -> u16 {
    let d = d as i16;
    ((d << 1) ^ (d >> 15)) as u16
}

fn unzigzag(z: u16) -> u16 {
    ((z >> 1) ^ (z & 1).wrapping_neg()) as u16
}
