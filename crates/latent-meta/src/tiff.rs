//! A small, bounds-checked TIFF/IFD reader.
//!
//! Almost every RAW format is a TIFF variant (DNG, NEF, ARW, CR2, PEF, RW2, ORF, ...), and the
//! EXIF block inside a JPEG or a CR3 is a TIFF stream too, so this one reader covers most of
//! what [`crate::container`] has to parse. It is deliberately not a general TIFF library: it
//! reads IFD entries and hands back their values; it never decodes image data.
//!
//! Every offset read from a file is untrusted. Reads past the end of the buffer return `None`
//! rather than panicking, entry counts and value sizes are bounded, and IFD chains are
//! loop-checked. When an offset points beyond the bytes this reader was given but the caller
//! knows the file is longer, [`TiffReader::wanted_more`] reports it so the caller can retry
//! with the whole file instead of silently returning partial metadata.

use std::cell::Cell;
use std::collections::HashSet;

/// Byte order of a TIFF stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ByteOrder {
    /// `II`: Intel, little-endian.
    Little,
    /// `MM`: Motorola, big-endian.
    Big,
}

/// TIFF field types (TIFF 6.0 §2 plus the TIFF-EP/EXIF additions).
pub mod field {
    /// 8-bit unsigned.
    pub const BYTE: u16 = 1;
    /// NUL-terminated 7-bit ASCII (in practice: whatever bytes the camera wrote).
    pub const ASCII: u16 = 2;
    /// 16-bit unsigned.
    pub const SHORT: u16 = 3;
    /// 32-bit unsigned.
    pub const LONG: u16 = 4;
    /// Two LONGs: numerator, denominator.
    pub const RATIONAL: u16 = 5;
    /// 8-bit signed.
    pub const SBYTE: u16 = 6;
    /// Opaque bytes.
    pub const UNDEFINED: u16 = 7;
    /// 16-bit signed.
    pub const SSHORT: u16 = 8;
    /// 32-bit signed.
    pub const SLONG: u16 = 9;
    /// Two SLONGs.
    pub const SRATIONAL: u16 = 10;
    /// IEEE single.
    pub const FLOAT: u16 = 11;
    /// IEEE double.
    pub const DOUBLE: u16 = 12;
    /// A LONG that is an IFD offset.
    pub const IFD: u16 = 13;

    /// Size in bytes of one element of `ty`, or `None` for an unknown type.
    pub fn size(ty: u16) -> Option<usize> {
        Some(match ty {
            BYTE | ASCII | SBYTE | UNDEFINED => 1,
            SHORT | SSHORT => 2,
            LONG | SLONG | FLOAT | IFD => 4,
            RATIONAL | SRATIONAL | DOUBLE => 8,
            _ => return None,
        })
    }
}

/// Upper bound on entries in one IFD. Real files have well under 200; a count in the
/// thousands means the offset landed in pixel data.
const MAX_ENTRIES: usize = 1024;

/// Upper bound on one entry's value size. Generous enough for an embedded XMP packet, an
/// ICC profile or an RW2 `JpgFromRaw` preview, small enough that a corrupt count or a raw
/// sensor-data tag cannot ask for tens of megabytes.
const MAX_VALUE_BYTES: usize = 2 * 1024 * 1024;

/// One IFD entry, with its value bytes resolved.
#[derive(Clone, Debug)]
pub struct Entry<'a> {
    /// Tag number.
    pub tag: u16,
    /// Field type.
    pub ty: u16,
    /// Element count.
    pub count: u32,
    /// The value bytes (inline or out-of-line), exactly `count * size(ty)` long.
    pub bytes: &'a [u8],
    order: ByteOrder,
}

impl<'a> Entry<'a> {
    fn u16_at(&self, i: usize) -> Option<u16> {
        let b = self.bytes.get(i * 2..i * 2 + 2)?;
        Some(match self.order {
            ByteOrder::Little => u16::from_le_bytes([b[0], b[1]]),
            ByteOrder::Big => u16::from_be_bytes([b[0], b[1]]),
        })
    }

    fn u32_at(&self, byte_offset: usize) -> Option<u32> {
        let b = self.bytes.get(byte_offset..byte_offset + 4)?;
        Some(match self.order {
            ByteOrder::Little => u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            ByteOrder::Big => u32::from_be_bytes([b[0], b[1], b[2], b[3]]),
        })
    }

    /// Value as a text string. Trailing NULs and surrounding whitespace are trimmed; bytes
    /// that are not valid UTF-8 are read as Latin-1, which is what older cameras write.
    /// Returns `None` for an empty string.
    pub fn text(&self) -> Option<String> {
        if !matches!(self.ty, field::ASCII | field::BYTE | field::UNDEFINED) {
            return None;
        }
        decode_text(self.bytes)
    }

