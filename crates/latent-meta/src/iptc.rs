//! IPTC-IIM (the legacy binary "IPTC" block) and the Photoshop resource wrapper JPEGs use.
//!
//! Modern tools write IPTC Core as XMP, which [`crate::xmp`] handles and which takes
//! precedence. IIM is still read because cameras with in-camera IPTC presets, older
//! agencies' tooling and many DNG converters write it, and it is written into exports for
//! readers that know nothing else. Only record 2 (application) datasets are interpreted.

use serde::{Deserialize, Serialize};

/// The IIM fields Latent understands.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Iptc {
    /// 2:05 Object Name (title).
    pub object_name: Option<String>,
    /// 2:25 Keywords (repeatable).
    pub keywords: Vec<String>,
    /// 2:40 Special Instructions.
    pub special_instructions: Option<String>,
    /// 2:55 Date Created, `CCYYMMDD`.
    pub date_created: Option<String>,
    /// 2:60 Time Created, `HHMMSS±HHMM`.
    pub time_created: Option<String>,
    /// 2:80 By-line (creator, repeatable).
    pub by_line: Vec<String>,
    /// 2:85 By-line Title.
    pub by_line_title: Option<String>,
    /// 2:90 City.
    pub city: Option<String>,
    /// 2:92 Sub-location.
    pub sublocation: Option<String>,
    /// 2:95 Province/State.
    pub province_state: Option<String>,
    /// 2:100 Country Code.
    pub country_code: Option<String>,
    /// 2:101 Country Name.
    pub country: Option<String>,
    /// 2:103 Original Transmission Reference (job id).
    pub transmission_reference: Option<String>,
    /// 2:105 Headline.
    pub headline: Option<String>,
    /// 2:110 Credit.
    pub credit: Option<String>,
    /// 2:115 Source.
    pub source: Option<String>,
    /// 2:116 Copyright Notice.
    pub copyright_notice: Option<String>,
    /// 2:120 Caption/Abstract.
    pub caption: Option<String>,
    /// 2:122 Writer/Editor.
    pub caption_writer: Option<String>,
}

impl Iptc {
    /// True when nothing was read.
    pub fn is_empty(&self) -> bool {
        *self == Iptc::default()
    }
}

const ESC_UTF8: &[u8] = b"\x1b%G";

/// Parse an IIM block. Unknown datasets are skipped; a malformed length stops parsing and
/// keeps what was read so far.
pub fn parse_iim(data: &[u8]) -> Iptc {
    let mut out = Iptc::default();
    let mut utf8_declared = false;
    let mut i = 0usize;
    while i + 5 <= data.len() {
        if data[i] != 0x1C {
            // Padding between records is legal; anything else ends the block.
            if data[i] == 0 {
                i += 1;
                continue;
            }
            break;
        }
        let record = data[i + 1];
        let dataset = data[i + 2];
        let mut len = u16::from_be_bytes([data[i + 3], data[i + 4]]) as usize;
        let mut start = i + 5;
        if len & 0x8000 != 0 {
            // Extended dataset: the low bits give the size of the length field.
            let n = len & 0x7FFF;
            if n == 0 || n > 4 || start + n > data.len() {
                break;
            }
            len = data[start..start + n].iter().fold(0usize, |a, &b| (a << 8) | b as usize);
            start += n;
        }
        let Some(value) = data.get(start..start.saturating_add(len)) else {
            break;
        };
        i = start + len;

        if record == 1 && dataset == 90 {
            utf8_declared = value.windows(3).any(|w| w == ESC_UTF8);
            continue;
        }
        if record != 2 {
            continue;
        }
        let Some(text) = decode(value, utf8_declared) else {
            continue;
        };
        match dataset {
            5 => out.object_name = Some(text),
            25 => out.keywords.push(text),
            40 => out.special_instructions = Some(text),
            55 => out.date_created = Some(text),
            60 => out.time_created = Some(text),
            80 => out.by_line.push(text),
            85 => out.by_line_title = Some(text),
            90 => out.city = Some(text),
            92 => out.sublocation = Some(text),
            95 => out.province_state = Some(text),
            100 => out.country_code = Some(text),
            101 => out.country = Some(text),
            103 => out.transmission_reference = Some(text),
            105 => out.headline = Some(text),
            110 => out.credit = Some(text),
            115 => out.source = Some(text),
            116 => out.copyright_notice = Some(text),
            120 => out.caption = Some(text),
            122 => out.caption_writer = Some(text),
            _ => {}
        }
    }
    out
}

/// IIM text has no reliable encoding marker in practice: many writers emit UTF-8 without
/// the 1:90 declaration. Valid UTF-8 is taken as UTF-8, anything else as Latin-1.
fn decode(value: &[u8], _utf8_declared: bool) -> Option<String> {
    let s = match std::str::from_utf8(value) {
        Ok(s) => s.to_string(),
        Err(_) => value.iter().map(|&b| b as char).collect(),
    };
    let t = s.trim_matches(|c: char| c == '\0' || c.is_whitespace());
    if t.is_empty() {
        None
    } else {
        Some(t.to_string())
    }
}

/// Find the IPTC-NAA resource (ID 0x0404) inside a Photoshop image-resource block, as found
/// in a JPEG APP13 segment after `Photoshop 3.0\0`.
pub fn iim_from_photoshop_irb(data: &[u8]) -> Option<&[u8]> {
    let mut i = 0usize;
    while i + 12 <= data.len() {
        if &data[i..i + 4] != b"8BIM" {
            return None;
        }
        let id = u16::from_be_bytes([data[i + 4], data[i + 5]]);
        let name_len = data[i + 6] as usize;
        // Pascal string: length byte + name, padded to an even total.
        let mut p = i + 6 + 1 + name_len;
        if (1 + name_len) % 2 != 0 {
            p += 1;
        }
        let size_bytes = data.get(p..p + 4)?;
        let size = u32::from_be_bytes([size_bytes[0], size_bytes[1], size_bytes[2], size_bytes[3]]) as usize;
        let start = p + 4;
        let body = data.get(start..start.checked_add(size)?)?;
        if id == 0x0404 {
            return Some(body);
        }
        i = start + size + (size % 2);
    }
    None
}

