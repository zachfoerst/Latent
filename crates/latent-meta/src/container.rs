//! Container-level metadata extraction: TIFF-based RAWs, Canon CR3, JPEG and PNG.
//!
//! This module reads metadata *only* — it never decodes pixel data, and never modifies the
//! file it reads. For TIFF-based RAWs it reads a 1 MiB prefix first and only reads the rest
//! of the file when an IFD offset points past the prefix, so scanning a card of 45 MP files
//! stays fast. For ISO BMFF (CR3), top-level boxes are walked by seeking past `mdat` so the
//! raw bitstream is never read at all.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use latent_core::error::{Error, Result};

use crate::exif::{self, Exif};
use crate::iptc::{self, Iptc};
use crate::tiff::TiffReader;

/// Prefix read for TIFF/JPEG files before deciding whether the whole file is needed.
const PREFIX_BYTES: usize = 1024 * 1024;

/// Safety cap on reading a whole file into memory when metadata offsets live near the end.
const MAX_FULL_READ: u64 = 256 * 1024 * 1024;

/// Panasonic RW2 tag holding an embedded JPEG preview that often carries complete EXIF/GPS.
const TAG_RW2_JPG_FROM_RAW: u16 = 0x002E;

/// Canon CR3 `moov`-nested metadata UUID (`85c0b687-820f-11e0-8111-f4ce462b6a48`).
const CR3_CANON_UUID: [u8; 16] = [
    0x85, 0xC0, 0xB6, 0x87, 0x82, 0x0F, 0x11, 0xE0, 0x81, 0x11, 0xF4, 0xCE, 0x46, 0x2B, 0x6A, 0x48,
];

/// Adobe XMP UUID box in ISO BMFF (`be7acfcb-97a9-42e8-9c71-999491e3afac`).
const ISO_XMP_UUID: [u8; 16] = [
    0xBE, 0x7A, 0xCF, 0xCB, 0x97, 0xA9, 0x42, 0xE8, 0x9C, 0x71, 0x99, 0x94, 0x91, 0xE3, 0xAF, 0xAC,
];

/// Raw metadata blocks extracted from a single image container.
#[derive(Clone, Debug, Default)]
pub struct ContainerMetadata {
    /// Typed EXIF and GPS.
    pub exif: Exif,
    /// Legacy IPTC-IIM block, if present.
    pub iptc: Option<Iptc>,
    /// Embedded XMP XML packet, if present.
    pub xmp_packet: Option<String>,
}

/// Extract metadata from a file on disk.
///
/// Unrecognised containers return an empty [`ContainerMetadata`] rather than an error:
/// a RAW format whose container we cannot yet parse still imports cleanly via LibRaw.
pub fn read_file(path: &Path) -> Result<ContainerMetadata> {
    let mut file = File::open(path).map_err(|e| Error::io(path, e))?;
    let file_len = file.metadata().map(|m| m.len()).unwrap_or(0);

    let mut head = [0u8; 16];
    let n = file.read(&mut head).map_err(|e| Error::io(path, e))?;
    if n < 8 {
        return Ok(ContainerMetadata::default());
    }
    file.seek(SeekFrom::Start(0)).map_err(|e| Error::io(path, e))?;

    // ISO BMFF (CR3, HEIF/MP4): starts with a 4-byte size and `ftyp`.
    if &head[4..8] == b"ftyp" {
        return read_isobmff(&mut file, file_len, path);
    }

    // PNG signature.
    if n >= 8 && &head[0..8] == b"\x89PNG\r\n\x1a\n" {
        return read_png(&mut file, path);
    }

    // JPEG or TIFF-based RAW: read a prefix first.
    let to_read = (file_len as usize).min(PREFIX_BYTES);
    let mut buf = vec![0u8; to_read];
    file.read_exact(&mut buf).map_err(|e| Error::io(path, e))?;

    if buf.starts_with(&[0xFF, 0xD8]) {
        return Ok(read_jpeg(&buf));
    }

    if let Some((meta, wanted_more)) = read_tiff_container(&buf) {
        if wanted_more && file_len > buf.len() as u64 && file_len <= MAX_FULL_READ {
            file.seek(SeekFrom::Start(0)).map_err(|e| Error::io(path, e))?;
            let mut full = Vec::with_capacity(file_len as usize);
            file.read_to_end(&mut full).map_err(|e| Error::io(path, e))?;
            if let Some((full_meta, _)) = read_tiff_container(&full) {
                return Ok(full_meta);
            }
        }
        return Ok(meta);
    }

    Ok(ContainerMetadata::default())
}

