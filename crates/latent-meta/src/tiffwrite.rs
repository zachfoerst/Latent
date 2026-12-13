//! A minimal little-endian TIFF/IFD writer.
//!
//! Used for two things: the EXIF block of an exported JPEG (an APP1 segment holding a TIFF
//! stream) and the tag directory of an exported TIFF. Both need nested IFDs (EXIF and GPS
//! sub-IFDs reached through pointer tags), which is the only reason this is more than a
//! few lines.
//!
//! Layout of one serialised IFD: the entry table, then every out-of-line value, then each
//! child IFD (recursively). Everything is 2-byte aligned, as TIFF requires, and every
//! offset is absolute: the caller says where the IFD will start in the final file.

use std::collections::BTreeMap;

use crate::tiff::field;

/// One tag value.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    /// ASCII text; a NUL terminator is added. Non-ASCII UTF-8 is written as-is, which is
    /// what every current camera and editor does despite the type's name.
    Ascii(String),
    /// Unsigned bytes.
    Byte(Vec<u8>),
    /// 16-bit unsigned values.
    Short(Vec<u16>),
    /// 32-bit unsigned values.
    Long(Vec<u32>),
    /// Unsigned rationals.
    Rational(Vec<(u32, u32)>),
    /// Signed rationals.
    SRational(Vec<(i32, i32)>),
    /// Opaque bytes.
    Undefined(Vec<u8>),
}

impl Value {
    fn ty(&self) -> u16 {
        match self {
            Value::Ascii(_) => field::ASCII,
            Value::Byte(_) => field::BYTE,
            Value::Short(_) => field::SHORT,
            Value::Long(_) => field::LONG,
            Value::Rational(_) => field::RATIONAL,
            Value::SRational(_) => field::SRATIONAL,
            Value::Undefined(_) => field::UNDEFINED,
        }
    }

    fn encode(&self) -> (u32, Vec<u8>) {
        match self {
            Value::Ascii(s) => {
                let mut b = s.as_bytes().to_vec();
                b.push(0);
                (b.len() as u32, b)
            }
            Value::Byte(b) | Value::Undefined(b) => (b.len() as u32, b.clone()),
            Value::Short(v) => (v.len() as u32, v.iter().flat_map(|x| x.to_le_bytes()).collect()),
            Value::Long(v) => (v.len() as u32, v.iter().flat_map(|x| x.to_le_bytes()).collect()),
            Value::Rational(v) => (
                v.len() as u32,
                v.iter()
                    .flat_map(|(n, d)| n.to_le_bytes().into_iter().chain(d.to_le_bytes()))
                    .collect(),
            ),
            Value::SRational(v) => (
                v.len() as u32,
                v.iter()
                    .flat_map(|(n, d)| n.to_le_bytes().into_iter().chain(d.to_le_bytes()))
                    .collect(),
            ),
        }
    }
}

/// An IFD under construction: tag values plus child IFDs reached through pointer tags.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct IfdBuilder {
    values: BTreeMap<u16, Value>,
    children: BTreeMap<u16, IfdBuilder>,
}

impl IfdBuilder {
    /// An empty IFD.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set (or replace) a tag.
    pub fn set(&mut self, tag: u16, value: Value) -> &mut Self {
        self.values.insert(tag, value);
        self
    }

    /// Set a text tag, skipping empty strings.
    pub fn set_text(&mut self, tag: u16, text: Option<&str>) -> &mut Self {
        if let Some(t) = text.map(str::trim).filter(|t| !t.is_empty()) {
            self.values.insert(tag, Value::Ascii(t.to_string()));
        }
        self
    }

    /// Attach a child IFD under `pointer_tag` (e.g. 0x8769 for EXIF). An empty child is
    /// dropped, so a pointer to nothing is never written.
    pub fn set_child(&mut self, pointer_tag: u16, child: IfdBuilder) -> &mut Self {
        if child.is_empty() {
            self.children.remove(&pointer_tag);
        } else {
            self.children.insert(pointer_tag, child);
        }
        self
    }

    /// True when the IFD has no tags and no children.
    pub fn is_empty(&self) -> bool {
        self.values.is_empty() && self.children.is_empty()
    }

    /// Tag value, if set.
    pub fn get(&self, tag: u16) -> Option<&Value> {
        self.values.get(&tag)
    }

    /// Child IFD, if set.
    pub fn child(&self, pointer_tag: u16) -> Option<&IfdBuilder> {
        self.children.get(&pointer_tag)
    }

    /// Number of entries the IFD's table will hold.
    pub fn entry_count(&self) -> usize {
        self.values.len() + self.children.len()
    }

