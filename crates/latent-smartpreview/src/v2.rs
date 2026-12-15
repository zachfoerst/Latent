//! Lossy payload `log2q-haar-deflate/v1`: log₂ scene-linear → integer Haar DWT →
//! band-wise quantisation → zigzag + DEFLATE.
//!
//! Coefficient planes are packed **band-by-band** (LL with MED prediction, then each
//! detail sub-band as raw zigzagged i16) so quantised HF zeros run-length well under
//! DEFLATE.

use crate::{
    f16_to_f32, f32_to_f16, le_bytes, Error, Metadata, SourceInfo, DEFAULT_DETAIL_QSTEP,
    DEFAULT_DWT_LEVELS, DEFAULT_LOG_STEPS_PER_STOP, ENCODING_V2, LOG_MIN_STOP, LOG_SPAN_STOPS,
};

/// Encode scene-linear f32 RGB with the v2 lossy log/Haar payload.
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
    let (steps, detail_q, want_levels) = codec_params(info)?;
    // Keep the LL band large enough that fine-scale quantisation does not dominate small proxies.
    let levels = effective_levels(w, h, want_levels);
    let (pw, ph) = (align(w, levels), align(h, levels));
    let pn = pw * ph;
    let steps_f = steps as f32;
    let mut packed = Vec::with_capacity(pn * 3 * 2);

    for c in 0..3 {
        let mut plane = vec![0i16; pn];
        for y in 0..h as usize {
            for x in 0..w as usize {
                plane[y * pw + x] = linear_to_log_q(data[(y * w as usize + x) * 3 + c], steps_f);
            }
            let last = plane[y * pw + (w as usize - 1)];
            for x in w as usize..pw {
                plane[y * pw + x] = last;
            }
        }
        for y in h as usize..ph {
            let src = (h as usize - 1) * pw;
            plane.copy_within(src..src + pw, y * pw);
        }

        forward_dwt2d(&mut plane, pw, ph, levels);
        quantise_bands(&mut plane, pw, ph, levels, detail_q as i32);
        // Soft deadzone on finest HH only — zeros tiny HF without the chroma damage of coarse qsteps.
        deadzone_finest_hh(&mut plane, pw, ph, levels, 2);
        pack_bands(&plane, pw, ph, levels, &mut packed);
    }

    let payload = miniz_oxide::deflate::compress_to_vec(&packed, 6);
    let halves =
        reconstruct_halves(w as usize, h as usize, pw, ph, levels, steps_f, detail_q, &payload)?;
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
        encoding: ENCODING_V2.into(),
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
        mantissa_bits: 0,
        as_shot_kelvin: info.as_shot_kelvin.filter(|k| k.is_finite() && *k > 0.0),
        payload_blake3: blake3::hash(&le_bytes(&halves)).to_hex().to_string(),
        log_steps_per_stop: Some(steps),
        detail_qstep: Some(detail_q),
        dwt_levels: Some(levels),
    };
    Ok((meta, payload, halves))
}

/// Decode a v2 payload into reconstructed half-float codes.
pub(crate) fn decode_payload(meta: &Metadata, payload: &[u8]) -> Result<Vec<u16>, Error> {
    let steps = meta
        .log_steps_per_stop
        .ok_or_else(|| Error::Malformed("v2 payload missing log_steps_per_stop".into()))?;
    let detail_q = meta
        .detail_qstep
        .ok_or_else(|| Error::Malformed("v2 payload missing detail_qstep".into()))?;
    let levels = meta
        .dwt_levels
        .ok_or_else(|| Error::Malformed("v2 payload missing dwt_levels".into()))?;
    if !(8..=128).contains(&steps) || !(1..=16).contains(&detail_q) || !(1..=8).contains(&levels)
    {
        return Err(Error::Unsupported(
            "v2 codec parameters out of supported range".into(),
        ));
    }
    let (w, h) = (meta.width as usize, meta.height as usize);
    let (pw, ph) = (align(meta.width, levels), align(meta.height, levels));
    reconstruct_halves(w, h, pw, ph, levels, steps as f32, detail_q, payload)
}