    /// Unsigned integer values (BYTE, SHORT, LONG, IFD).
    pub fn uints(&self) -> Vec<u32> {
        let n = self.count as usize;
        match self.ty {
            field::BYTE | field::UNDEFINED => self.bytes.iter().map(|&b| u32::from(b)).collect(),
            field::SHORT => (0..n).filter_map(|i| self.u16_at(i).map(u32::from)).collect(),
            field::LONG | field::IFD => (0..n).filter_map(|i| self.u32_at(i * 4)).collect(),
            _ => Vec::new(),
        }
    }

    /// First unsigned integer value.
    pub fn uint(&self) -> Option<u32> {
        self.uints().first().copied()
    }

    /// Signed integer values (SBYTE, SSHORT, SLONG), also accepting unsigned types.
    pub fn sints(&self) -> Vec<i64> {
        let n = self.count as usize;
        match self.ty {
            field::SBYTE => self.bytes.iter().map(|&b| i64::from(b as i8)).collect(),
            field::SSHORT => (0..n).filter_map(|i| self.u16_at(i).map(|v| i64::from(v as i16))).collect(),
            field::SLONG => (0..n).filter_map(|i| self.u32_at(i * 4).map(|v| i64::from(v as i32))).collect(),
            _ => self.uints().into_iter().map(i64::from).collect(),
        }
    }

    /// RATIONAL or SRATIONAL values as `(numerator, denominator)` pairs.
    pub fn rationals(&self) -> Vec<(i64, i64)> {
        let n = self.count as usize;
        let mut out = Vec::with_capacity(n.min(64));
        for i in 0..n {
            let (Some(a), Some(b)) = (self.u32_at(i * 8), self.u32_at(i * 8 + 4)) else {
                break;
            };
            match self.ty {
                field::RATIONAL => out.push((i64::from(a), i64::from(b))),
                field::SRATIONAL => out.push((i64::from(a as i32), i64::from(b as i32))),
                _ => return Vec::new(),
            }
        }
        out
    }

    /// Numeric values as floats, from any numeric type. A zero denominator yields no value
    /// rather than infinity: cameras write `0/0` to mean "unknown".
    pub fn floats(&self) -> Vec<f64> {
        match self.ty {
            field::RATIONAL | field::SRATIONAL => self
                .rationals()
                .into_iter()
                .filter(|&(_, d)| d != 0)
                .map(|(n, d)| n as f64 / d as f64)
                .collect(),
            field::FLOAT => (0..self.count as usize)
                .filter_map(|i| self.u32_at(i * 4).map(|v| f64::from(f32::from_bits(v))))
                .collect(),
            field::DOUBLE => (0..self.count as usize)
                .filter_map(|i| {
                    let b = self.bytes.get(i * 8..i * 8 + 8)?;
                    let mut a = [0u8; 8];
                    a.copy_from_slice(b);
                    Some(match self.order {
                        ByteOrder::Little => f64::from_le_bytes(a),
                        ByteOrder::Big => f64::from_be_bytes(a),
                    })
                })
                .collect(),
            field::SBYTE | field::SSHORT | field::SLONG => self.sints().into_iter().map(|v| v as f64).collect(),
            _ => self.uints().into_iter().map(f64::from).collect(),
        }
    }

    /// First numeric value as a float.
    pub fn float(&self) -> Option<f64> {
        self.floats().first().copied()
    }
}

/// Decode camera text: trim NULs/whitespace, UTF-8 if valid, Latin-1 otherwise.
pub fn decode_text(bytes: &[u8]) -> Option<String> {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    let raw = &bytes[..end];
    let s = match std::str::from_utf8(raw) {
        Ok(s) => s.to_string(),
        Err(_) => raw.iter().map(|&b| b as char).collect(),
    };
    let t = s.trim();
    if t.is_empty() {
        None
    } else {
        Some(t.to_string())
    }
}

/// One parsed IFD.
#[derive(Clone, Debug, Default)]
pub struct Ifd<'a> {
    /// Entries in file order.
    pub entries: Vec<Entry<'a>>,
    /// Offset of the next IFD in the chain, 0 for none.
    pub next: u32,
}

impl<'a> Ifd<'a> {
    /// The entry for `tag`, if present.
    pub fn get(&self, tag: u16) -> Option<&Entry<'a>> {
        self.entries.iter().find(|e| e.tag == tag)
    }
}