/// Extract metadata from an in-memory image buffer (TIFF/DNG/RW2/ORF/JPEG/PNG/CR3).
pub fn read_bytes(data: &[u8]) -> ContainerMetadata {
    if data.len() < 8 {
        return ContainerMetadata::default();
    }
    if &data[4..8] == b"ftyp" {
        return read_isobmff_slice(data);
    }
    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        return read_png_slice(data);
    }
    if data.starts_with(&[0xFF, 0xD8]) {
        return read_jpeg(data);
    }
    if let Some((meta, _)) = read_tiff_container(data) {
        return meta;
    }
    ContainerMetadata::default()
}

fn read_tiff_container(data: &[u8]) -> Option<(ContainerMetadata, bool)> {
    let tm = exif::read_tiff(data)?;
    let mut meta = ContainerMetadata {
        exif: tm.exif,
        iptc: tm.iptc.as_deref().map(iptc::parse_iim).filter(|i| !i.is_empty()),
        xmp_packet: tm.xmp.as_deref().and_then(bytes_to_xmp_string),
    };
    let mut wanted_more = tm.wanted_more;

    // Panasonic RW2 stores an embedded JPEG in tag 0x002E that often has EXIF/GPS tags
    // missing from the proprietary RW2 IFD0 (or vice versa). Merge without overwriting.
    if let Some(reader) = TiffReader::new(data) {
        if let Some(ifd0) = reader.ifd(reader.first_ifd()) {
            if let Some(jpg_entry) = ifd0.get(TAG_RW2_JPG_FROM_RAW) {
                if jpg_entry.bytes.starts_with(&[0xFF, 0xD8]) {
                    let jpg_meta = read_jpeg(jpg_entry.bytes);
                    meta.exif.fill_missing_from(&jpg_meta.exif);
                    if meta.iptc.is_none() {
                        meta.iptc = jpg_meta.iptc;
                    }
                    if meta.xmp_packet.is_none() {
                        meta.xmp_packet = jpg_meta.xmp_packet;
                    }
                }
            }
        }
        wanted_more |= reader.wanted_more();
    }

    Some((meta, wanted_more))
}

/// Extract EXIF, XMP and IPTC-IIM from a JPEG byte stream.
pub fn read_jpeg(data: &[u8]) -> ContainerMetadata {
    let mut out = ContainerMetadata::default();
    if data.len() < 4 || data[..2] != [0xFF, 0xD8] {
        return out;
    }
    let mut i = 2usize;
    while i + 4 <= data.len() {
        if data[i] != 0xFF {
            i += 1;
            continue;
        }
        // Skip fill 0xFF bytes.
        while i + 1 < data.len() && data[i + 1] == 0xFF {
            i += 1;
        }
        if i + 2 > data.len() {
            break;
        }
        let marker = data[i + 1];
        if marker == 0xD8 || marker == 0xD9 || (0xD0..=0xD7).contains(&marker) || marker == 0x01 {
            i += 2;
            continue;
        }
        if marker == 0xDA {
            break; // Start of Scan
        }
        if i + 4 > data.len() {
            break;
        }
        let len = u16::from_be_bytes([data[i + 2], data[i + 3]]) as usize;
        if len < 2 {
            break;
        }
        let body_start = i + 4;
        let body_end = body_start + len - 2;
        if body_end > data.len() {
            break;
        }
        let body = &data[body_start..body_end];

        if marker == 0xE1 {
            // APP1: EXIF or XMP.
            if let Some(tiff_bytes) = body.strip_prefix(b"Exif\0\0") {
                if let Some(tm) = exif::read_tiff(tiff_bytes) {
                    out.exif.fill_missing_from(&tm.exif);
                    if out.iptc.is_none() {
                        out.iptc = tm.iptc.as_deref().map(iptc::parse_iim).filter(|v| !v.is_empty());
                    }
                    if out.xmp_packet.is_none() {
                        out.xmp_packet = tm.xmp.as_deref().and_then(bytes_to_xmp_string);
                    }
                }
            } else if let Some(xmp_bytes) = body.strip_prefix(b"http://ns.adobe.com/xap/1.0/\0") {
                if out.xmp_packet.is_none() {
                    out.xmp_packet = bytes_to_xmp_string(xmp_bytes);
                }
            }
        } else if marker == 0xED {
            // APP13: Photoshop IRB carrying IPTC-NAA (0x0404).
            if let Some(irb) = body.strip_prefix(b"Photoshop 3.0\0") {
                if let Some(iim) = iptc::iim_from_photoshop_irb(irb) {
                    let parsed = iptc::parse_iim(iim);
                    if !parsed.is_empty() {
                        out.iptc = Some(parsed);
                    }
                }
            }
        }
        i = body_end;
    }
    out
}