fn codec_params(info: &SourceInfo) -> Result<(u16, u16, u8), Error> {
    let steps = if info.log_steps_per_stop == 0 {
        DEFAULT_LOG_STEPS_PER_STOP
    } else {
        info.log_steps_per_stop
    };
    let detail_q = if info.detail_qstep == 0 {
        DEFAULT_DETAIL_QSTEP
    } else {
        info.detail_qstep
    };
    let levels = if info.dwt_levels == 0 {
        DEFAULT_DWT_LEVELS
    } else {
        info.dwt_levels
    };
    if !(8..=128).contains(&steps) {
        return Err(Error::Unsupported(format!(
            "log_steps_per_stop {steps} (supported 8..=128)"
        )));
    }
    if !(1..=16).contains(&detail_q) {
        return Err(Error::Unsupported(format!(
            "detail_qstep {detail_q} (supported 1..=16)"
        )));
    }
    if !(1..=8).contains(&levels) {
        return Err(Error::Unsupported(format!(
            "dwt_levels {levels} (supported 1..=8)"
        )));
    }
    Ok((steps, detail_q, levels))
}

fn reconstruct_halves(
    w: usize,
    h: usize,
    pw: usize,
    ph: usize,
    levels: u8,
    steps: f32,
    detail_q: u16,
    payload: &[u8],
) -> Result<Vec<u16>, Error> {
    let pn = pw * ph;
    let expect = pn * 3 * 2;
    let bytes = miniz_oxide::inflate::decompress_to_vec_with_limit(payload, expect)
        .map_err(|e| Error::Corrupt(format!("inflate failed: {e:?}")))?;
    if bytes.len() != expect {
        return Err(Error::Corrupt(
            "payload decompressed to the wrong size".into(),
        ));
    }

    let mut halves = vec![0u16; w * h * 3];
    let mut offset = 0;
    for c in 0..3 {
        let mut plane = vec![0i16; pn];
        offset = unpack_bands(&bytes, offset, &mut plane, pw, ph, levels)?;
        dequantise_bands(&mut plane, pw, ph, levels, detail_q as i32);
        inverse_dwt2d(&mut plane, pw, ph, levels);
        for y in 0..h {
            for x in 0..w {
                let v = log_q_to_linear(plane[y * pw + x], steps);
                halves[(y * w + x) * 3 + c] = f32_to_f16(v);
            }
        }
    }
    if offset != bytes.len() {
        return Err(Error::Corrupt("band stream length mismatch".into()));
    }
    Ok(halves)
}

/// Pad length up to a multiple of 2^levels.
pub(crate) fn align(n: u32, levels: u8) -> usize {
    let m = 1usize << levels;
    ((n as usize + m - 1) / m) * m
}

/// Cap decomposition depth so the LL band stays ≥16 px on each side (when the image allows).
fn effective_levels(w: u32, h: u32, want: u8) -> u8 {
    let mut levels = want.min(8);
    while levels > 1 {
        if (w >> levels) >= 16 && (h >> levels) >= 16 {
            break;
        }
        levels -= 1;
    }
    levels.max(1)
}

/// Signed log₂ quantiser: magnitude in stops, sign of the scene-linear sample preserved so
/// demosaic ringing (small negatives) is not clipped away.
fn linear_to_log_q(v: f32, steps: f32) -> i16 {
    let v = if v.is_finite() { v } else { 0.0 };
    if v == 0.0 {
        return 0;
    }
    let sign = if v < 0.0 { -1.0 } else { 1.0 };
    let log = v.abs().log2().clamp(LOG_MIN_STOP, LOG_MIN_STOP + LOG_SPAN_STOPS);
    let q = ((log - LOG_MIN_STOP) * steps).round().clamp(0.0, LOG_SPAN_STOPS * steps);
    (sign * q) as i16
}

fn log_q_to_linear(q: i16, steps: f32) -> f32 {
    if q == 0 {
        return 0.0;
    }
    let sign = if q < 0 { -1.0 } else { 1.0 };
    let log = (q.unsigned_abs() as f32) / steps + LOG_MIN_STOP;
    sign * 2f32.powf(log)
}

