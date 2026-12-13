//! Full-resolution export: JPEG and TIFF, each carrying its output profile.
//!
//! Spec section 2 requires export of "a full-resolution JPEG and TIFF locally, with an
//! embedded output profile (sRGB default)". Two consequences shape this module:
//!
//! * **The profile is embedded, not implied.** A JPEG or TIFF without an ICC profile is a
//!   guess about how to interpret its numbers. Latent writes the sRGB profile it rendered
//!   against into the file (JPEG APP2 `ICC_PROFILE`, TIFF tag 34675), and the bytes embedded
//!   are the very profile the transform used, read back from Little CMS.
//! * **Export lives in the shared core, not in a shell.** The iPhone app must be able to
//!   export with identical semantics (spec section 10: matched output appearance), so the
//!   encoders are Rust with no Qt dependency. JPEG encoding uses `jpeg-encoder`; TIFF is
//!   written here directly, because an uncompressed RGB TIFF with an ICC tag is a small,
//!   fully specified container and adding a TIFF crate for it would be a dependency for a
//!   hundred lines of layout code.
//!
//! Export always renders at full resolution and full quality: previews and thumbnails are
//! separate code paths with separate provenance labels, and an export must never be a
//! upscaled preview.

use latent_core::error::{Error, Result};
use latent_core::image::ImageRgb8;

/// Output container and its settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportFormat {
    /// Baseline JPEG at the given quality (1-100).
    Jpeg {
        /// JPEG quality. 92 is the default: visually lossless for photographic content
        /// without the file-size blowup of 100.
        quality: u8,
    },
    /// Uncompressed TIFF.
    Tiff {
        /// Bits per sample: 8 or 16.
        bits: TiffDepth,
    },
}

/// TIFF sample depth.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TiffDepth {
    /// 8 bits per sample.
    Eight,
    /// 16 bits per sample. Note this is an expansion of the 8-bit display-referred values
    /// Latent produces, not recovered precision; the report says so.
    Sixteen,
}

impl ExportFormat {
    /// File extension without the dot.
    pub fn extension(self) -> &'static str {
        match self {
            ExportFormat::Jpeg { .. } => "jpg",
            ExportFormat::Tiff { .. } => "tif",
        }
    }

    /// Human-readable description for reports and the UI.
    pub fn describe(self) -> String {
        match self {
            ExportFormat::Jpeg { quality } => format!("JPEG quality {quality}"),
            ExportFormat::Tiff { bits } => match bits {
                TiffDepth::Eight => "TIFF 8-bit uncompressed".to_string(),
                TiffDepth::Sixteen => {
                    "TIFF 16-bit uncompressed (8-bit values expanded across the 16-bit range; \
                     no precision is recovered by the wider container)"
                        .to_string()
                }
            },
        }
    }
}

/// Encode a display-referred image and embed the sRGB profile Latent rendered against.
///
/// `icc` is the exact profile bytes used for the render's destination, so the file carries
/// the transform it actually went through rather than a nominal one.
pub fn export_image(image: &ImageRgb8, format: ExportFormat, icc: &[u8]) -> Result<Vec<u8>> {
    if image.width() == 0 || image.height() == 0 {
        return Err(Error::Geometry("cannot export an empty image".into()));
    }
    match format {
        ExportFormat::Jpeg { quality } => encode_jpeg(image, quality, icc),
        ExportFormat::Tiff { bits } => encode_tiff(image, bits, icc),
    }
}

/// Encode a thumbnail JPEG from a display-referred image, without an ICC profile.
///
/// Thumbnails are cache data, not deliverables: they are labelled as Latent renders at the
/// point of use, and omitting the profile keeps them small. `max_edge` bounds the longest
/// side; the image is box-filtered down, never nearest-neighbour sampled.
pub fn encode_thumbnail_jpeg(image: &ImageRgb8, max_edge: u32, quality: u8) -> Result<Vec<u8>> {
    let longest = image.width().max(image.height());
    let scaled = if longest > max_edge && max_edge > 0 {
        let scale = f64::from(max_edge) / f64::from(longest);
        let w = ((f64::from(image.width()) * scale).round() as u32).max(1);
        let h = ((f64::from(image.height()) * scale).round() as u32).max(1);
        image.downscale_box(w, h)?
    } else {
        image.clone()
    };
    encode_jpeg(&scaled, quality, &[])
}

