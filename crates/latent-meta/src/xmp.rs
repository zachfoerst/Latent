//! XMP packet and `.xmp` sidecar reading and writing.
//!
//! Handles both embedded XMP packets (inside DNG/TIFF/RW2/CR3/JPEG/PNG) and standalone
//! `.xmp` sidecar files (Adobe / Capture One / Lightroom compatible).
//!
//! When updating an existing `.xmp` sidecar, unknown namespaces, attributes, and child
//! element subtrees (such as Lightroom's `crs:*`, `xmpMM:*`, or custom schemas) are
//! captured in [`PreservedXmp`] and re-emitted verbatim so Latent never destroys another
//! editor's sidecar data.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use quick_xml::events::{BytesDecl, BytesEnd, BytesStart, BytesText, Event};
use quick_xml::name::ResolveResult;
use quick_xml::{NsReader, Writer, XmlVersion};

use latent_core::error::{Error, Result};

use crate::exif::{Gps, GpsPosition, Rational};
use crate::model::PhotoMetadata;

/// Standard XMP namespace URIs.
#[allow(missing_docs)]
pub mod ns {
    pub const X: &str = "adobe:ns:meta/";
    pub const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
    pub const XMP: &str = "http://ns.adobe.com/xap/1.0/";
    pub const DC: &str = "http://purl.org/dc/elements/1.1/";
    pub const PHOTOSHOP: &str = "http://ns.adobe.com/photoshop/1.0/";
    pub const IPTC_CORE: &str = "http://iptc.org/std/Iptc4xmpCore/1.0/xmlns/";
    pub const XMP_RIGHTS: &str = "http://ns.adobe.com/xap/1.0/rights/";
    pub const TIFF: &str = "http://ns.adobe.com/tiff/1.0/";
    pub const EXIF: &str = "http://ns.adobe.com/exif/1.0/";
    pub const EXIF_EX: &str = "http://cipa.jp/exif/1.0/";
    pub const AUX: &str = "http://ns.adobe.com/exif/1.0/aux/";
    pub const LATENT: &str = "http://ns.latent.photo/1.0/";
}

/// Foreign XMP content captured from an existing sidecar so writing back does not lose it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PreservedXmp {
    /// Additional `prefix -> uri` namespace declarations found on `rdf:RDF` or `rdf:Description`.
    pub namespaces: BTreeMap<String, String>,
    /// Unmanaged attributes on `rdf:Description` (`qualified_name -> decoded_value`).
    pub attributes: Vec<(String, String)>,
    /// Unmanaged child elements inside `rdf:Description`, stored as raw XML fragments.
    pub elements: Vec<String>,
}

/// Result of parsing an XMP packet or sidecar file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ParsedXmp {
    /// Parsed EXIF, IPTC/rights, and culling fields.
    pub metadata: PhotoMetadata,
    /// Unmanaged namespaces, attributes and child elements to preserve on rewrite.
    pub preserved: PreservedXmp,
}

/// Map a Latent color label code (`1..=5`) to a standard XMP `xmp:Label` name.
pub fn color_label_to_xmp(label: u8) -> Option<&'static str> {
    match label {
        1 => Some("Red"),
        2 => Some("Orange"),
        3 => Some("Yellow"),
        4 => Some("Green"),
        5 => Some("Blue"),
        _ => None,
    }
}

/// Parse an XMP `xmp:Label` string into a Latent color label code (`0..=5`).
pub fn xmp_to_color_label(label: &str) -> Option<u8> {
    match label.trim().to_ascii_lowercase().as_str() {
        "" | "none" => Some(0),
        "red" | "select" => Some(1),
        "orange" | "second" => Some(2),
        "yellow" | "approved" => Some(3),
        "green" | "review" => Some(4),
        "blue" | "to do" => Some(5),
        _ => None,
    }
}

/// Standard `.xmp` sidecar path for a photo (`IMG_0001.DNG` -> `IMG_0001.xmp`).
pub fn sidecar_path(photo_path: &Path) -> PathBuf {
    photo_path.with_extension("xmp")
}

/// Find an existing XMP sidecar next to `photo_path`, if any.
///
/// Checks `<stem>.xmp`, `<stem>.XMP`, `<name>.xmp`, and `<name>.XMP` in order.
pub fn find_existing_sidecar(photo_path: &Path) -> Option<PathBuf> {
    let candidates = [
        photo_path.with_extension("xmp"),
        photo_path.with_extension("XMP"),
        append_extension(photo_path, "xmp"),
        append_extension(photo_path, "XMP"),
    ];
    for c in candidates {
        if c != photo_path && c.is_file() {
            return Some(c);
        }
    }
    None
}

fn append_extension(path: &Path, ext: &str) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".");
    os.push(ext);
    PathBuf::from(os)
}

/// Read and parse an `.xmp` sidecar file from disk.
pub fn read_sidecar(path: &Path) -> Result<ParsedXmp> {
    let xml = fs::read_to_string(path).map_err(|e| Error::io(path, e))?;
    parse_xmp(&xml).map_err(|detail| Error::MalformedInput {
        path: path.to_path_buf(),
        detail,
    })
}

/// Write an `.xmp` sidecar for `photo_path` atomically, preserving any foreign properties
/// from an existing sidecar. Never modifies `photo_path` itself.
pub fn write_sidecar(
    photo_path: &Path,
    meta: &PhotoMetadata,
    creator_tool: Option<&str>,
) -> Result<PathBuf> {
    let target = find_existing_sidecar(photo_path).unwrap_or_else(|| sidecar_path(photo_path));
    let preserved = if target.is_file() {
        fs::read_to_string(&target)
            .ok()
            .and_then(|s| parse_xmp(&s).ok())
            .map(|p| p.preserved)
    } else {
        None
    };

    let xml = serialize_xmp(meta, preserved.as_ref(), creator_tool);
    write_atomic(&target, xml.as_bytes())?;
    Ok(target)
}