    /// Serialise as if the first byte of the result sits at absolute file offset `base`.
    /// `base` must be even. The next-IFD field is written as `next_ifd`.
    pub fn serialize(&self, base: u32, next_ifd: u32) -> Vec<u8> {
        debug_assert!(base % 2 == 0, "IFDs must start on a word boundary");
        let n = self.entry_count();
        let table_len = 2 + n * 12 + 4;
        let mut cursor = base as usize + table_len;

        // Out-of-line values, in tag order.
        let mut ool: Vec<u8> = Vec::new();
        let mut value_fields: BTreeMap<u16, (u16, u32, [u8; 4])> = BTreeMap::new();
        for (&tag, value) in &self.values {
            let (count, bytes) = value.encode();
            let mut field4 = [0u8; 4];
            if bytes.len() <= 4 {
                field4[..bytes.len()].copy_from_slice(&bytes);
            } else {
                field4 = (cursor as u32).to_le_bytes();
                ool.extend_from_slice(&bytes);
                cursor += bytes.len();
                if cursor % 2 != 0 {
                    ool.push(0);
                    cursor += 1;
                }
            }
            value_fields.insert(tag, (value.ty(), count, field4));
        }

        // Children follow, each serialised at its now-known offset.
        let mut child_bytes: Vec<u8> = Vec::new();
        for (&tag, child) in &self.children {
            let offset = cursor as u32;
            let bytes = child.serialize(offset, 0);
            cursor += bytes.len();
            child_bytes.extend_from_slice(&bytes);
            if cursor % 2 != 0 {
                child_bytes.push(0);
                cursor += 1;
            }
            value_fields.insert(tag, (field::LONG, 1, offset.to_le_bytes()));
        }

        let mut out = Vec::with_capacity(cursor - base as usize);
        out.extend_from_slice(&(n as u16).to_le_bytes());
        for (tag, (ty, count, field4)) in &value_fields {
            out.extend_from_slice(&tag.to_le_bytes());
            out.extend_from_slice(&ty.to_le_bytes());
            out.extend_from_slice(&count.to_le_bytes());
            out.extend_from_slice(field4);
        }
        out.extend_from_slice(&next_ifd.to_le_bytes());
        out.extend_from_slice(&ool);
        out.extend_from_slice(&child_bytes);
        debug_assert_eq!(out.len(), cursor - base as usize);
        out
    }
}

/// A complete little-endian TIFF stream whose IFD0 is `ifd0`, placed right after the
/// 8-byte header. This is exactly the payload of a JPEG EXIF segment after `Exif\0\0`.
pub fn tiff_stream(ifd0: &IfdBuilder) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"II");
    out.extend_from_slice(&42u16.to_le_bytes());
    out.extend_from_slice(&8u32.to_le_bytes());
    out.extend_from_slice(&ifd0.serialize(8, 0));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tiff::TiffReader;

    #[test]
    fn round_trips_through_the_reader_including_children() {
        let mut gps = IfdBuilder::new();
        gps.set(1, Value::Ascii("N".into()));
        gps.set(2, Value::Rational(vec![(47, 1), (36, 1), (1234, 100)]));
        let mut exif = IfdBuilder::new();
        exif.set(0x829A, Value::Rational(vec![(1, 250)]));
        exif.set(0x8827, Value::Short(vec![400]));
        let mut ifd0 = IfdBuilder::new();
        ifd0.set_text(0x010F, Some("Panasonic"));
        ifd0.set_text(0x8298, Some("© 2026 Someone Ünïcode"));
        ifd0.set_text(0x013B, Some("   ")); // empty after trim: not written
        ifd0.set_child(0x8769, exif);
        ifd0.set_child(0x8825, gps);
        ifd0.set_child(0xA005, IfdBuilder::new()); // empty child: not written

        let bytes = tiff_stream(&ifd0);
        let r = TiffReader::new(&bytes).unwrap();
        let ifd = r.ifd(r.first_ifd()).unwrap();
        assert_eq!(ifd.entries.len(), 4);
        assert_eq!(ifd.get(0x010F).unwrap().text().as_deref(), Some("Panasonic"));
        assert_eq!(ifd.get(0x8298).unwrap().text().as_deref(), Some("© 2026 Someone Ünïcode"));
        assert!(ifd.get(0x013B).is_none());
        assert!(ifd.get(0xA005).is_none());
        let tags: Vec<u16> = ifd.entries.iter().map(|e| e.tag).collect();
        let mut sorted = tags.clone();
        sorted.sort();
        assert_eq!(tags, sorted, "TIFF requires ascending tag order");

        let exif = r.sub_ifd(&ifd, 0x8769).unwrap();
        assert_eq!(exif.get(0x829A).unwrap().rationals(), vec![(1, 250)]);
        assert_eq!(exif.get(0x8827).unwrap().uint(), Some(400));
        let gps = r.sub_ifd(&ifd, 0x8825).unwrap();
        assert_eq!(gps.get(1).unwrap().text().as_deref(), Some("N"));
        assert_eq!(gps.get(2).unwrap().rationals(), vec![(47, 1), (36, 1), (1234, 100)]);
        assert!(!r.wanted_more());
    }

    #[test]
    fn serialisation_respects_a_nonzero_base() {
        let mut ifd0 = IfdBuilder::new();
        ifd0.set_text(0x010F, Some("A long enough make string"));
        let base = 1000u32;
        let body = ifd0.serialize(base, 0);
        let mut file = vec![0u8; base as usize];
        file[0..2].copy_from_slice(b"II");
        file[2..4].copy_from_slice(&42u16.to_le_bytes());
        file[4..8].copy_from_slice(&base.to_le_bytes());
        file.extend_from_slice(&body);
        let r = TiffReader::new(&file).unwrap();
        let ifd = r.ifd(base).unwrap();
        assert_eq!(ifd.get(0x010F).unwrap().text().as_deref(), Some("A long enough make string"));
    }
}