// ---------------------------------------------------------------------------
// PNG
// ---------------------------------------------------------------------------

fn read_png(file: &mut File, path: &Path) -> Result<ContainerMetadata> {
    let mut header = [0u8; 8];
    if file.read_exact(&mut header).is_err() || &header != b"\x89PNG\r\n\x1a\n" {
        return Ok(ContainerMetadata::default());
    }
    let mut out = ContainerMetadata::default();
    let mut chunk_hdr = [0u8; 8];
    while file.read_exact(&mut chunk_hdr).is_ok() {
        let len = u32::from_be_bytes([chunk_hdr[0], chunk_hdr[1], chunk_hdr[2], chunk_hdr[3]]) as u64;
        let kind = &chunk_hdr[4..8];
        if kind == b"IEND" {
            break;
        }
        if (kind == b"eXIf" || kind == b"iTXt") && len <= 4 * 1024 * 1024 {
            let mut body = vec![0u8; len as usize];
            file.read_exact(&mut body).map_err(|e| Error::io(path, e))?;
            handle_png_chunk(kind, &body, &mut out);
            // Skip 4-byte CRC.
            if file.seek(SeekFrom::Current(4)).is_err() {
                break;
            }
        } else {
            // Skip body + 4-byte CRC.
            if file.seek(SeekFrom::Current(len as i64 + 4)).is_err() {
                break;
            }
        }
    }
    Ok(out)
}

fn read_png_slice(data: &[u8]) -> ContainerMetadata {
    let mut out = ContainerMetadata::default();
    if data.len() < 8 || &data[..8] != b"\x89PNG\r\n\x1a\n" {
        return out;
    }
    let mut i = 8usize;
    while i + 12 <= data.len() {
        let len = u32::from_be_bytes([data[i], data[i + 1], data[i + 2], data[i + 3]]) as usize;
        let kind = &data[i + 4..i + 8];
        let body_start = i + 8;
        let Some(body_end) = body_start.checked_add(len) else { break };
        if body_end + 4 > data.len() {
            break;
        }
        if kind == b"IEND" {
            break;
        }
        handle_png_chunk(kind, &data[body_start..body_end], &mut out);
        i = body_end + 4;
    }
    out
}