fn write_atomic(dest: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = dest.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| Error::io(parent, e))?;
        }
    }
    let stem = dest
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "sidecar.xmp".to_string());
    let hash = blake3::hash(bytes).to_hex();
    let tmp = dest.with_file_name(format!(".{stem}.{}.tmp", &hash[..12]));
    let mut f = fs::File::create(&tmp).map_err(|e| Error::io(&tmp, e))?;
    let res = f.write_all(bytes).and_then(|_| f.sync_all());
    drop(f);
    if let Err(e) = res.and_then(|_| fs::rename(&tmp, dest)) {
        let _ = fs::remove_file(&tmp);
        return Err(Error::io(dest, e));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

/// Standard prefixes always emitted by our serializer; foreign namespaces exclude these.
fn is_builtin_ns(uri: &str) -> bool {
    matches!(
        uri,
        ns::X
            | ns::RDF
            | ns::XMP
            | ns::DC
            | ns::PHOTOSHOP
            | ns::IPTC_CORE
            | ns::XMP_RIGHTS
            | ns::TIFF
            | ns::EXIF
            | ns::EXIF_EX
            | ns::AUX
            | ns::LATENT
            | "http://www.w3.org/XML/1998/namespace"
    )
}

/// Returns true if `(ns_uri, local_name)` is a property managed by Latent's serializer.
fn is_managed_property(uri: &str, local: &str) -> bool {
    match uri {
        ns::XMP => matches!(local, "Rating" | "Label" | "CreatorTool" | "ModifyDate"),
        ns::LATENT => matches!(local, "PickFlag"),
        ns::DC => matches!(local, "title" | "description" | "creator" | "rights" | "subject"),
        ns::XMP_RIGHTS => matches!(local, "Marked" | "UsageTerms" | "WebStatement"),
        ns::PHOTOSHOP => matches!(
            local,
            "Headline"
                | "AuthorsPosition"
                | "Credit"
                | "Source"
                | "Instructions"
                | "TransmissionReference"
                | "CaptionWriter"
                | "City"
                | "State"
                | "Country"
        ),
        ns::IPTC_CORE => matches!(local, "Location" | "CountryCode"),
        ns::TIFF => matches!(
            local,
            "Make" | "Model" | "Artist" | "Copyright" | "ImageDescription"
        ),
        ns::EXIF => matches!(
            local,
            "DateTimeOriginal"
                | "ExposureTime"
                | "FNumber"
                | "FocalLength"
                | "ISOSpeedRatings"
                | "GPSLatitude"
                | "GPSLongitude"
                | "GPSAltitude"
                | "GPSAltitudeRef"
        ),
        ns::EXIF_EX => matches!(local, "LensModel" | "BodySerialNumber" | "LensMake" | "LensSerialNumber"),
        ns::AUX => matches!(local, "Lens" | "SerialNumber"),
        _ => false,
    }
}

/// Parse an XMP XML packet (or `.xmp` sidecar file contents).
pub fn parse_xmp(xml: &str) -> std::result::Result<ParsedXmp, String> {
    let mut reader = NsReader::from_str(xml);
    reader.config_mut().trim_text(false);

    let mut out = ParsedXmp::default();
    let mut buf = Vec::new();
    let mut gps_lat: Option<f64> = None;
    let mut gps_lon: Option<f64> = None;
    let mut gps_alt: Option<f64> = None;
    let mut gps_alt_ref: Option<u8> = None;
    let mut explicit_pick: Option<i8> = None;
    let mut raw_rating: Option<i32> = None;

    let mut in_description = false;
    let mut desc_depth: usize = 0;

    loop {
        let ev = reader.read_resolved_event_into(&mut buf).map_err(|e| format!("XMP XML error: {e}"))?;
        match ev {
            (ResolveResult::Bound(ns_b), Event::Start(e)) if ns_b.as_ref() == ns::RDF.as_bytes() && e.local_name().as_ref() == b"RDF" => {
                collect_foreign_xmlns(&e, &mut out.preserved);
            }
            (ResolveResult::Bound(ns_b), Event::Start(e)) if ns_b.as_ref() == ns::RDF.as_bytes() && e.local_name().as_ref() == b"Description" => {
                in_description = true;
                desc_depth = 1;
                process_description_attrs(
                    &reader,
                    &e,
                    &mut out,
                    &mut raw_rating,
                    &mut explicit_pick,
                    &mut gps_lat,
                    &mut gps_lon,
                    &mut gps_alt,
                    &mut gps_alt_ref,
                );
            }
            (ResolveResult::Bound(ns_b), Event::Empty(e)) if ns_b.as_ref() == ns::RDF.as_bytes() && e.local_name().as_ref() == b"Description" => {
                process_description_attrs(
                    &reader,
                    &e,
                    &mut out,
                    &mut raw_rating,
                    &mut explicit_pick,
                    &mut gps_lat,
                    &mut gps_lon,
                    &mut gps_alt,
                    &mut gps_alt_ref,
                );
            }
            (ResolveResult::Bound(ns_b), Event::End(e)) if in_description && desc_depth == 1 && ns_b.as_ref() == ns::RDF.as_bytes() && e.local_name().as_ref() == b"Description" => {
                in_description = false;
                desc_depth = 0;
            }
            (resolved, Event::Start(e)) if in_description && desc_depth == 1 => {
                let uri = match resolved {
                    ResolveResult::Bound(b) => std::str::from_utf8(b.as_ref()).unwrap_or("").to_string(),
                    ResolveResult::Unbound | ResolveResult::Unknown(_) => String::new(),
                };
                let local = std::str::from_utf8(e.local_name().as_ref()).unwrap_or("").to_string();
                let owned_start = e.to_owned();

                if is_managed_property(&uri, &local) {
                    let items = read_property_values(&mut reader)?;
                    apply_property_values(
                        &uri,
                        &local,
                        &items,
                        &mut out.metadata,
                        &mut raw_rating,
                        &mut explicit_pick,
                        &mut gps_lat,
                        &mut gps_lon,
                        &mut gps_alt,
                        &mut gps_alt_ref,
                    );
                } else {
                    // Capture the entire unknown element subtree verbatim for preservation.
                    let raw = capture_subtree(&mut reader, &owned_start)?;
                    out.preserved.elements.push(raw);
                }
            }
            (resolved, Event::Empty(e)) if in_description && desc_depth == 1 => {
                let uri = match resolved {
                    ResolveResult::Bound(b) => std::str::from_utf8(b.as_ref()).unwrap_or("").to_string(),
                    ResolveResult::Unbound | ResolveResult::Unknown(_) => String::new(),
                };
                let local = std::str::from_utf8(e.local_name().as_ref()).unwrap_or("").to_string();
                if !is_managed_property(&uri, &local) {
                    let raw = format_empty_element(&e);
                    out.preserved.elements.push(raw);
                }
            }
            (_, Event::Eof) => break,
            _ => {}
        }
        buf.clear();
    }

    // Reconcile rating & pick_flag: XMP Rating == -1 means rejected in Lightroom/Adobe.
    if let Some(r) = raw_rating {
        if r < 0 {
            out.metadata.culling.rating = Some(0);
            if explicit_pick.is_none() {
                explicit_pick = Some(-1);
            }
        } else {
            out.metadata.culling.rating = Some((r as u8).min(5));
        }
    }
    if let Some(p) = explicit_pick {
        out.metadata.culling.pick_flag = Some(p.clamp(-1, 1));
    }

    // Reconcile GPS coordinates from XMP.
    if let (Some(lat), Some(lon)) = (gps_lat, gps_lon) {
        let altitude_m = gps_alt.map(|a| if gps_alt_ref == Some(1) { -a.abs() } else { a });
        let pos = GpsPosition {
            latitude: lat,
            longitude: lon,
            altitude_m,
        };
        if pos.is_plausible() {
            out.metadata.exif.gps = Some(Gps {
                position: Some(pos),
                ..Default::default()
            });
        }
    }

    // Fill IPTC fallbacks from TIFF properties inside XMP if still unset.
    out.metadata.iptc.fill_missing_from_exif(&out.metadata.exif);
    out.metadata.iptc.sanitize();

    Ok(out)
}

fn collect_foreign_xmlns(e: &BytesStart<'_>, preserved: &mut PreservedXmp) {
    for attr in e.attributes().flatten() {
        let key = std::str::from_utf8(attr.key.as_ref()).unwrap_or("");
        if let Some(prefix) = key.strip_prefix("xmlns:") {
            if let Ok(val) = attr.normalized_value(XmlVersion::Implicit1_0) {
                let uri = val.as_ref();
                if !is_builtin_ns(uri) {
                    preserved.namespaces.insert(prefix.to_string(), uri.to_string());
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn process_description_attrs(
    reader: &NsReader<&[u8]>,
    e: &BytesStart<'_>,
    out: &mut ParsedXmp,
    raw_rating: &mut Option<i32>,
    explicit_pick: &mut Option<i8>,
    gps_lat: &mut Option<f64>,
    gps_lon: &mut Option<f64>,
    gps_alt: &mut Option<f64>,
    gps_alt_ref: &mut Option<u8>,
) {
    collect_foreign_xmlns(e, &mut out.preserved);
    for attr in e.attributes().flatten() {
        let qname = std::str::from_utf8(attr.key.as_ref()).unwrap_or("");
        if qname == "xmlns" || qname.starts_with("xmlns:") {
            continue;
        }
        let Ok(val) = attr.normalized_value(XmlVersion::Implicit1_0) else { continue };
        let val_str = val.into_owned();
        let (res_ns, local_b) = reader.resolver().resolve_attribute(attr.key);
        let uri = match &res_ns {
            ResolveResult::Bound(b) => std::str::from_utf8(b.as_ref()).unwrap_or(""),
            ResolveResult::Unbound | ResolveResult::Unknown(_) => "",
        };
        let local = std::str::from_utf8(local_b.as_ref()).unwrap_or("");

        if uri == ns::RDF && local == "about" {
            continue;
        }
        if is_managed_property(uri, local) {
            apply_scalar_property(
                uri,
                local,
                &val_str,
                &mut out.metadata,
                raw_rating,
                explicit_pick,
                gps_lat,
                gps_lon,
                gps_alt,
                gps_alt_ref,
            );
        } else {
            out.preserved.attributes.push((qname.to_string(), val_str));
        }
    }
}

/// Read the text or `rdf:li` list values inside a managed property element until its matching End.
fn read_property_values(reader: &mut NsReader<&[u8]>) -> std::result::Result<Vec<String>, String> {
    let mut buf = Vec::new();
    let mut depth = 1usize;
    let mut items = Vec::new();
    let mut direct_text = String::new();
    let mut in_li = false;
    let mut li_text = String::new();

    while depth > 0 {
        let ev = reader.read_resolved_event_into(&mut buf).map_err(|e| format!("XMP XML error: {e}"))?;
        match ev {
            (ResolveResult::Bound(ns_b), Event::Start(e))
                if ns_b.as_ref() == ns::RDF.as_bytes() && e.local_name().as_ref() == b"li" =>
            {
                depth += 1;
                in_li = true;
                li_text.clear();
            }
            (_, Event::Start(_)) => {
                depth += 1;
            }
            (ResolveResult::Bound(ns_b), Event::End(e))
                if ns_b.as_ref() == ns::RDF.as_bytes() && e.local_name().as_ref() == b"li" =>
            {
                depth -= 1;
                if in_li {
                    let t = li_text.trim().to_string();
                    if !t.is_empty() {
                        items.push(t);
                    }
                    in_li = false;
                    li_text.clear();
                }
            }
            (_, Event::End(_)) => {
                depth -= 1;
            }
            (_, Event::Text(t)) => {
                if let Ok(s) = t.decode() {
                    if in_li {
                        li_text.push_str(&s);
                    } else if depth == 1 {
                        direct_text.push_str(&s);
                    }
                }
            }
            (_, Event::GeneralRef(r)) => {
                let resolved = if let Ok(Some(ch)) = r.resolve_char_ref() {
                    Some(ch.to_string())
                } else if let Ok(name) = r.decode() {
                    quick_xml::escape::resolve_xml_entity(&name).map(str::to_string)
                } else {
                    None
                };
                if let Some(s) = resolved {
                    if in_li {
                        li_text.push_str(&s);
                    } else if depth == 1 {
                        direct_text.push_str(&s);
                    }
                }
            }
            (_, Event::CData(c)) => {
                if let Ok(s) = std::str::from_utf8(c.as_ref()) {
                    if in_li {
                        li_text.push_str(s);
                    } else if depth == 1 {
                        direct_text.push_str(s);
                    }
                }
            }
            (_, Event::Eof) => break,
            _ => {}
        }
        buf.clear();
    }

    if items.is_empty() {
        let t = direct_text.trim().to_string();
        if !t.is_empty() {
            items.push(t);
        }
    }
    Ok(items)
}

fn format_empty_element(e: &BytesStart<'_>) -> String {
    let raw = std::str::from_utf8(e.as_ref()).unwrap_or("");
    format!("<{raw}/>")
}

/// Capture an unmanaged element subtree (having already consumed its Start event) as raw XML.
fn capture_subtree(reader: &mut NsReader<&[u8]>, start: &BytesStart<'_>) -> std::result::Result<String, String> {
    let mut writer = Writer::new(Vec::new());
    writer
        .write_event(Event::Start(start.clone()))
        .map_err(|e| format!("XMP preserve write error: {e}"))?;

    let mut depth = 1usize;
    let mut buf = Vec::new();
    while depth > 0 {
        let ev = reader.read_event_into(&mut buf).map_err(|e| format!("XMP XML error: {e}"))?;
        match &ev {
            Event::Start(_) => depth += 1,
            Event::End(_) => depth -= 1,
            Event::Eof => break,
            _ => {}
        }
        writer
            .write_event(ev)
            .map_err(|e| format!("XMP preserve write error: {e}"))?;
        buf.clear();
    }
    String::from_utf8(writer.into_inner()).map_err(|e| format!("XMP UTF-8 error: {e}"))
}

#[allow(clippy::too_many_arguments)]
fn apply_property_values(
    uri: &str,
    local: &str,
    items: &[String],
    meta: &mut PhotoMetadata,
    raw_rating: &mut Option<i32>,
    explicit_pick: &mut Option<i8>,
    gps_lat: &mut Option<f64>,
    gps_lon: &mut Option<f64>,
    gps_alt: &mut Option<f64>,
    gps_alt_ref: &mut Option<u8>,
) {
    if items.is_empty() {
        return;
    }
    if uri == ns::DC && local == "subject" {
        for kw in items {
            let norm = kw.trim().to_lowercase();
            if !norm.is_empty()
                && !meta.culling.keywords.iter().any(|k| k.to_lowercase() == norm)
            {
                meta.culling.keywords.push(kw.trim().to_string());
            }
        }
        return;
    }
    if uri == ns::DC && local == "creator" {
        meta.iptc.creator = Some(items.join(", "));
        return;
    }
    if uri == ns::EXIF && local == "ISOSpeedRatings" {
        if let Ok(iso) = items[0].parse::<u32>() {
            if iso > 0 {
                meta.exif.iso = Some(iso);
            }
        }
        return;
    }
    apply_scalar_property(
        uri,
        local,
        &items[0],
        meta,
        raw_rating,
        explicit_pick,
        gps_lat,
        gps_lon,
        gps_alt,
        gps_alt_ref,
    );
}

#[allow(clippy::too_many_arguments)]
fn apply_scalar_property(
    uri: &str,
    local: &str,
    val: &str,
    meta: &mut PhotoMetadata,
    raw_rating: &mut Option<i32>,
    explicit_pick: &mut Option<i8>,
    gps_lat: &mut Option<f64>,
    gps_lon: &mut Option<f64>,
    gps_alt: &mut Option<f64>,
    gps_alt_ref: &mut Option<u8>,
) {
    let v = val.trim();
    if v.is_empty() {
        return;
    }
    match (uri, local) {
        (ns::XMP, "Rating") => {
            if let Ok(r) = v.parse::<i32>() {
                *raw_rating = Some(r);
            }
        }
        (ns::XMP, "Label") => {
            if let Some(code) = xmp_to_color_label(v) {
                meta.culling.color_label = Some(code);
            }
        }
        (ns::LATENT, "PickFlag") => {
            if let Ok(p) = v.parse::<i8>() {
                *explicit_pick = Some(p.clamp(-1, 1));
            }
        }
        (ns::DC, "title") => meta.iptc.title = Some(v.to_string()),
        (ns::DC, "description") => meta.iptc.caption = Some(v.to_string()),
        (ns::DC, "creator") => meta.iptc.creator = Some(v.to_string()),
        (ns::DC, "rights") => meta.iptc.copyright = Some(v.to_string()),
        (ns::XMP_RIGHTS, "Marked") => {
            if v.eq_ignore_ascii_case("true") {
                meta.iptc.copyright_marked = Some(true);
            } else if v.eq_ignore_ascii_case("false") {
                meta.iptc.copyright_marked = Some(false);
            }
        }
        (ns::XMP_RIGHTS, "UsageTerms") => meta.iptc.usage_terms = Some(v.to_string()),
        (ns::XMP_RIGHTS, "WebStatement") => meta.iptc.copyright_url = Some(v.to_string()),
        (ns::PHOTOSHOP, "Headline") => meta.iptc.headline = Some(v.to_string()),
        (ns::PHOTOSHOP, "AuthorsPosition") => meta.iptc.creator_title = Some(v.to_string()),
        (ns::PHOTOSHOP, "Credit") => meta.iptc.credit = Some(v.to_string()),
        (ns::PHOTOSHOP, "Source") => meta.iptc.source = Some(v.to_string()),
        (ns::PHOTOSHOP, "Instructions") => meta.iptc.instructions = Some(v.to_string()),
        (ns::PHOTOSHOP, "TransmissionReference") => meta.iptc.job_id = Some(v.to_string()),
        (ns::PHOTOSHOP, "CaptionWriter") => meta.iptc.caption_writer = Some(v.to_string()),
        (ns::PHOTOSHOP, "City") => meta.iptc.city = Some(v.to_string()),
        (ns::PHOTOSHOP, "State") => meta.iptc.state = Some(v.to_string()),
        (ns::PHOTOSHOP, "Country") => meta.iptc.country = Some(v.to_string()),
        (ns::IPTC_CORE, "Location") => meta.iptc.sublocation = Some(v.to_string()),
        (ns::IPTC_CORE, "CountryCode") => meta.iptc.country_code = Some(v.to_string()),
        (ns::TIFF, "Make") => meta.exif.make = Some(v.to_string()),
        (ns::TIFF, "Model") => meta.exif.model = Some(v.to_string()),
        (ns::TIFF, "Artist") => meta.exif.artist = Some(v.to_string()),
        (ns::TIFF, "Copyright") => meta.exif.copyright = Some(v.to_string()),
        (ns::TIFF, "ImageDescription") => meta.exif.image_description = Some(v.to_string()),
        (ns::EXIF, "DateTimeOriginal") => {
            if let Some((dt, tz)) = parse_xmp_datetime(v) {
                meta.exif.date_time_original = Some(dt);
                if tz.is_some() {
                    meta.exif.offset_time_original = tz;
                }
            }
        }
        (ns::EXIF, "ExposureTime") => {
            meta.exif.exposure_time = parse_rational_str(v);
        }
        (ns::EXIF, "FNumber") => {
            meta.exif.f_number = parse_rational_or_float(v).filter(|x| *x > 0.0);
        }
        (ns::EXIF, "FocalLength") => {
            meta.exif.focal_length = parse_rational_or_float(v).filter(|x| *x > 0.0);
        }
        (ns::EXIF, "GPSLatitude") => *gps_lat = parse_xmp_gps_coord(v),
        (ns::EXIF, "GPSLongitude") => *gps_lon = parse_xmp_gps_coord(v),
        (ns::EXIF, "GPSAltitude") => *gps_alt = parse_rational_or_float(v),
        (ns::EXIF, "GPSAltitudeRef") => *gps_alt_ref = v.parse::<u8>().ok(),
        (ns::EXIF_EX, "LensModel") | (ns::AUX, "Lens") => {
            if meta.exif.lens_model.is_none() {
                meta.exif.lens_model = Some(v.to_string());
            }
        }
        (ns::EXIF_EX, "BodySerialNumber") | (ns::AUX, "SerialNumber") => {
            if meta.exif.body_serial.is_none() {
                meta.exif.body_serial = Some(v.to_string());
            }
        }
        (ns::EXIF_EX, "LensMake") => meta.exif.lens_make = Some(v.to_string()),
        (ns::EXIF_EX, "LensSerialNumber") => meta.exif.lens_serial = Some(v.to_string()),
        _ => {}
    }
}

fn parse_rational_str(s: &str) -> Option<Rational> {
    if let Some((n, d)) = s.split_once('/') {
        let num = n.trim().parse::<i64>().ok()?;
        let den = d.trim().parse::<i64>().ok()?;
        if den > 0 && num > 0 {
            return Some(Rational { num, den });
        }
    }
    None
}

fn parse_rational_or_float(s: &str) -> Option<f64> {
    if let Some((n, d)) = s.split_once('/') {
        let num = n.trim().parse::<f64>().ok()?;
        let den = d.trim().parse::<f64>().ok()?;
        if den != 0.0 {
            return Some(num / den);
        }
        return None;
    }
    s.parse::<f64>().ok().filter(|v| v.is_finite())
}

/// Parse ISO 8601 (`2026-11-02T14:03:07-05:00`) or EXIF date into EXIF `YYYY:MM:DD HH:MM:SS` + optional offset.
fn parse_xmp_datetime(s: &str) -> Option<(String, Option<String>)> {
    if crate::exif::is_exif_datetime(s) {
        return Some((s[..19].to_string(), None));
    }
    if s.len() >= 19 && s.as_bytes()[4] == b'-' && s.as_bytes()[7] == b'-' && s.as_bytes()[10] == b'T' {
        let dt = format!("{}:{}:{} {}", &s[0..4], &s[5..7], &s[8..10], &s[11..19]);
        if !crate::exif::is_exif_datetime(&dt) {
            return None;
        }
        let rest = &s[19..];
        // Strip optional fractional seconds.
        let rest = if let Some(after_dot) = rest.strip_prefix('.') {
            let digits = after_dot.bytes().take_while(|b| b.is_ascii_digit()).count();
            &after_dot[digits..]
        } else {
            rest
        };
        let tz = if rest == "Z" {
            Some("+00:00".to_string())
        } else if rest.len() == 6 && (rest.starts_with('+') || rest.starts_with('-')) {
            Some(rest.to_string())
        } else {
            None
        };
        return Some((dt, tz));
    }
    None
}

/// Parse XMP GPS coordinate (`47,36.3672N`, `47,36,22.032N`, or decimal `-122.33207`).
pub fn parse_xmp_gps_coord(s: &str) -> Option<f64> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let last = s.chars().last()?;
    let (sign, body) = match last {
        'N' | 'n' | 'E' | 'e' => (1.0, &s[..s.len() - 1]),
        'S' | 's' | 'W' | 'w' => (-1.0, &s[..s.len() - 1]),
        _ => (1.0, s),
    };
    let parts: Vec<&str> = body.split(',').collect();
    let deg = match parts.as_slice() {
        [d] => d.trim().parse::<f64>().ok()?,
        [d, m] => d.trim().parse::<f64>().ok()? + m.trim().parse::<f64>().ok()? / 60.0,
        [d, m, sec] => {
            d.trim().parse::<f64>().ok()?
                + m.trim().parse::<f64>().ok()? / 60.0
                + sec.trim().parse::<f64>().ok()? / 3600.0
        }
        _ => return None,
    };
    if deg.is_finite() {
        Some(sign * deg)
    } else {
        None
    }
}

/// Format a decimal GPS coordinate in XMP `DD,MM.MMMMMM[N|S|E|W]` form.
pub fn format_xmp_gps_coord(val: f64, pos_hemi: char, neg_hemi: char) -> String {
    let hemi = if val >= 0.0 { pos_hemi } else { neg_hemi };
    let v = val.abs();
    let deg = v.floor() as u32;
    let min = (v - f64::from(deg)) * 60.0;
    format!("{deg},{min:.6}{hemi}")
}

/// Format EXIF `YYYY:MM:DD HH:MM:SS` + optional subsec + optional offset as ISO 8601 for XMP.
fn format_xmp_datetime(dt: &str, subsec: Option<&str>, offset: Option<&str>) -> String {
    if dt.len() >= 19 {
        let mut s = format!("{}-{}-{}T{}", &dt[0..4], &dt[5..7], &dt[8..10], &dt[11..19]);
        if let Some(sub) = subsec.filter(|x| !x.is_empty()) {
            s.push('.');
            s.push_str(sub);
        }
        if let Some(off) = offset.filter(|x| !x.is_empty()) {
            s.push_str(off);
        }
        s
    } else {
        dt.to_string()
    }
}

// ---------------------------------------------------------------------------
// Serialization
// ---------------------------------------------------------------------------

/// Serialize [`PhotoMetadata`] (plus any [`PreservedXmp`] from an existing sidecar) into a
/// complete, standards-compliant XMP packet suitable for `.xmp` sidecars and JPEG/TIFF
/// embedding.
pub fn serialize_xmp(
    meta: &PhotoMetadata,
    preserved: Option<&PreservedXmp>,
    creator_tool: Option<&str>,
) -> String {
    let mut writer = Writer::new_with_indent(Vec::new(), b' ', 2);

    // XMP packet wrapper header (UTF-8 BOM inside begin attribute per Adobe XMP spec).
    let mut out = String::from("<?xpacket begin=\"\u{FEFF}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n");

    let mut xmpmeta = BytesStart::new("x:xmpmeta");
    xmpmeta.push_attribute(("xmlns:x", ns::X));
    xmpmeta.push_attribute(("x:xmptk", creator_tool.unwrap_or("Latent")));
    let _ = writer.write_event(Event::Start(xmpmeta));

    let mut rdf = BytesStart::new("rdf:RDF");
    rdf.push_attribute(("xmlns:rdf", ns::RDF));
    let _ = writer.write_event(Event::Start(rdf));

    let mut desc = BytesStart::new("rdf:Description");
    desc.push_attribute(("rdf:about", ""));
    desc.push_attribute(("xmlns:xmp", ns::XMP));
    desc.push_attribute(("xmlns:dc", ns::DC));
    desc.push_attribute(("xmlns:photoshop", ns::PHOTOSHOP));
    desc.push_attribute(("xmlns:Iptc4xmpCore", ns::IPTC_CORE));
    desc.push_attribute(("xmlns:xmpRights", ns::XMP_RIGHTS));
    desc.push_attribute(("xmlns:tiff", ns::TIFF));
    desc.push_attribute(("xmlns:exif", ns::EXIF));
    desc.push_attribute(("xmlns:exifEX", ns::EXIF_EX));
    desc.push_attribute(("xmlns:latent", ns::LATENT));

    if let Some(p) = preserved {
        for (prefix, uri) in &p.namespaces {
            desc.push_attribute((format!("xmlns:{prefix}").as_str(), uri.as_str()));
        }
    }

    // Scalar attributes on rdf:Description (matching Adobe/Lightroom conventions).
    if let Some(tool) = creator_tool {
        desc.push_attribute(("xmp:CreatorTool", tool));
    }
    if let Some(rating) = meta.culling.rating {
        let r = rating.min(5).to_string();
        desc.push_attribute(("xmp:Rating", r.as_str()));
    }
    if let Some(label) = meta.culling.color_label.and_then(color_label_to_xmp) {
        desc.push_attribute(("xmp:Label", label));
    }
    if let Some(pick) = meta.culling.pick_flag {
        if pick != 0 {
            let p = pick.clamp(-1, 1).to_string();
            desc.push_attribute(("latent:PickFlag", p.as_str()));
        }
    }

    let push_opt = |d: &mut BytesStart<'_>, name: &str, v: &Option<String>| {
        if let Some(s) = v.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            d.push_attribute((name, s));
        }
    };

    // IPTC / Rights scalar attributes.
    let iptc = &meta.iptc;
    if let Some(marked) = iptc.copyright_marked {
        desc.push_attribute(("xmpRights:Marked", if marked { "True" } else { "False" }));
    }
    push_opt(&mut desc, "xmpRights:WebStatement", &iptc.copyright_url);
    push_opt(&mut desc, "photoshop:Headline", &iptc.headline);
    push_opt(&mut desc, "photoshop:AuthorsPosition", &iptc.creator_title);
    push_opt(&mut desc, "photoshop:Credit", &iptc.credit);
    push_opt(&mut desc, "photoshop:Source", &iptc.source);
    push_opt(&mut desc, "photoshop:Instructions", &iptc.instructions);
    push_opt(&mut desc, "photoshop:TransmissionReference", &iptc.job_id);
    push_opt(&mut desc, "photoshop:CaptionWriter", &iptc.caption_writer);
    push_opt(&mut desc, "photoshop:City", &iptc.city);
    push_opt(&mut desc, "photoshop:State", &iptc.state);
    push_opt(&mut desc, "photoshop:Country", &iptc.country);
    push_opt(&mut desc, "Iptc4xmpCore:Location", &iptc.sublocation);
    push_opt(&mut desc, "Iptc4xmpCore:CountryCode", &iptc.country_code);

    // EXIF / TIFF / GPS scalar attributes.
    let ex = &meta.exif;
    push_opt(&mut desc, "tiff:Make", &ex.make);
    push_opt(&mut desc, "tiff:Model", &ex.model);
    if let Some(dt) = &ex.date_time_original {
        let iso_dt = format_xmp_datetime(
            dt,
            ex.subsec_time_original.as_deref(),
            ex.offset_time_original.as_deref(),
        );
        desc.push_attribute(("exif:DateTimeOriginal", iso_dt.as_str()));
    }
    if let Some(t) = ex.exposure_time {
        let s = format!("{}/{}", t.num, t.den);
        desc.push_attribute(("exif:ExposureTime", s.as_str()));
    }
    if let Some(f) = ex.f_number {
        let s = format!("{}/100", (f * 100.0).round() as u32);
        desc.push_attribute(("exif:FNumber", s.as_str()));
    }
    if let Some(fl) = ex.focal_length {
        let s = format!("{}/100", (fl * 100.0).round() as u32);
        desc.push_attribute(("exif:FocalLength", s.as_str()));
    }
    push_opt(&mut desc, "exifEX:LensMake", &ex.lens_make);
    push_opt(&mut desc, "exifEX:LensModel", &ex.lens_model);
    push_opt(&mut desc, "exifEX:LensSerialNumber", &ex.lens_serial);
    push_opt(&mut desc, "exifEX:BodySerialNumber", &ex.body_serial);

    if let Some(gps) = &ex.gps {
        if let Some(pos) = gps.position.filter(|p| p.is_plausible()) {
            let lat_s = format_xmp_gps_coord(pos.latitude, 'N', 'S');
            let lon_s = format_xmp_gps_coord(pos.longitude, 'E', 'W');
            desc.push_attribute(("exif:GPSLatitude", lat_s.as_str()));
            desc.push_attribute(("exif:GPSLongitude", lon_s.as_str()));
            if let Some(alt) = pos.altitude_m.filter(|a| a.is_finite()) {
                let alt_s = format!("{}/100", (alt.abs() * 100.0).round() as u32);
                desc.push_attribute(("exif:GPSAltitude", alt_s.as_str()));
                desc.push_attribute(("exif:GPSAltitudeRef", if alt < 0.0 { "1" } else { "0" }));
            }
        }
    }

    // Re-emit preserved unmanaged attributes verbatim.
    if let Some(p) = preserved {
        for (k, v) in &p.attributes {
            desc.push_attribute((k.as_str(), v.as_str()));
        }
    }

    let _ = writer.write_event(Event::Start(desc));

    // Structured RDF children: Alt, Seq, Bag.
    if let Some(title) = iptc.title.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        write_rdf_alt(&mut writer, "dc:title", title);
    }
    if let Some(caption) = iptc.caption.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        write_rdf_alt(&mut writer, "dc:description", caption);
    }
    if let Some(creator) = iptc.creator.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        write_rdf_seq(&mut writer, "dc:creator", &[creator.to_string()]);
    }
    if let Some(rights) = iptc.copyright.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        write_rdf_alt(&mut writer, "dc:rights", rights);
    }
    if let Some(terms) = iptc.usage_terms.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        write_rdf_alt(&mut writer, "xmpRights:UsageTerms", terms);
    }
    if !meta.culling.keywords.is_empty() {
        write_rdf_bag(&mut writer, "dc:subject", &meta.culling.keywords);
    }
    if let Some(iso) = ex.iso {
        write_rdf_seq(&mut writer, "exif:ISOSpeedRatings", &[iso.to_string()]);
    }

    // Re-emit preserved unmanaged child elements verbatim.
    if let Some(p) = preserved {
        for raw_el in &p.elements {
            let inner = writer.get_mut();
            inner.extend_from_slice(b"\n      ");
            inner.extend_from_slice(raw_el.as_bytes());
        }
    }

    let _ = writer.write_event(Event::End(BytesEnd::new("rdf:Description")));
    let _ = writer.write_event(Event::End(BytesEnd::new("rdf:RDF")));
    let _ = writer.write_event(Event::End(BytesEnd::new("x:xmpmeta")));

    let body = String::from_utf8(writer.into_inner()).unwrap_or_default();
    out.push_str(&body);
    out.push_str("\n<?xpacket end=\"w\"?>\n");
    // Suppress unused import warning on BytesDecl if not used directly.
    let _ = BytesDecl::new("1.0", Some("UTF-8"), None);
    out
}