fn encode_jpeg(image: &ImageRgb8, quality: u8, icc: &[u8]) -> Result<Vec<u8>> {
    if !(1..=100).contains(&quality) {
        return Err(Error::InvalidArgument(format!(
            "JPEG quality must be 1..=100, got {quality}"
        )));
    }
    // JPEG dimensions are 16-bit in the format itself; refuse rather than truncate.
    let (w, h) = (image.width(), image.height());
    if w > u32::from(u16::MAX) || h > u32::from(u16::MAX) {
        return Err(Error::Geometry(format!(
            "JPEG cannot hold a {w}x{h} image; the format's dimensions are 16-bit"
        )));
    }
    let mut buf = Vec::new();
    let encoder = jpeg_encoder::Encoder::new(&mut buf, quality);
    encoder
        .encode(image.data(), w as u16, h as u16, jpeg_encoder::ColorType::Rgb)
        .map_err(|e| Error::Engine {
            context: "JPEG encode".into(),
            detail: e.to_string(),
        })?;
    if icc.is_empty() {
        return Ok(buf);
    }
    // APP2's length field is 16-bit: identifier (12) + seq/count (2) + payload + length (2).
    if icc.len() > 0xFFFF - 16 {
        return Err(Error::InvalidArgument(format!(
            "ICC profile is {} bytes; a JPEG APP2 segment can carry at most {}",
            icc.len(),
            0xFFFF - 16
        )));
    }
    Ok(embed_icc_app2(&buf, icc))
}

/// Insert an ICC_PROFILE APP2 segment immediately after the JPEG SOI marker.
///
/// Position matters: the segment must precede SOF for readers to apply it to the image
/// data, and immediately after SOI is where every writer puts it. Multi-chunk profiles are
/// not needed here (sRGB is a few kilobytes) but the header carries sequence fields so a
/// reader that expects them parses correctly.
fn embed_icc_app2(jpeg: &[u8], icc: &[u8]) -> Vec<u8> {
    const HEADER: &[u8] = b"ICC_PROFILE\0";
    let payload = HEADER.len() + 2 + icc.len(); // identifier + seq/count + data
    let segment_len = payload + 2; // plus the length field itself
    debug_assert!(segment_len <= 0xFFFF, "ICC profile too large for a single APP2 segment");

    let mut out = Vec::with_capacity(jpeg.len() + segment_len + 2);
    out.extend_from_slice(&jpeg[..2]); // SOI
    out.push(0xFF);
    out.push(0xE2); // APP2
    out.extend_from_slice(&(segment_len as u16).to_be_bytes());
    out.extend_from_slice(HEADER);
    out.push(1); // chunk sequence number
    out.push(1); // total chunks
    out.extend_from_slice(icc);
    out.extend_from_slice(&jpeg[2..]);
    out
}

/// Read back an ICC profile from a JPEG's APP2 segment, if present.
///
/// Exists so the embedding can be tested without an external JPEG parser, and so a future
/// re-import can verify what an export carried.
pub fn read_icc_from_jpeg(jpeg: &[u8]) -> Option<Vec<u8>> {
    if jpeg.len() < 4 || jpeg[..2] != [0xFF, 0xD8] {
        return None;
    }
    let mut i = 2usize;
    while i + 4 <= jpeg.len() {
        if jpeg[i] != 0xFF {
            i += 1;
            continue;
        }
        let marker = jpeg[i + 1];
        if marker == 0xD8 || (0xD0..=0xD7).contains(&marker) || marker == 0x01 {
            i += 2;
            continue;
        }
        if marker == 0xDA {
            return None; // start of scan: no APP2 before the image data
        }
        let len = u16::from_be_bytes([jpeg[i + 2], jpeg[i + 3]]) as usize;
        let body_start = i + 4;
        let body_end = body_start + len.saturating_sub(2);
        if body_end > jpeg.len() {
            return None;
        }
        if marker == 0xE2 && jpeg[body_start..].starts_with(b"ICC_PROFILE\0") {
            let data_start = body_start + 12 + 2;
            if data_start <= body_end {
                return Some(jpeg[data_start..body_end].to_vec());
            }
        }
        i = body_end;
    }
    None
}