/// Encode an IIM block (record 1 UTF-8 declaration plus record 2 datasets).
pub fn encode_iim(iptc: &Iptc) -> Vec<u8> {
    fn put(out: &mut Vec<u8>, record: u8, dataset: u8, value: &[u8]) {
        // Standard datasets are short; anything longer than the 32767-byte limit is cut at
        // a character boundary rather than emitted as an extended dataset few readers handle.
        let mut v = value;
        if v.len() > 0x7FFF {
            let mut cut = 0x7FFF;
            while cut > 0 && (v[cut] & 0xC0) == 0x80 {
                cut -= 1;
            }
            v = &v[..cut];
        }
        out.push(0x1C);
        out.push(record);
        out.push(dataset);
        out.extend_from_slice(&(v.len() as u16).to_be_bytes());
        out.extend_from_slice(v);
    }
    let mut out = Vec::new();
    put(&mut out, 1, 0, &[0, 4]); // envelope record version 4
    put(&mut out, 1, 90, ESC_UTF8);
    put(&mut out, 2, 0, &[0, 4]); // application record version 4
    let single = |out: &mut Vec<u8>, ds: u8, v: &Option<String>| {
        if let Some(t) = v.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
            put(out, 2, ds, t.as_bytes());
        }
    };
    single(&mut out, 5, &iptc.object_name);
    for k in &iptc.keywords {
        if !k.trim().is_empty() {
            put(&mut out, 2, 25, k.trim().as_bytes());
        }
    }
    single(&mut out, 40, &iptc.special_instructions);
    single(&mut out, 55, &iptc.date_created);
    single(&mut out, 60, &iptc.time_created);
    for b in &iptc.by_line {
        if !b.trim().is_empty() {
            put(&mut out, 2, 80, b.trim().as_bytes());
        }
    }
    single(&mut out, 85, &iptc.by_line_title);
    single(&mut out, 90, &iptc.city);
    single(&mut out, 92, &iptc.sublocation);
    single(&mut out, 95, &iptc.province_state);
    single(&mut out, 100, &iptc.country_code);
    single(&mut out, 101, &iptc.country);
    single(&mut out, 103, &iptc.transmission_reference);
    single(&mut out, 105, &iptc.headline);
    single(&mut out, 110, &iptc.credit);
    single(&mut out, 115, &iptc.source);
    single(&mut out, 116, &iptc.copyright_notice);
    single(&mut out, 120, &iptc.caption);
    single(&mut out, 122, &iptc.caption_writer);
    out
}

/// Wrap an IIM block as a Photoshop image resource (for a JPEG APP13 segment, after
/// `Photoshop 3.0\0`).
pub fn photoshop_irb(iim: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(iim.len() + 14);
    out.extend_from_slice(b"8BIM");
    out.extend_from_slice(&0x0404u16.to_be_bytes());
    out.extend_from_slice(&[0, 0]); // empty Pascal name, padded to even
    out.extend_from_slice(&(iim.len() as u32).to_be_bytes());
    out.extend_from_slice(iim);
    if iim.len() % 2 != 0 {
        out.push(0);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Iptc {
        Iptc {
            object_name: Some("Title — ünïcode".into()),
            keywords: vec!["dog".into(), "beach".into()],
            by_line: vec!["Jane Doe".into()],
            city: Some("Seattle".into()),
            country: Some("United States".into()),
            country_code: Some("USA".into()),
            copyright_notice: Some("© 2026 Jane Doe".into()),
            caption: Some("A dog on a beach.".into()),
            headline: Some("Dog".into()),
            ..Default::default()
        }
    }

    #[test]
    fn iim_round_trips() {
        let enc = encode_iim(&sample());
        assert_eq!(parse_iim(&enc), sample());
    }

    #[test]
    fn photoshop_wrapper_round_trips_with_odd_lengths() {
        let mut iptc = sample();
        iptc.city = Some("Odd".into());
        let iim = encode_iim(&iptc);
        let irb = photoshop_irb(&iim);
        assert_eq!(iim_from_photoshop_irb(&irb).unwrap(), &iim[..]);
        // A preceding non-IPTC resource with a named, odd-length body is skipped correctly.
        let mut two = Vec::new();
        two.extend_from_slice(b"8BIM");
        two.extend_from_slice(&0x0425u16.to_be_bytes());
        two.extend_from_slice(&[3, b'a', b'b', b'c']); // name "abc": 4 bytes, already even
        two.extend_from_slice(&3u32.to_be_bytes());
        two.extend_from_slice(&[1, 2, 3, 0]);
        two.extend_from_slice(&irb);
        assert_eq!(iim_from_photoshop_irb(&two).unwrap(), &iim[..]);
    }

    #[test]
    fn latin1_iim_is_decoded_and_garbage_stops_cleanly() {
        let mut d = vec![0x1C, 2, 90, 0, 4];
        d.extend_from_slice(b"K\xf6ln");
        d.extend_from_slice(&[0x1C, 2, 120, 0x00, 0xFF]); // claims 255 bytes, has none
        let p = parse_iim(&d);
        assert_eq!(p.city.as_deref(), Some("Köln"));
        assert!(p.caption.is_none());
    }
}
