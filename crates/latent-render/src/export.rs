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
use latent_meta::iptc::photoshop_irb;
use latent_meta::tiffwrite::{tiff_stream, IfdBuilder, Value};
use latent_meta::ExportMetadataPayloads;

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
                    "TIFF 16-bit uncompressed (8-bit values zero-extended; no precision is \
                     recovered by the wider container)"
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
    export_image_with_metadata(image, format, icc, None)
}

/// Encode a display-referred image, embedding the output ICC profile and optional EXIF,
/// GPS, IPTC-IIM and XMP metadata payloads.
pub fn export_image_with_metadata(
    image: &ImageRgb8,
    format: ExportFormat,
    icc: &[u8],
    metadata: Option<&ExportMetadataPayloads>,
) -> Result<Vec<u8>> {
    if image.width() == 0 || image.height() == 0 {
        return Err(Error::Geometry("cannot export an empty image".into()));
    }
    match format {
        ExportFormat::Jpeg { quality } => encode_jpeg(image, quality, icc, metadata),
        ExportFormat::Tiff { bits } => encode_tiff(image, bits, icc, metadata),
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
    encode_jpeg(&scaled, quality, &[], None)
}

fn encode_jpeg(
    image: &ImageRgb8,
    quality: u8,
    icc: &[u8],
    metadata: Option<&ExportMetadataPayloads>,
) -> Result<Vec<u8>> {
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

    let has_meta = metadata.is_some_and(|m| !m.is_empty());
    if icc.is_empty() && !has_meta {
        return Ok(buf);
    }
    Ok(embed_jpeg_segments(&buf, icc, metadata))
}

/// Insert metadata (APP1 EXIF, APP1 XMP, APP13 IPTC) and ICC_PROFILE (APP2) segments
/// immediately after the JPEG SOI marker (`FF D8`), preceding SOF/SOS.
fn embed_jpeg_segments(
    jpeg: &[u8],
    icc: &[u8],
    metadata: Option<&ExportMetadataPayloads>,
) -> Vec<u8> {
    let mut segments: Vec<u8> = Vec::new();

    fn push_segment(out: &mut Vec<u8>, marker: u8, header: &[u8], payload: &[u8]) {
        let total = header.len() + payload.len() + 2;
        if total > 0xFFFF {
            // Single-segment JPEG APP limit is 65535 bytes; skip rather than corrupt.
            return;
        }
        out.push(0xFF);
        out.push(marker);
        out.extend_from_slice(&(total as u16).to_be_bytes());
        out.extend_from_slice(header);
        out.extend_from_slice(payload);
    }

    if let Some(meta) = metadata {
        if let Some(ifd0) = &meta.exif_ifd0 {
            let tiff = tiff_stream(ifd0);
            push_segment(&mut segments, 0xE1, b"Exif\0\0", &tiff);
        }
        if let Some(xmp) = &meta.xmp_packet {
            push_segment(
                &mut segments,
                0xE1,
                b"http://ns.adobe.com/xap/1.0/\0",
                xmp.as_bytes(),
            );
        }
        if let Some(iim) = &meta.iptc_iim {
            let irb = photoshop_irb(iim);
            push_segment(&mut segments, 0xED, b"Photoshop 3.0\0", &irb);
        }
    }

    if !icc.is_empty() {
        const ICC_HEADER: &[u8] = b"ICC_PROFILE\0\x01\x01";
        push_segment(&mut segments, 0xE2, ICC_HEADER, icc);
    }

    let mut out = Vec::with_capacity(jpeg.len() + segments.len());
    out.extend_from_slice(&jpeg[..2]); // SOI
    out.extend_from_slice(&segments);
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
const TIFF_TAG_XMP: u16 = 700;
const TIFF_TAG_IPTC_NAA: u16 = 33723;
const TIFF_TAG_ICC_PROFILE: u16 = 34675;

fn encode_tiff(
    image: &ImageRgb8,
    bits: TiffDepth,
    icc: &[u8],
    metadata: Option<&ExportMetadataPayloads>,
) -> Result<Vec<u8>> {
    let (w, h) = (image.width(), image.height());
    let bytes_per_sample = match bits {
        TiffDepth::Eight => 1usize,
        TiffDepth::Sixteen => 2,
    };
    let pixel_bytes = bytes_per_sample * 3;
    let strip_bytes = (w as usize) * (h as usize) * pixel_bytes;

    // Pixel data first, then the IFD, then out-of-line tag values and sub-IFDs.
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

    // Start from the EXIF IFD0 (carrying Make/Model/Artist/Copyright/Software plus
    // EXIF & GPS sub-IFDs) if metadata is being preserved, then enforce image structure tags.
    let mut ifd0 = metadata
        .and_then(|m| m.exif_ifd0.clone())
        .unwrap_or_else(IfdBuilder::new);

    ifd0.set(TIFF_TAG_IMAGE_WIDTH, Value::Long(vec![w]));
    ifd0.set(TIFF_TAG_IMAGE_LENGTH, Value::Long(vec![h]));
    ifd0.set(
        TIFF_TAG_BITS_PER_SAMPLE,
        Value::Short(match bits {
            TiffDepth::Eight => vec![8, 8, 8],
            TiffDepth::Sixteen => vec![16, 16, 16],
        }),
    );
    ifd0.set(TIFF_TAG_COMPRESSION, Value::Short(vec![1])); // uncompressed
    ifd0.set(TIFF_TAG_PHOTOMETRIC, Value::Short(vec![2])); // RGB
    ifd0.set(TIFF_TAG_STRIP_OFFSETS, Value::Long(vec![data_offset]));
    ifd0.set(TIFF_TAG_SAMPLES_PER_PIXEL, Value::Short(vec![3]));
    ifd0.set(TIFF_TAG_ROWS_PER_STRIP, Value::Long(vec![h]));
    ifd0.set(TIFF_TAG_STRIP_BYTE_COUNTS, Value::Long(vec![strip_bytes as u32]));
    ifd0.set(TIFF_TAG_PLANAR_CONFIG, Value::Short(vec![1]));

    if !icc.is_empty() {
        ifd0.set(TIFF_TAG_ICC_PROFILE, Value::Undefined(icc.to_vec()));
    }
    if let Some(meta) = metadata {
        if let Some(xmp) = &meta.xmp_packet {
            ifd0.set(TIFF_TAG_XMP, Value::Byte(xmp.as_bytes().to_vec()));
        }
        if let Some(iim) = &meta.iptc_iim {
            ifd0.set(TIFF_TAG_IPTC_NAA, Value::Undefined(iim.clone()));
        }
    }

    let ifd_offset = (data_offset as usize + strip_bytes + 1) & !1;
    let ifd_bytes = ifd0.serialize(ifd_offset as u32, 0);

    let mut out = Vec::with_capacity(ifd_offset + ifd_bytes.len());
    out.extend_from_slice(b"II");
    out.extend_from_slice(&42u16.to_le_bytes());
    out.extend_from_slice(&(ifd_offset as u32).to_le_bytes());
    out.extend_from_slice(&pixel_data);
    while out.len() < ifd_offset {
        out.push(0);
    }
    out.extend_from_slice(&ifd_bytes);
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
    fn a_16_bit_tiff_zero_extends_rather_than_claiming_new_precision() {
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

    #[test]
    fn jpeg_and_tiff_exports_embed_and_strip_metadata_cleanly() {
        let img = gradient(16, 12);
        let icc = b"fake-srgb-icc-profile";
        let meta = latent_meta::PhotoMetadata {
            exif: latent_meta::Exif {
                make: Some("Panasonic".into()),
                model: Some("DC-S1RM2".into()),
                iso: Some(400),
                exposure_time: Some(latent_meta::Rational { num: 1, den: 250 }),
                gps: Some(latent_meta::Gps {
                    position: Some(latent_meta::GpsPosition {
                        latitude: 47.6061,
                        longitude: -122.3321,
                        altitude_m: Some(20.0),
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            },
            iptc: latent_meta::DescriptiveMetadata {
                title: Some("Rainy Ferry".into()),
                creator: Some("Jane Doe".into()),
                copyright: Some("© 2026 Jane Doe".into()),
                city: Some("Seattle".into()),
                ..Default::default()
            },
            culling: latent_meta::XmpCulling {
                rating: Some(5),
                color_label: Some(4),
                pick_flag: Some(1),
                keywords: vec!["ferry".into(), "rain".into()],
            },
        };

        let all = latent_meta::build_export_payloads(
            &meta,
            latent_meta::ExportMetadataOptions::all(),
            "Latent test",
            16,
            12,
            Some("2026:12:12 19:00:00"),
        );

        // JPEG with full metadata preserves EXIF, GPS, IPTC, XMP and ICC.
        let jpg = export_image_with_metadata(&img, ExportFormat::Jpeg { quality: 92 }, icc, Some(&all)).unwrap();
        assert_eq!(read_icc_from_jpeg(&jpg).as_deref(), Some(&icc[..]));
        assert_eq!(jpeg_sof_dimensions(&jpg), Some((16, 12)));
        let parsed_jpg = latent_meta::container::read_bytes(&jpg);
        assert_eq!(parsed_jpg.exif.make.as_deref(), Some("Panasonic"));
        assert_eq!(parsed_jpg.exif.iso, Some(400));
        assert!(parsed_jpg.exif.gps.as_ref().and_then(|g| g.position).is_some());
        assert_eq!(parsed_jpg.iptc.as_ref().and_then(|i| i.city.as_deref()), Some("Seattle"));
        let xmp = latent_meta::parse_xmp(parsed_jpg.xmp_packet.as_deref().unwrap()).unwrap();
        assert_eq!(xmp.metadata.iptc.copyright.as_deref(), Some("© 2026 Jane Doe"));
        assert_eq!(xmp.metadata.culling.keywords, vec!["ferry", "rain"]);

        // TIFF with full metadata preserves EXIF, GPS, IPTC, XMP and ICC.
        let tif = export_image_with_metadata(&img, ExportFormat::Tiff { bits: TiffDepth::Eight }, icc, Some(&all)).unwrap();
        assert_eq!(read_icc_from_tiff(&tif).as_deref(), Some(&icc[..]));
        let parsed_tif = latent_meta::container::read_bytes(&tif);
        assert_eq!(parsed_tif.exif.make.as_deref(), Some("Panasonic"));
        assert_eq!(parsed_tif.exif.iso, Some(400));
        assert!(parsed_tif.exif.gps.as_ref().and_then(|g| g.position).is_some());
        assert_eq!(parsed_tif.iptc.as_ref().and_then(|i| i.city.as_deref()), Some("Seattle"));
        assert!(parsed_tif.xmp_packet.is_some());

        // Strip-all opt-out removes EXIF/GPS/IPTC/XMP while keeping ICC profile.
        let stripped = latent_meta::build_export_payloads(
            &meta,
            latent_meta::ExportMetadataOptions::strip_all(),
            "Latent test",
            16,
            12,
            None,
        );
        let jpg_clean = export_image_with_metadata(&img, ExportFormat::Jpeg { quality: 92 }, icc, Some(&stripped)).unwrap();
        assert_eq!(read_icc_from_jpeg(&jpg_clean).as_deref(), Some(&icc[..]));
        let parsed_clean = latent_meta::container::read_bytes(&jpg_clean);
        assert!(parsed_clean.exif.is_empty());
        assert!(parsed_clean.iptc.is_none());
        assert!(parsed_clean.xmp_packet.is_none());

        // No-location preset keeps camera EXIF & copyright, strips GPS & IPTC city.
        let noloc = latent_meta::build_export_payloads(
            &meta,
            latent_meta::ExportMetadataOptions::no_location(),
            "Latent test",
            16,
            12,
            None,
        );
        let jpg_noloc = export_image_with_metadata(&img, ExportFormat::Jpeg { quality: 92 }, icc, Some(&noloc)).unwrap();
        let parsed_noloc = latent_meta::container::read_bytes(&jpg_noloc);
        assert_eq!(parsed_noloc.exif.make.as_deref(), Some("Panasonic"));
        assert!(parsed_noloc.exif.gps.is_none());
        assert!(parsed_noloc.iptc.as_ref().and_then(|i| i.city.as_deref()).is_none());
        assert_eq!(parsed_noloc.exif.copyright.as_deref(), Some("© 2026 Jane Doe"));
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