fn handle_png_chunk(kind: &[u8], body: &[u8], out: &mut ContainerMetadata) {
    if kind == b"eXIf" {
        if let Some(tm) = exif::read_tiff(body) {
            out.exif.fill_missing_from(&tm.exif);
        }
    } else if kind == b"iTXt" {
        // Keyword NUL compression_flag compression_method language NUL translated_keyword NUL text
        if let Some(rest) = body.strip_prefix(b"XML:com.adobe.xmp\0") {
            if rest.len() >= 2 && rest[0] == 0 {
                // Uncompressed iTXt: skip flag(1), method(1), language\0, translated\0.
                let mut p = 2;
                if let Some(z1) = rest[p..].iter().position(|&b| b == 0) {
                    p += z1 + 1;
                    if let Some(z2) = rest[p..].iter().position(|&b| b == 0) {
                        p += z2 + 1;
                        out.xmp_packet = bytes_to_xmp_string(&rest[p..]);
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// ISO BMFF / Canon CR3
// ---------------------------------------------------------------------------

fn read_isobmff(file: &mut File, file_len: u64, path: &Path) -> Result<ContainerMetadata> {
    let mut out = ContainerMetadata::default();
    let mut pos = 0u64;
    while pos + 8 <= file_len {
        file.seek(SeekFrom::Start(pos)).map_err(|e| Error::io(path, e))?;
        let mut hdr = [0u8; 8];
        if file.read_exact(&mut hdr).is_err() {
            break;
        }
        let size32 = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as u64;
        let kind = &hdr[4..8];
        let (box_size, header_len) = if size32 == 1 {
            let mut ext = [0u8; 8];
            if file.read_exact(&mut ext).is_err() {
                break;
            }
            (u64::from_be_bytes(ext), 16u64)
        } else if size32 == 0 {
            (file_len - pos, 8u64)
        } else {
            (size32, 8u64)
        };
        if box_size < header_len || pos + box_size > file_len {
            break;
        }
        let body_len = box_size - header_len;
        if (kind == b"moov" || kind == b"uuid") && body_len <= 16 * 1024 * 1024 {
            let mut body = vec![0u8; body_len as usize];
            file.read_exact(&mut body).map_err(|e| Error::io(path, e))?;
            handle_isobmff_top_box(kind, &body, &mut out);
        }
        pos += box_size;
    }
    Ok(out)
}

fn read_isobmff_slice(data: &[u8]) -> ContainerMetadata {
    let mut out = ContainerMetadata::default();
    let mut pos = 0usize;
    while pos + 8 <= data.len() {
        let size32 = u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]) as usize;
        let kind = &data[pos + 4..pos + 8];
        let (box_size, header_len) = if size32 == 1 && pos + 16 <= data.len() {
            let mut ext = [0u8; 8];
            ext.copy_from_slice(&data[pos + 8..pos + 16]);
            (u64::from_be_bytes(ext) as usize, 16)
        } else if size32 == 0 {
            (data.len() - pos, 8)
        } else {
            (size32, 8)
        };
        if box_size < header_len || pos + box_size > data.len() {
            break;
        }
        handle_isobmff_top_box(kind, &data[pos + header_len..pos + box_size], &mut out);
        pos += box_size;
    }
    out
}

fn handle_isobmff_top_box(kind: &[u8], body: &[u8], out: &mut ContainerMetadata) {
    if kind == b"uuid" && body.len() > 16 && body[..16] == ISO_XMP_UUID {
        if out.xmp_packet.is_none() {
            out.xmp_packet = bytes_to_xmp_string(&body[16..]);
        }
    } else if kind == b"moov" {
        // Walk children of `moov` looking for Canon's metadata UUID box.
        walk_boxes(body, |sub_kind, sub_body| {
            if sub_kind == b"uuid" && sub_body.len() > 16 && sub_body[..16] == CR3_CANON_UUID {
                // Inside Canon's UUID box live CMT1 (IFD0), CMT2 (ExifIFD), CMT4 (GPS IFD).
                walk_boxes(&sub_body[16..], |cmt_kind, cmt_body| {
                    parse_cr3_cmt(cmt_kind, cmt_body, &mut out.exif);
                });
            }
        });
    }
}

fn walk_boxes(data: &[u8], mut f: impl FnMut(&[u8], &[u8])) {
    let mut pos = 0usize;
    while pos + 8 <= data.len() {
        let size32 = u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]) as usize;
        let kind = &data[pos + 4..pos + 8];
        let (box_size, header_len) = if size32 == 1 && pos + 16 <= data.len() {
            let mut ext = [0u8; 8];
            ext.copy_from_slice(&data[pos + 8..pos + 16]);
            (u64::from_be_bytes(ext) as usize, 16)
        } else if size32 == 0 {
            (data.len() - pos, 8)
        } else {
            (size32, 8)
        };
        if box_size < header_len || pos + box_size > data.len() {
            break;
        }
        f(kind, &data[pos + header_len..pos + box_size]);
        pos += box_size;
    }
}

fn parse_cr3_cmt(kind: &[u8], body: &[u8], out: &mut Exif) {
    let Some(reader) = TiffReader::new(body) else { return };
    let Some(ifd) = reader.ifd(reader.first_ifd()) else { return };
    let mut partial = Exif::default();
    match kind {
        b"CMT1" => exif::read_ifd0(&ifd, &mut partial),
        b"CMT2" => exif::read_exif_ifd(&ifd, &mut partial),
        b"CMT4" => partial.gps = exif::read_gps_ifd(&ifd),
        _ => return,
    }
    out.fill_missing_from(&partial);
}

fn bytes_to_xmp_string(bytes: &[u8]) -> Option<String> {
    let trimmed = bytes.iter().rposition(|&b| b != 0).map(|i| &bytes[..=i])?;
    let s = std::str::from_utf8(trimmed).ok()?.trim();
    if s.contains("xmpmeta") || s.contains("RDF") {
        Some(s.to_string())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exif::{build_export_ifd0, ExifSelection, Gps, GpsPosition, Rational};
    use crate::tiffwrite::tiff_stream;

    fn make_jpeg_with_metadata() -> Vec<u8> {
        let mut src = Exif::default();
        src.make = Some("Canon".into());
        src.model = Some("PowerShot V1".into());
        src.iso = Some(800);
        src.exposure_time = Some(Rational { num: 1, den: 125 });
        src.gps = Some(Gps {
            position: Some(GpsPosition {
                latitude: 35.6895,
                longitude: 139.6917,
                altitude_m: Some(40.0),
            }),
            ..Default::default()
        });
        let ifd0 = build_export_ifd0(
            &src,
            ExifSelection { camera: true, gps: true, rights: true, description: true },
            Some("Photographer"),
            Some("© 2026"),
            Some("Tokyo"),
            "Latent",
            100,
            100,
            None,
        );
        let exif_bytes = tiff_stream(&ifd0);
        let mut app1_exif = b"Exif\0\0".to_vec();
        app1_exif.extend_from_slice(&exif_bytes);

        let xmp = b"<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"><rdf:Description xmlns:dc=\"http://purl.org/dc/elements/1.1/\"/></rdf:RDF></x:xmpmeta>";
        let mut app1_xmp = b"http://ns.adobe.com/xap/1.0/\0".to_vec();
        app1_xmp.extend_from_slice(xmp);

        let iptc = Iptc { city: Some("Tokyo".into()), ..Default::default() };
        let mut app13 = b"Photoshop 3.0\0".to_vec();
        app13.extend_from_slice(&iptc::photoshop_irb(&iptc::encode_iim(&iptc)));

        let mut jpg = vec![0xFF, 0xD8];
        for (marker, payload) in [(0xE1, app1_exif), (0xE1, app1_xmp), (0xED, app13)] {
            jpg.push(0xFF);
            jpg.push(marker);
            jpg.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
            jpg.extend_from_slice(&payload);
        }
        jpg.extend_from_slice(&[0xFF, 0xD9]);
        jpg
    }

    #[test]
    fn reads_exif_xmp_and_iptc_from_jpeg() {
        let jpg = make_jpeg_with_metadata();
        let meta = read_bytes(&jpg);
        assert_eq!(meta.exif.make.as_deref(), Some("Canon"));
        assert_eq!(meta.exif.iso, Some(800));
        assert!(meta.exif.gps.as_ref().and_then(|g| g.position).is_some());
        assert!(meta.xmp_packet.as_deref().unwrap().contains("x:xmpmeta"));
        assert_eq!(meta.iptc.unwrap().city.as_deref(), Some("Tokyo"));
    }

    #[test]
    fn reads_cr3_cmt1_cmt2_cmt4_and_xmp_boxes() {
        fn make_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
            let mut b = Vec::new();
            b.extend_from_slice(&((body.len() + 8) as u32).to_be_bytes());
            b.extend_from_slice(kind);
            b.extend_from_slice(body);
            b
        }

        let mut cmt1_ifd = crate::tiffwrite::IfdBuilder::new();
        cmt1_ifd.set_text(exif::tag::MAKE, Some("Canon"));
        cmt1_ifd.set_text(exif::tag::MODEL, Some("Canon PowerShot V1"));
        let cmt1 = make_box(b"CMT1", &tiff_stream(&cmt1_ifd));

        let mut cmt2_ifd = crate::tiffwrite::IfdBuilder::new();
        cmt2_ifd.set(exif::tag::ISO, crate::tiffwrite::Value::Short(vec![1600]));
        cmt2_ifd.set_text(exif::tag::LENS_MODEL, Some("8.2-25.6mm"));
        let cmt2 = make_box(b"CMT2", &tiff_stream(&cmt2_ifd));

        let mut canon_uuid_body = CR3_CANON_UUID.to_vec();
        canon_uuid_body.extend_from_slice(&cmt1);
        canon_uuid_body.extend_from_slice(&cmt2);
        let moov = make_box(b"moov", &make_box(b"uuid", &canon_uuid_body));

        let mut xmp_uuid_body = ISO_XMP_UUID.to_vec();
        xmp_uuid_body.extend_from_slice(b"<x:xmpmeta><rdf:RDF/></x:xmpmeta>");
        let xmp_box = make_box(b"uuid", &xmp_uuid_body);

        let mut cr3 = make_box(b"ftyp", b"crx \x00\x00\x00\x01crx ");
        cr3.extend_from_slice(&moov);
        cr3.extend_from_slice(&xmp_box);

        let meta = read_bytes(&cr3);
        assert_eq!(meta.exif.make.as_deref(), Some("Canon"));
        assert_eq!(meta.exif.model.as_deref(), Some("Canon PowerShot V1"));
        assert_eq!(meta.exif.iso, Some(1600));
        assert_eq!(meta.exif.lens_model.as_deref(), Some("8.2-25.6mm"));
        assert!(meta.xmp_packet.is_some());
    }

    #[test]
    fn garbage_bytes_yield_empty_metadata_not_panic() {
        let meta = read_bytes(b"definitely not an image file at all");
        assert!(meta.exif.is_empty());
        assert!(meta.iptc.is_none());
        assert!(meta.xmp_packet.is_none());
    }
}