/// A TIFF stream over an in-memory buffer. Offsets are relative to the start of `data`.
pub struct TiffReader<'a> {
    data: &'a [u8],
    order: ByteOrder,
    first_ifd: u32,
    wanted_more: Cell<bool>,
    visited: std::cell::RefCell<HashSet<u32>>,
}

impl<'a> TiffReader<'a> {
    /// Parse a TIFF header at the start of `data`.
    ///
    /// Accepts the standard magic (42) and the variants RAW formats use in its place:
    /// Panasonic RW2 (`0x0055`) and Olympus ORF (`0x4F52` "RO", `0x5352` "RS").
    pub fn new(data: &'a [u8]) -> Option<Self> {
        if data.len() < 8 {
            return None;
        }
        let order = match &data[0..2] {
            b"II" => ByteOrder::Little,
            b"MM" => ByteOrder::Big,
            _ => return None,
        };
        let magic = read_u16(data, 2, order)?;
        if !matches!(magic, 42 | 0x0055 | 0x4F52 | 0x5352) {
            return None;
        }
        let first_ifd = read_u32(data, 4, order)?;
        Some(TiffReader {
            data,
            order,
            first_ifd,
            wanted_more: Cell::new(false),
            visited: std::cell::RefCell::new(HashSet::new()),
        })
    }

    /// Byte order of the stream.
    pub fn order(&self) -> ByteOrder {
        self.order
    }

    /// Offset of IFD0.
    pub fn first_ifd(&self) -> u32 {
        self.first_ifd
    }

    /// The underlying buffer.
    pub fn data(&self) -> &'a [u8] {
        self.data
    }

    /// True when some offset pointed past the end of the buffer. If the buffer was only a
    /// prefix of the file, the caller should retry with the whole file.
    pub fn wanted_more(&self) -> bool {
        self.wanted_more.get()
    }

    fn slice(&self, offset: usize, len: usize) -> Option<&'a [u8]> {
        let end = offset.checked_add(len)?;
        if end > self.data.len() {
            self.wanted_more.set(true);
            return None;
        }
        Some(&self.data[offset..end])
    }

    /// Read the IFD at `offset`. Returns `None` for an offset outside the buffer, an IFD
    /// already visited (a loop), or an implausible entry count.
    pub fn ifd(&self, offset: u32) -> Option<Ifd<'a>> {
        if offset == 0 || !self.visited.borrow_mut().insert(offset) {
            return None;
        }
        let off = offset as usize;
        let count = read_u16(self.slice(off, 2)?, 0, self.order)? as usize;
        if count == 0 || count > MAX_ENTRIES {
            return None;
        }
        let table = self.slice(off + 2, count * 12 + 4)?;
        let mut entries = Vec::with_capacity(count);
        for i in 0..count {
            let e = &table[i * 12..i * 12 + 12];
            let tag = read_u16(e, 0, self.order)?;
            let ty = read_u16(e, 2, self.order)?;
            let n = read_u32(e, 4, self.order)?;
            let Some(size) = field::size(ty) else {
                continue; // unknown type: skip the entry, keep the IFD
            };
            let Some(total) = (n as usize).checked_mul(size) else {
                continue;
            };
            if total > MAX_VALUE_BYTES {
                continue;
            }
            let bytes = if total <= 4 {
                &e[8..8 + total]
            } else {
                let value_off = read_u32(e, 8, self.order)? as usize;
                match self.slice(value_off, total) {
                    Some(b) => b,
                    None => continue,
                }
            };
            entries.push(Entry {
                tag,
                ty,
                count: n,
                bytes,
                order: self.order,
            });
        }
        let next = read_u32(table, count * 12, self.order).unwrap_or(0);
        Some(Ifd { entries, next })
    }

    /// Follow a pointer tag (e.g. `ExifIFDPointer`) from `ifd` to its sub-IFD.
    pub fn sub_ifd(&self, ifd: &Ifd<'a>, pointer_tag: u16) -> Option<Ifd<'a>> {
        let offset = ifd.get(pointer_tag)?.uint()?;
        self.ifd(offset)
    }
}

fn read_u16(data: &[u8], at: usize, order: ByteOrder) -> Option<u16> {
    let b = data.get(at..at + 2)?;
    Some(match order {
        ByteOrder::Little => u16::from_le_bytes([b[0], b[1]]),
        ByteOrder::Big => u16::from_be_bytes([b[0], b[1]]),
    })
}