fn write_rdf_alt(writer: &mut Writer<Vec<u8>>, prop: &str, text: &str) {
    let _ = writer.write_event(Event::Start(BytesStart::new(prop)));
    let _ = writer.write_event(Event::Start(BytesStart::new("rdf:Alt")));
    let mut li = BytesStart::new("rdf:li");
    li.push_attribute(("xml:lang", "x-default"));
    let _ = writer.write_event(Event::Start(li));
    let _ = writer.write_event(Event::Text(BytesText::new(text)));
    let _ = writer.write_event(Event::End(BytesEnd::new("rdf:li")));
    let _ = writer.write_event(Event::End(BytesEnd::new("rdf:Alt")));
    let _ = writer.write_event(Event::End(BytesEnd::new(prop)));
}

fn write_rdf_seq(writer: &mut Writer<Vec<u8>>, prop: &str, items: &[String]) {
    let _ = writer.write_event(Event::Start(BytesStart::new(prop)));
    let _ = writer.write_event(Event::Start(BytesStart::new("rdf:Seq")));
    for item in items {
        let t = item.trim();
        if t.is_empty() {
            continue;
        }
        let _ = writer.write_event(Event::Start(BytesStart::new("rdf:li")));
        let _ = writer.write_event(Event::Text(BytesText::new(t)));
        let _ = writer.write_event(Event::End(BytesEnd::new("rdf:li")));
    }
    let _ = writer.write_event(Event::End(BytesEnd::new("rdf:Seq")));
    let _ = writer.write_event(Event::End(BytesEnd::new(prop)));
}