fn forward_dwt2d(plane: &mut [i16], w: usize, h: usize, levels: u8) {
    let mut cw = w;
    let mut ch = h;
    for _ in 0..levels {
        for y in 0..ch {
            haar_fwd(&mut plane[y * w..y * w + cw]);
        }
        let mut col = vec![0i16; ch];
        for x in 0..cw {
            for y in 0..ch {
                col[y] = plane[y * w + x];
            }
            haar_fwd(&mut col);
            for y in 0..ch {
                plane[y * w + x] = col[y];
            }
        }
        cw /= 2;
        ch /= 2;
    }
}

fn inverse_dwt2d(plane: &mut [i16], w: usize, h: usize, levels: u8) {
    for lev in (0..levels).rev() {
        let cw = w >> lev;
        let ch = h >> lev;
        let mut col = vec![0i16; ch];
        for x in 0..cw {
            for y in 0..ch {
                col[y] = plane[y * w + x];
            }
            haar_inv(&mut col);
            for y in 0..ch {
                plane[y * w + x] = col[y];
            }
        }
        for y in 0..ch {
            haar_inv(&mut plane[y * w..y * w + cw]);
        }
    }
}

fn haar_fwd(row: &mut [i16]) {
    let n = row.len();
    debug_assert!(n >= 2 && n % 2 == 0);
    let half = n / 2;
    let mut tmp = vec![0i16; n];
    for i in 0..half {
        let a = row[2 * i] as i32;
        let b = row[2 * i + 1] as i32;
        let d = b - a;
        let s = a + (d >> 1);
        tmp[i] = s as i16;
        tmp[half + i] = d as i16;
    }
    row.copy_from_slice(&tmp);
}

fn haar_inv(row: &mut [i16]) {
    let n = row.len();
    let half = n / 2;
    let mut tmp = vec![0i16; n];
    for i in 0..half {
        let s = row[i] as i32;
        let d = row[half + i] as i32;
        let a = s - (d >> 1);
        let b = a + d;
        tmp[2 * i] = a as i16;
        tmp[2 * i + 1] = b as i16;
    }
    row.copy_from_slice(&tmp);
}

fn quantise_bands(plane: &mut [i16], w: usize, h: usize, levels: u8, detail_q: i32) {
    for y in 0..h {
        for x in 0..w {
            let q = coeff_qstep(x, y, w, h, levels, detail_q);
            if q > 1 {
                let v = plane[y * w + x] as i32;
                plane[y * w + x] = div_round(v, q) as i16;
            }
        }
    }
}

fn deadzone_finest_hh(plane: &mut [i16], w: usize, h: usize, levels: u8, thr: i16) {
    if levels == 0 || thr <= 0 {
        return;
    }
    let bw = w >> 1;
    let bh = h >> 1;
    for y in bh..(bh * 2).min(h) {
        for x in bw..(bw * 2).min(w) {
            let v = plane[y * w + x];
            if v != i16::MIN && v.abs() <= thr {
                plane[y * w + x] = 0;
            }
        }
    }
}

fn dequantise_bands(plane: &mut [i16], w: usize, h: usize, levels: u8, detail_q: i32) {
    for y in 0..h {
        for x in 0..w {
            let q = coeff_qstep(x, y, w, h, levels, detail_q);
            if q > 1 {
                plane[y * w + x] = (plane[y * w + x] as i32 * q) as i16;
            }
        }
    }
}

/// Finest detail bands get stronger quantisation; HH is one step coarser than LH/HL.
/// When `detail_q <= 1` every coefficient uses qstep 1 (Haar stays reversible aside from log).
fn coeff_qstep(x: usize, y: usize, full_w: usize, full_h: usize, levels: u8, detail_q: i32) -> i32 {
    if detail_q <= 1 {
        return 1;
    }
    let mut lw = full_w;
    let mut lh = full_h;
    for lev in 1..=levels {
        let hw = lw / 2;
        let hh = lh / 2;
        if x < hw && y < hh {
            lw = hw;
            lh = hh;
            continue;
        }
        // Cap scale-up so phone-proxy fidelity stays within the documented 8-bit tolerances.
        let shift = (levels - lev).min(1);
        let mut q = detail_q << shift;
        if x >= hw && y >= hh {
            q = q.saturating_mul(2);
        }
        return q.max(1);
    }
    1
}