fn read_u32(data: &[u8], at: usize, order: ByteOrder) -> Option<u32> {
    let b = data.get(at..at + 4)?;
    Some(match order {
        ByteOrder::Little => u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        ByteOrder::Big => u32::from_be_bytes([b[0], b[1], b[2], b[3]]),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Hand-assembled big-endian TIFF: IFD0 with Make (out-of-line ASCII) and an inline SHORT.
    fn big_endian_sample() -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(b"MM");
        v.extend_from_slice(&42u16.to_be_bytes());
        v.extend_from_slice(&8u32.to_be_bytes());
        v.extend_from_slice(&2u16.to_be_bytes());
        // Make, ASCII, 6 bytes at offset 38
        v.extend_from_slice(&0x010Fu16.to_be_bytes());
        v.extend_from_slice(&2u16.to_be_bytes());
        v.extend_from_slice(&6u32.to_be_bytes());
        v.extend_from_slice(&38u32.to_be_bytes());
        // Orientation, SHORT, inline 6
        v.extend_from_slice(&0x0112u16.to_be_bytes());
        v.extend_from_slice(&3u16.to_be_bytes());
        v.extend_from_slice(&1u32.to_be_bytes());
        v.extend_from_slice(&6u16.to_be_bytes());
        v.extend_from_slice(&[0, 0]);
        v.extend_from_slice(&0u32.to_be_bytes());
        assert_eq!(v.len(), 38);
        v.extend_from_slice(b"Canon\0");
        v
    }

    #[test]
    fn reads_big_endian_inline_and_out_of_line_values() {
        let data = big_endian_sample();
        let r = TiffReader::new(&data).unwrap();
        assert_eq!(r.order(), ByteOrder::Big);
        let ifd = r.ifd(r.first_ifd()).unwrap();
        assert_eq!(ifd.get(0x010F).unwrap().text().as_deref(), Some("Canon"));
        assert_eq!(ifd.get(0x0112).unwrap().uint(), Some(6));
        assert!(!r.wanted_more());
    }

    #[test]
    fn an_offset_past_the_buffer_is_reported_not_followed() {
        let mut data = big_endian_sample();
        data.truncate(40); // cut the Make string
        let r = TiffReader::new(&data).unwrap();
        let ifd = r.ifd(r.first_ifd()).unwrap();
        assert!(ifd.get(0x010F).is_none(), "a value outside the buffer must be dropped");
        assert!(ifd.get(0x0112).is_some(), "inline values survive");
        assert!(r.wanted_more(), "the reader must say it needed more bytes");
    }

    #[test]
    fn ifd_loops_terminate() {
        let mut data = big_endian_sample();
        // Point IFD0's next-IFD field back at IFD0.
        data[34..38].copy_from_slice(&8u32.to_be_bytes());
        let r = TiffReader::new(&data).unwrap();
        let first = r.ifd(8).unwrap();
        assert_eq!(first.next, 8);
        assert!(r.ifd(first.next).is_none(), "revisiting an IFD must stop the walk");
    }

    #[test]
    fn rw2_and_orf_magics_are_accepted_and_garbage_is_not() {
        let mut d = big_endian_sample();
        d[0..2].copy_from_slice(b"II");
        d[2..4].copy_from_slice(&0x0055u16.to_le_bytes());
        assert!(TiffReader::new(&d).is_some());
        d[2..4].copy_from_slice(&0x4F52u16.to_le_bytes());
        assert!(TiffReader::new(&d).is_some());
        d[2..4].copy_from_slice(&0x1234u16.to_le_bytes());
        assert!(TiffReader::new(&d).is_none());
        assert!(TiffReader::new(b"not a tiff").is_none());
    }

    #[test]
    fn latin1_text_is_decoded_rather_than_dropped() {
        assert_eq!(decode_text(b"Caf\xe9\0\0").as_deref(), Some("Café"));
        assert_eq!(decode_text("Café".as_bytes()).as_deref(), Some("Café"));
        assert_eq!(decode_text(b"   \0"), None);
    }

    #[test]
    fn zero_denominators_mean_unknown() {
        let mut v = Vec::new();
        v.extend_from_slice(b"II");
        v.extend_from_slice(&42u16.to_le_bytes());
        v.extend_from_slice(&8u32.to_le_bytes());
        v.extend_from_slice(&1u16.to_le_bytes());
        v.extend_from_slice(&0x829Du16.to_le_bytes()); // FNumber
        v.extend_from_slice(&5u16.to_le_bytes());
        v.extend_from_slice(&1u32.to_le_bytes());
        v.extend_from_slice(&26u32.to_le_bytes());
        v.extend_from_slice(&0u32.to_le_bytes());
        v.extend_from_slice(&0u32.to_le_bytes());
        v.extend_from_slice(&0u32.to_le_bytes());
        let r = TiffReader::new(&v).unwrap();
        let ifd = r.ifd(8).unwrap();
        assert_eq!(ifd.get(0x829D).unwrap().float(), None);
    }
}