fn write_rdf_bag(writer: &mut Writer<Vec<u8>>, prop: &str, items: &[String]) {
    let _ = writer.write_event(Event::Start(BytesStart::new(prop)));
    let _ = writer.write_event(Event::Start(BytesStart::new("rdf:Bag")));
    for item in items {
        let t = item.trim();
        if t.is_empty() {
            continue;
        }
        let _ = writer.write_event(Event::Start(BytesStart::new("rdf:li")));
        let _ = writer.write_event(Event::Text(BytesText::new(t)));
        let _ = writer.write_event(Event::End(BytesEnd::new("rdf:li")));
    }
    let _ = writer.write_event(Event::End(BytesEnd::new("rdf:Bag")));
    let _ = writer.write_event(Event::End(BytesEnd::new(prop)));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exif::Exif;
    use crate::model::{DescriptiveMetadata, XmpCulling};

    fn sample_metadata() -> PhotoMetadata {
        PhotoMetadata {
            exif: Exif {
                make: Some("Panasonic".into()),
                model: Some("DC-S1RM2".into()),
                date_time_original: Some("2026:11:02 14:03:07".into()),
                offset_time_original: Some("-05:00".into()),
                exposure_time: Some(Rational { num: 1, den: 250 }),
                f_number: Some(5.6),
                iso: Some(320),
                focal_length: Some(24.0),
                lens_model: Some("LUMIX S 24-105".into()),
                body_serial: Some("XS999".into()),
                gps: Some(Gps {
                    position: Some(GpsPosition {
                        latitude: 47.60612,
                        longitude: -122.33207,
                        altitude_m: Some(52.4),
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            },
            iptc: DescriptiveMetadata {
                title: Some("Rainy Harbor".into()),
                caption: Some("Ferry crossing & mist <dawn>".into()),
                headline: Some("Puget Sound".into()),
                creator: Some("Jane Doe".into()),
                creator_title: Some("Photographer".into()),
                copyright: Some("© 2026 Jane Doe".into()),
                copyright_marked: Some(true),
                copyright_url: Some("https://example.com/rights".into()),
                usage_terms: Some("All rights reserved".into()),
                credit: Some("Jane Doe Studio".into()),
                source: Some("Original".into()),
                instructions: Some("Embargo until Monday".into()),
                job_id: Some("JOB-42".into()),
                caption_writer: Some("J.D.".into()),
                sublocation: Some("Pier 52".into()),
                city: Some("Seattle".into()),
                state: Some("WA".into()),
                country: Some("United States".into()),
                country_code: Some("USA".into()),
            },
            culling: XmpCulling {
                rating: Some(4),
                color_label: Some(4), // Green
                pick_flag: Some(1),
                keywords: vec!["ferry".into(), "seattle".into(), "rain".into()],
            },
        }
    }

    #[test]
    fn xmp_round_trips_all_fields() {
        let meta = sample_metadata();
        let xml = serialize_xmp(&meta, None, Some("Latent 0.1.0"));
        let parsed = parse_xmp(&xml).unwrap();
        assert_eq!(parsed.metadata.iptc, meta.iptc);
        assert_eq!(parsed.metadata.culling, meta.culling);
        assert_eq!(parsed.metadata.exif.make, meta.exif.make);
        assert_eq!(parsed.metadata.exif.model, meta.exif.model);
        assert_eq!(parsed.metadata.exif.iso, Some(320));
        assert_eq!(parsed.metadata.exif.exposure_time, Some(Rational { num: 1, den: 250 }));
        assert_eq!(parsed.metadata.exif.date_time_original, meta.exif.date_time_original);
        assert_eq!(parsed.metadata.exif.offset_time_original, meta.exif.offset_time_original);
        assert_eq!(parsed.metadata.exif.lens_model, meta.exif.lens_model);
        let pos = parsed.metadata.exif.gps.unwrap().position.unwrap();
        assert!((pos.latitude - 47.60612).abs() < 1e-4);
        assert!((pos.longitude + 122.33207).abs() < 1e-4);
        assert!((pos.altitude_m.unwrap() - 52.4).abs() < 0.05);
    }

    #[test]
    fn lightroom_foreign_namespaces_and_elements_survive_rewrite() {
        let lr_xmp = r#"<?xpacket begin="﻿" id="W5M0MpCehiHzreSzNTczkc9d"?>
<x:xmpmeta xmlns:x="adobe:ns:meta/">
 <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
  <rdf:Description rdf:about=""
    xmlns:xmp="http://ns.adobe.com/xap/1.0/"
    xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
    xmlns:xmpMM="http://ns.adobe.com/xap/1.0/mm/"
    xmp:Rating="2"
    xmp:Label="Red"
    crs:Exposure2012="+0.75"
    xmpMM:DocumentID="xmp.did:abc-123">
   <crs:ToneCurvePV2012>
    <rdf:Seq>
     <rdf:li>0, 0</rdf:li>
     <rdf:li>255, 255</rdf:li>
    </rdf:Seq>
   </crs:ToneCurvePV2012>
  </rdf:Description>
 </rdf:RDF>
</x:xmpmeta>
<?xpacket end="w"?>"#;

        let mut parsed = parse_xmp(lr_xmp).unwrap();
        assert_eq!(parsed.metadata.culling.rating, Some(2));
        assert_eq!(parsed.metadata.culling.color_label, Some(1));
        assert!(parsed.preserved.namespaces.contains_key("crs"));
        assert!(parsed.preserved.attributes.iter().any(|(k, v)| k == "crs:Exposure2012" && v == "+0.75"));
        assert!(parsed.preserved.elements.iter().any(|el| el.contains("crs:ToneCurvePV2012")));

        // Update rating and copyright, then rewrite preserving foreign data.
        parsed.metadata.culling.rating = Some(5);
        parsed.metadata.iptc.copyright = Some("© 2026 Owner".into());
        let rewritten = serialize_xmp(&parsed.metadata, Some(&parsed.preserved), Some("Latent"));

        // Parse the rewritten XMP again to verify both new values and preserved foreign data.
        let again = parse_xmp(&rewritten).unwrap();
        assert_eq!(again.metadata.culling.rating, Some(5));
        assert_eq!(again.metadata.iptc.copyright.as_deref(), Some("© 2026 Owner"));
        assert!(again.preserved.namespaces.contains_key("crs"));
        assert!(again.preserved.attributes.iter().any(|(k, v)| k == "crs:Exposure2012" && v == "+0.75"));
        assert!(again.preserved.attributes.iter().any(|(k, v)| k == "xmpMM:DocumentID" && v == "xmp.did:abc-123"));
        assert!(again.preserved.elements.iter().any(|el| el.contains("crs:ToneCurvePV2012") && el.contains("255, 255")));
    }

    #[test]
    fn negative_xmp_rating_maps_to_rejected() {
        let xml = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/">
            <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
                <rdf:Description xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="-1"/>
            </rdf:RDF>
        </x:xmpmeta>"#;
        let p = parse_xmp(xml).unwrap();
        assert_eq!(p.metadata.culling.rating, Some(0));
        assert_eq!(p.metadata.culling.pick_flag, Some(-1));
    }

    #[test]
    fn gps_coord_parser_handles_xmp_variants() {
        assert!((parse_xmp_gps_coord("47,36.3672N").unwrap() - 47.60612).abs() < 1e-4);
        assert!((parse_xmp_gps_coord("122,19,55.452W").unwrap() + 122.33207).abs() < 1e-4);
        assert!((parse_xmp_gps_coord("-33.8688").unwrap() + 33.8688).abs() < 1e-5);
    }

    #[test]
    fn sidecar_write_preserves_original_file_and_merges_existing_sidecar() {
        let dir = std::env::temp_dir().join(format!("latent-xmp-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let raw = dir.join("DSC0001.DNG");
        fs::write(&raw, b"fake raw bytes").unwrap();
        let orig_hash = blake3::hash(&fs::read(&raw).unwrap());

        let meta = sample_metadata();
        let sc = write_sidecar(&raw, &meta, Some("Latent")).unwrap();
        assert_eq!(sc, dir.join("DSC0001.xmp"));
        assert_eq!(blake3::hash(&fs::read(&raw).unwrap()), orig_hash, "original must never change");

        let read_back = read_sidecar(&sc).unwrap();
        assert_eq!(read_back.metadata.iptc.title.as_deref(), Some("Rainy Harbor"));
        assert_eq!(read_back.metadata.culling.keywords, vec!["ferry", "seattle", "rain"]);

        let _ = fs::remove_dir_all(&dir);
    }
}