fn div_round(v: i32, q: i32) -> i32 {
    if v >= 0 {
        (v + q / 2) / q
    } else {
        (v - q / 2) / q
    }
}

/// Pack Mallat-ordered bands: LL (MED+zigzag), then each level's HL, LH, HH (raw zigzag).
fn pack_bands(plane: &[i16], w: usize, h: usize, levels: u8, out: &mut Vec<u8>) {
    let ll_w = w >> levels;
    let ll_h = h >> levels;
    // LL with MED.
    let mut prev = vec![0i16; ll_w * ll_h];
    for y in 0..ll_h {
        for x in 0..ll_w {
            let v = plane[y * w + x];
            let pred = med_i16(&prev, ll_w, x, y);
            push_zz(out, v.wrapping_sub(pred));
            prev[y * ll_w + x] = v;
        }
    }
    // Detail bands from coarsest to finest (matches unpack).
    for lev in (1..=levels).rev() {
        let bw = w >> lev;
        let bh = h >> lev;
        // HL (right of LL at this scale)
        for y in 0..bh {
            for x in bw..(bw * 2) {
                push_zz(out, plane[y * w + x]);
            }
        }
        // LH (below LL)
        for y in bh..(bh * 2) {
            for x in 0..bw {
                push_zz(out, plane[y * w + x]);
            }
        }
        // HH
        for y in bh..(bh * 2) {
            for x in bw..(bw * 2) {
                push_zz(out, plane[y * w + x]);
            }
        }
    }
}

fn unpack_bands(
    bytes: &[u8],
    mut offset: usize,
    plane: &mut [i16],
    w: usize,
    h: usize,
    levels: u8,
) -> Result<usize, Error> {
    let ll_w = w >> levels;
    let ll_h = h >> levels;
    let mut prev = vec![0i16; ll_w * ll_h];
    for y in 0..ll_h {
        for x in 0..ll_w {
            let (z, noff) = take_zz(bytes, offset)?;
            offset = noff;
            let pred = med_i16(&prev, ll_w, x, y);
            let v = pred.wrapping_add(z);
            plane[y * w + x] = v;
            prev[y * ll_w + x] = v;
        }
    }
    for lev in (1..=levels).rev() {
        let bw = w >> lev;
        let bh = h >> lev;
        for y in 0..bh {
            for x in bw..(bw * 2) {
                let (z, noff) = take_zz(bytes, offset)?;
                offset = noff;
                plane[y * w + x] = z;
            }
        }
        for y in bh..(bh * 2) {
            for x in 0..bw {
                let (z, noff) = take_zz(bytes, offset)?;
                offset = noff;
                plane[y * w + x] = z;
            }
        }
        for y in bh..(bh * 2) {
            for x in bw..(bw * 2) {
                let (z, noff) = take_zz(bytes, offset)?;
                offset = noff;
                plane[y * w + x] = z;
            }
        }
    }
    Ok(offset)
}

fn push_zz(out: &mut Vec<u8>, v: i16) {
    let z = zigzag_i16(v);
    out.push((z >> 8) as u8);
    out.push(z as u8);
}

fn take_zz(bytes: &[u8], offset: usize) -> Result<(i16, usize), Error> {
    if offset + 2 > bytes.len() {
        return Err(Error::Corrupt("truncated band stream".into()));
    }
    let z = u16::from_be_bytes([bytes[offset], bytes[offset + 1]]);
    Ok((unzigzag_i16(z), offset + 2))
}

fn med_i16(p: &[i16], w: usize, x: usize, y: usize) -> i16 {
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
    (a + b - c).clamp(a.min(b), a.max(b)) as i16
}

fn zigzag_i16(d: i16) -> u16 {
    ((d << 1) ^ (d >> 15)) as u16
}

fn unzigzag_i16(z: u16) -> i16 {
    let z = z as i16;
    (z >> 1) ^ (z << 15 >> 15)
}