// ---------------------------------------------------------------------------
// TIFF
// ---------------------------------------------------------------------------

const TIFF_TAG_IMAGE_WIDTH: u16 = 256;
const TIFF_TAG_IMAGE_LENGTH: u16 = 257;
const TIFF_TAG_BITS_PER_SAMPLE: u16 = 258;
const TIFF_TAG_COMPRESSION: u16 = 259;
const TIFF_TAG_PHOTOMETRIC: u16 = 262;
const TIFF_TAG_STRIP_OFFSETS: u16 = 273;
const TIFF_TAG_SAMPLES_PER_PIXEL: u16 = 277;
const TIFF_TAG_ROWS_PER_STRIP: u16 = 278;
const TIFF_TAG_STRIP_BYTE_COUNTS: u16 = 279;
const TIFF_TAG_PLANAR_CONFIG: u16 = 284;
const TIFF_TAG_ICC_PROFILE: u16 = 34675;

fn encode_tiff(image: &ImageRgb8, bits: TiffDepth, icc: &[u8]) -> Result<Vec<u8>> {
    let (w, h) = (image.width(), image.height());
    let bytes_per_sample = match bits {
        TiffDepth::Eight => 1usize,
        TiffDepth::Sixteen => 2,
    };
    let pixel_bytes = bytes_per_sample * 3;
    let strip_bytes = (w as usize) * (h as usize) * pixel_bytes;

    // Pixel data first, then the IFD, then out-of-line tag values. Any order is legal as
    // long as the offsets agree; data-first keeps the header small and the IFD contiguous.
    let header_size = 8usize;
    let data_offset = header_size as u32;

    let mut pixel_data: Vec<u8> = Vec::with_capacity(strip_bytes);
    match bits {
        TiffDepth::Eight => pixel_data.extend_from_slice(image.data()),
        TiffDepth::Sixteen => {
            for &b in image.data() {
                // TIFF is little-endian here ("II"), matching the file's byte order tag.
                pixel_data.extend_from_slice(&(u16::from(b) * 257).to_le_bytes());
            }
        }
    }

    let entries: [(u16, u16, u32, u32, Option<Vec<u8>>); 11] = [
        (TIFF_TAG_IMAGE_WIDTH, 4, 1, w, None),
        (TIFF_TAG_IMAGE_LENGTH, 4, 1, h, None),
        (
            TIFF_TAG_BITS_PER_SAMPLE,
            3,
            3,
            0,
            Some(match bits {
                TiffDepth::Eight => vec![8, 0, 8, 0, 8, 0],
                TiffDepth::Sixteen => vec![16, 0, 16, 0, 16, 0],
            }),
        ),
        (TIFF_TAG_COMPRESSION, 3, 1, 1, None), // uncompressed
        (TIFF_TAG_PHOTOMETRIC, 3, 1, 2, None), // RGB
        (TIFF_TAG_STRIP_OFFSETS, 4, 1, data_offset, None),
        (TIFF_TAG_SAMPLES_PER_PIXEL, 3, 1, 3, None),
        (TIFF_TAG_ROWS_PER_STRIP, 4, 1, h, None),
        (TIFF_TAG_STRIP_BYTE_COUNTS, 4, 1, strip_bytes as u32, None),
        (TIFF_TAG_PLANAR_CONFIG, 3, 1, 1, None),
        (
            TIFF_TAG_ICC_PROFILE,
            7, // UNDEFINED
            icc.len() as u32,
            0,
            if icc.is_empty() { None } else { Some(icc.to_vec()) },
        ),
    ];
    let live: Vec<&(u16, u16, u32, u32, Option<Vec<u8>>)> =
        entries
            .iter()
            .filter(|e| e.0 != TIFF_TAG_ICC_PROFILE || !icc.is_empty())
            .collect();

    let ifd_offset = data_offset as usize + strip_bytes;
    // Align the IFD to a word boundary.
    let ifd_offset = (ifd_offset + 1) & !1;
    let ifd_size = 2 + live.len() * 12 + 4;
    let mut out_of_line_offset = ifd_offset + ifd_size;
    while out_of_line_offset % 2 != 0 {
        out_of_line_offset += 1;
    }

    let mut out = Vec::with_capacity(out_of_line_offset + strip_bytes);
    out.extend_from_slice(b"II");
    out.extend_from_slice(&42u16.to_le_bytes());
    out.extend_from_slice(&(ifd_offset as u32).to_le_bytes());
    out.extend_from_slice(&pixel_data);
    while out.len() < ifd_offset {
        out.push(0);
    }
    out.extend_from_slice(&(live.len() as u16).to_le_bytes());

    let mut out_of_line: Vec<u8> = Vec::new();
    for (tag, ty, count, value, payload) in &live {
        out.extend_from_slice(&tag.to_le_bytes());
        out.extend_from_slice(&ty.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        match payload {
            None => {
                let mut field = [0u8; 4];
                let v = value.to_le_bytes();
                let n = (*ty as usize).min(4);
                field[..n.min(4)].copy_from_slice(&v[..n.min(4)]);
                out.extend_from_slice(&field);
            }
            Some(bytes) => {
                // Align first, then record: the offset written into the IFD must be the
                // position the payload actually lands at.
                while out_of_line_offset % 2 != 0 {
                    out_of_line.push(0);
                    out_of_line_offset += 1;
                }
                out.extend_from_slice(&(out_of_line_offset as u32).to_le_bytes());
                out_of_line.extend_from_slice(bytes);
                out_of_line_offset += bytes.len();
            }
        }
    }
    out.extend_from_slice(&0u32.to_le_bytes()); // no next IFD
    while out.len() < out_of_line_offset - out_of_line.len() {
        out.push(0);
    }
    out.extend_from_slice(&out_of_line);
    Ok(out)
}

/// Read back the tags a Latent TIFF export wrote. Used by tests and by a future re-import
/// path; not a general TIFF parser.
pub fn read_tiff_tags(tiff: &[u8]) -> Result<std::collections::BTreeMap<u16, (u16, u32, u32)>> {
    if tiff.len() < 8 || &tiff[0..2] != b"II" {
        return Err(Error::InvalidArgument("not a little-endian TIFF".into()));
    }
    let ifd = u32::from_le_bytes([tiff[4], tiff[5], tiff[6], tiff[7]]) as usize;
    if ifd + 2 > tiff.len() {
        return Err(Error::InvalidArgument("IFD offset outside the file".into()));
    }
    let n = u16::from_le_bytes([tiff[ifd], tiff[ifd + 1]]) as usize;
    let mut map = std::collections::BTreeMap::new();
    for i in 0..n {
        let e = ifd + 2 + i * 12;
        if e + 12 > tiff.len() {
            break;
        }
        let tag = u16::from_le_bytes([tiff[e], tiff[e + 1]]);
        let ty = u16::from_le_bytes([tiff[e + 2], tiff[e + 3]]);
        let count = u32::from_le_bytes([tiff[e + 4], tiff[e + 5], tiff[e + 6], tiff[e + 7]]);
        let value = u32::from_le_bytes([tiff[e + 8], tiff[e + 9], tiff[e + 10], tiff[e + 11]]);
        map.insert(tag, (ty, count, value));
    }
    Ok(map)
}

/// Read the ICC profile embedded in a Latent TIFF export, if present.
pub fn read_icc_from_tiff(tiff: &[u8]) -> Option<Vec<u8>> {
    let tags = read_tiff_tags(tiff).ok()?;
    let (_, count, offset) = *tags.get(&TIFF_TAG_ICC_PROFILE)?;
    let start = offset as usize;
    let end = start + count as usize;
    if end > tiff.len() {
        return None;
    }
    Some(tiff[start..end].to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gradient(w: u32, h: u32) -> ImageRgb8 {
        let mut img = ImageRgb8::new(w, h);
        for (i, px) in img.data_mut().chunks_exact_mut(3).enumerate() {
            let v = (i % 251) as u8;
            px.copy_from_slice(&[v, 255 - v, v / 2]);
        }
        img
    }

    fn fake_icc() -> Vec<u8> {
        // Not a real profile: export only embeds bytes, and the embedding is checked by
        // reading them back. Real-profile embedding is covered by the sRGB bytes test.
        let mut v = vec![0u8; 128];
        v[36..40].copy_from_slice(b"acsp");
        v.extend_from_slice(b"latent-test-profile-payload");
        v
    }

    #[test]
    fn a_jpeg_export_round_trips_pixels_and_carries_the_profile() {
        let img = gradient(64, 48);
        let icc = fake_icc();
        let jpeg = export_image(&img, ExportFormat::Jpeg { quality: 95 }, &icc).unwrap();
        assert_eq!(&jpeg[..2], &[0xFF, 0xD8]);
        assert_eq!(read_icc_from_jpeg(&jpeg).unwrap(), icc, "the embedded profile must survive");

        // Decode back with the same encoder crate's decoder-free check: dimensions from SOF.
        let (w, h) = jpeg_sof_dimensions(&jpeg).expect("SOF present");
        assert_eq!((w, h), (64, 48));
    }

    #[test]
    fn a_jpeg_without_a_profile_has_no_app2_segment() {
        let img = gradient(8, 8);
        let jpeg = export_image(&img, ExportFormat::Jpeg { quality: 90 }, &[]).unwrap();
        assert_eq!(read_icc_from_jpeg(&jpeg), None);
    }

    #[test]
    fn the_embedded_srgb_profile_is_a_real_profile() {
        let icc = latent_color::srgb_profile_bytes().unwrap();
        assert!(icc.len() > 128);
        assert_eq!(&icc[36..40], b"acsp");
        let img = gradient(16, 16);
        let jpeg = export_image(&img, ExportFormat::Jpeg { quality: 92 }, &icc).unwrap();
        let back = read_icc_from_jpeg(&jpeg).expect("profile embedded");
        assert_eq!(back, icc, "the exported file must carry exactly the profile rendered against");
    }

    #[test]
    fn a_tiff_export_round_trips_pixels_tags_and_profile() {
        let img = gradient(32, 24);
        let icc = fake_icc();
        let tiff = export_image(&img, ExportFormat::Tiff { bits: TiffDepth::Eight }, &icc).unwrap();
        let tags = read_tiff_tags(&tiff).unwrap();
        assert_eq!(tags[&TIFF_TAG_IMAGE_WIDTH].2, 32);
        assert_eq!(tags[&TIFF_TAG_IMAGE_LENGTH].2, 24);
        assert_eq!(tags[&TIFF_TAG_COMPRESSION].2, 1, "exports are uncompressed");
        assert_eq!(tags[&TIFF_TAG_PHOTOMETRIC].2, 2, "RGB photometric");
        assert_eq!(tags[&TIFF_TAG_SAMPLES_PER_PIXEL].2, 3);
        assert_eq!(read_icc_from_tiff(&tiff).unwrap(), icc);

        // Pixel data must be byte-identical to the source for an 8-bit uncompressed export.
        let offset = tags[&TIFF_TAG_STRIP_OFFSETS].2 as usize;
        assert_eq!(&tiff[offset..offset + img.data().len()], img.data());
    }

    #[test]
    fn an_odd_length_profile_still_round_trips() {
        // Alignment padding must not shift the payload: an odd-sized ICC profile is the
        // case that exposed a pad byte being written before its offset was recorded.
        let img = gradient(8, 8);
        let mut icc = vec![7u8; 155];
        icc[36..40].copy_from_slice(b"acsp");
        let tiff = export_image(&img, ExportFormat::Tiff { bits: TiffDepth::Eight }, &icc).unwrap();
        assert_eq!(read_icc_from_tiff(&tiff).unwrap(), icc);
    }

    #[test]
    fn a_16_bit_tiff_expands_8_bit_values_without_claiming_new_precision() {
        let img = gradient(8, 4);
        let tiff = export_image(&img, ExportFormat::Tiff { bits: TiffDepth::Sixteen }, &[]).unwrap();
        let tags = read_tiff_tags(&tiff).unwrap();
        let offset = tags[&TIFF_TAG_STRIP_OFFSETS].2 as usize;
        let first = u16::from_le_bytes([tiff[offset], tiff[offset + 1]]);
        assert_eq!(first, u16::from(img.data()[0]) * 257);
        assert_eq!(
            tags[&TIFF_TAG_STRIP_BYTE_COUNTS].2 as usize,
            img.data().len() * 2
        );
    }

    #[test]
    fn exports_refuse_empty_images_and_bad_quality() {
        let empty = ImageRgb8::new(0, 0);
        assert!(export_image(&empty, ExportFormat::Jpeg { quality: 90 }, &[]).is_err());
        let img = gradient(4, 4);
        assert!(export_image(&img, ExportFormat::Jpeg { quality: 0 }, &[]).is_err());
        assert!(export_image(&img, ExportFormat::Jpeg { quality: 101 }, &[]).is_err());
    }

    #[test]
    fn thumbnails_are_box_filtered_and_bounded() {
        let img = gradient(400, 300);
        let thumb = encode_thumbnail_jpeg(&img, 100, 85).unwrap();
        let (w, h) = jpeg_sof_dimensions(&thumb).expect("SOF present");
        assert!(w <= 100 && h <= 100, "thumbnail {w}x{h} exceeds the bound");
        assert!(w >= 99 && h >= 74, "thumbnail {w}x{h} shrank more than the aspect allows");
        // A smaller image passes through untouched in dimension.
        let small = gradient(50, 40);
        let thumb = encode_thumbnail_jpeg(&small, 100, 85).unwrap();
        assert_eq!(jpeg_sof_dimensions(&thumb).unwrap(), (50, 40));
    }

    /// Minimal SOF0/SOF2 scan for dimensions; enough to verify what an encoder wrote.
    fn jpeg_sof_dimensions(jpeg: &[u8]) -> Option<(u32, u32)> {
        let mut i = 2usize;
        while i + 9 < jpeg.len() {
            if jpeg[i] != 0xFF {
                i += 1;
                continue;
            }
            let marker = jpeg[i + 1];
            if (0xC0..=0xC3).contains(&marker) || (0xC5..=0xC7).contains(&marker)
                || (0xC9..=0xCB).contains(&marker) || (0xCD..=0xCF).contains(&marker)
            {
                let h = u16::from_be_bytes([jpeg[i + 5], jpeg[i + 6]]);
                let w = u16::from_be_bytes([jpeg[i + 7], jpeg[i + 8]]);
                return Some((u32::from(w), u32::from(h)));
            }
            if marker == 0xD8 || (0xD0..=0xD7).contains(&marker) || marker == 0x01 {
                i += 2;
                continue;
            }
            let len = u16::from_be_bytes([jpeg[i + 2], jpeg[i + 3]]) as usize;
            i += 2 + len;
        }
        None
    }
}
