//! Unified metadata model: EXIF/GPS facts, editable IPTC/copyright/location fields,
//! XMP culling values, and export metadata preservation policy.

use serde::{Deserialize, Serialize};

use crate::exif::{self, Exif, ExifSelection};
use crate::iptc::{self, Iptc};
use crate::tiffwrite::IfdBuilder;
use crate::xmp;

/// Editable IPTC Core / Dublin Core / Rights / Location metadata for a photograph.
///
/// Populated at import time from XMP sidecar (highest priority), embedded XMP, IPTC-IIM,
/// and EXIF Artist/Copyright/ImageDescription (lowest priority). After import, the catalog
/// holds the authoritative copy; original RAW files are never modified.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DescriptiveMetadata {
    /// `dc:title` / IIM `2:05` Object Name.
    pub title: Option<String>,
    /// `dc:description` / IIM `2:120` Caption / EXIF `ImageDescription`.
    pub caption: Option<String>,
    /// `photoshop:Headline` / IIM `2:105`.
    pub headline: Option<String>,
    /// `dc:creator` / IIM `2:80` By-line / EXIF `Artist`.
    pub creator: Option<String>,
    /// `photoshop:AuthorsPosition` / IIM `2:85` By-line Title.
    pub creator_title: Option<String>,
    /// `dc:rights` / IIM `2:116` Copyright Notice / EXIF `Copyright`.
    pub copyright: Option<String>,
    /// `xmpRights:Marked`: `Some(true)` = copyrighted, `Some(false)` = public domain, `None` = unknown.
    pub copyright_marked: Option<bool>,
    /// `xmpRights:WebStatement`: URL for copyright info / licensing.
    pub copyright_url: Option<String>,
    /// `xmpRights:UsageTerms`: rights usage terms.
    pub usage_terms: Option<String>,
    /// `photoshop:Credit` / IIM `2:110` Credit Line.
    pub credit: Option<String>,
    /// `photoshop:Source` / IIM `2:115` Source.
    pub source: Option<String>,
    /// `photoshop:Instructions` / IIM `2:40` Special Instructions.
    pub instructions: Option<String>,
    /// `photoshop:TransmissionReference` / IIM `2:103` Job Identifier.
    pub job_id: Option<String>,
    /// `photoshop:CaptionWriter` / IIM `2:122` Writer/Editor.
    pub caption_writer: Option<String>,
    /// `Iptc4xmpCore:Location` / IIM `2:92` Sublocation.
    pub sublocation: Option<String>,
    /// `photoshop:City` / IIM `2:90` City.
    pub city: Option<String>,
    /// `photoshop:State` / IIM `2:95` Province/State.
    pub state: Option<String>,
    /// `photoshop:Country` / IIM `2:101` Country Name.
    pub country: Option<String>,
    /// `Iptc4xmpCore:CountryCode` / IIM `2:100` ISO Country Code.
    pub country_code: Option<String>,
}

impl DescriptiveMetadata {
    /// True when no descriptive or rights field is set.
    pub fn is_empty(&self) -> bool {
        *self == DescriptiveMetadata::default()
    }

    /// True when any location field (sublocation, city, state, country, country_code) is set.
    pub fn has_location(&self) -> bool {
        self.sublocation.is_some()
            || self.city.is_some()
            || self.state.is_some()
            || self.country.is_some()
            || self.country_code.is_some()
    }

    /// Trim whitespace from all string fields and convert empty strings to `None`.
    pub fn sanitize(&mut self) {
        fn clean(opt: &mut Option<String>) {
            if let Some(s) = opt {
                let t = s.trim();
                if t.is_empty() {
                    *opt = None;
                } else if t.len() != s.len() {
                    *s = t.to_string();
                }
            }
        }
        clean(&mut self.title);
        clean(&mut self.caption);
        clean(&mut self.headline);
        clean(&mut self.creator);
        clean(&mut self.creator_title);
        clean(&mut self.copyright);
        clean(&mut self.copyright_url);
        clean(&mut self.usage_terms);
        clean(&mut self.credit);
        clean(&mut self.source);
        clean(&mut self.instructions);
        clean(&mut self.job_id);
        clean(&mut self.caption_writer);
        clean(&mut self.sublocation);
        clean(&mut self.city);
        clean(&mut self.state);
        clean(&mut self.country);
        clean(&mut self.country_code);
    }

    /// Fill any `None` fields here from `other` (does not overwrite existing values).
    pub fn fill_missing_from(&mut self, other: &DescriptiveMetadata) {
        macro_rules! fill {
            ($($f:ident),*) => { $( if self.$f.is_none() { self.$f = other.$f.clone(); } )* };
        }
        fill!(
            title, caption, headline, creator, creator_title, copyright, copyright_marked,
            copyright_url, usage_terms, credit, source, instructions, job_id, caption_writer,
            sublocation, city, state, country, country_code
        );
    }

    /// Fill missing fields from a legacy IPTC-IIM block.
    pub fn fill_missing_from_iim(&mut self, iim: &Iptc) {
        if self.title.is_none() {
            self.title = iim.object_name.clone();
        }
        if self.caption.is_none() {
            self.caption = iim.caption.clone();
        }
        if self.headline.is_none() {
            self.headline = iim.headline.clone();
        }
        if self.creator.is_none() && !iim.by_line.is_empty() {
            self.creator = Some(iim.by_line.join(", "));
        }
        if self.creator_title.is_none() {
            self.creator_title = iim.by_line_title.clone();
        }
        if self.copyright.is_none() {
            self.copyright = iim.copyright_notice.clone();
        }
        if self.credit.is_none() {
            self.credit = iim.credit.clone();
        }
        if self.source.is_none() {
            self.source = iim.source.clone();
        }
        if self.instructions.is_none() {
            self.instructions = iim.special_instructions.clone();
        }
        if self.job_id.is_none() {
            self.job_id = iim.transmission_reference.clone();
        }
        if self.caption_writer.is_none() {
            self.caption_writer = iim.caption_writer.clone();
        }
        if self.sublocation.is_none() {
            self.sublocation = iim.sublocation.clone();
        }
        if self.city.is_none() {
            self.city = iim.city.clone();
        }
        if self.state.is_none() {
            self.state = iim.province_state.clone();
        }
        if self.country.is_none() {
            self.country = iim.country.clone();
        }
        if self.country_code.is_none() {
            self.country_code = iim.country_code.clone();
        }
    }

    /// Fill missing `creator`, `copyright`, and `caption` from EXIF IFD0 tags.
    pub fn fill_missing_from_exif(&mut self, exif: &Exif) {
        if self.creator.is_none() {
            self.creator = exif.artist.clone().or_else(|| exif.camera_owner.clone());
        }
        if self.copyright.is_none() {
            self.copyright = exif.copyright.clone();
        }
        if self.caption.is_none() {
            self.caption = exif.image_description.clone();
        }
    }

    /// Build a legacy IPTC-IIM block from these fields, filtered by export policy.
    pub fn to_iim(
        &self,
        include_iptc: bool,
        include_location: bool,
        include_copyright: bool,
        keywords: &[String],
    ) -> Iptc {
        let mut out = Iptc::default();
        if include_iptc {
            out.object_name = self.title.clone();
            out.caption = self.caption.clone();
            out.headline = self.headline.clone();
            out.credit = self.credit.clone();
            out.source = self.source.clone();
            out.special_instructions = self.instructions.clone();
            out.transmission_reference = self.job_id.clone();
            out.caption_writer = self.caption_writer.clone();
            if include_location {
                out.sublocation = self.sublocation.clone();
                out.city = self.city.clone();
                out.province_state = self.state.clone();
                out.country = self.country.clone();
                out.country_code = self.country_code.clone();
            }
        }
        if include_copyright || include_iptc {
            if let Some(c) = &self.creator {
                out.by_line.push(c.clone());
            }
            if include_iptc {
                out.by_line_title = self.creator_title.clone();
            }
        }
        if include_copyright {
            out.copyright_notice = self.copyright.clone();
        }
        if !keywords.is_empty() {
            out.keywords = keywords.to_vec();
        }
        out
    }
}

/// Culling fields that can travel in XMP sidecars and exports.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct XmpCulling {
    /// Star rating (0-5).
    pub rating: Option<u8>,
    /// Color label (0 = none, 1-5 = Red/Orange/Yellow/Green/Blue).
    pub color_label: Option<u8>,
    /// Pick flag (-1 = reject, 0 = unflagged, 1 = pick).
    pub pick_flag: Option<i8>,
    /// Keywords (`dc:subject`).
    pub keywords: Vec<String>,
}

impl XmpCulling {
    /// True when no culling values are present.
    pub fn is_empty(&self) -> bool {
        self.rating.is_none()
            && self.color_label.is_none()
            && self.pick_flag.is_none()
            && self.keywords.is_empty()
    }

    /// Fill missing values from `other` and merge keywords case-insensitively.
    pub fn fill_missing_from(&mut self, other: &XmpCulling) {
        if self.rating.is_none() {
            self.rating = other.rating;
        }
        if self.color_label.is_none() {
            self.color_label = other.color_label;
        }
        if self.pick_flag.is_none() {
            self.pick_flag = other.pick_flag;
        }
        for kw in &other.keywords {
            let norm = kw.trim().to_lowercase();
            if !norm.is_empty() && !self.keywords.iter().any(|k| k.trim().to_lowercase() == norm) {
                self.keywords.push(kw.trim().to_string());
            }
        }
    }
}

/// Complete metadata view for one photograph: EXIF/GPS facts + editable IPTC/rights + culling.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PhotoMetadata {
    /// Camera, lens, exposure, capture dates and GPS read from the original file.
    pub exif: Exif,
    /// Editable IPTC Core / copyright / location / description fields.
    pub iptc: DescriptiveMetadata,
    /// Culling state (rating, color label, pick flag, keywords) when travelling to/from XMP.
    pub culling: XmpCulling,
}

impl PhotoMetadata {
    /// True when there is no EXIF, IPTC, or culling metadata at all.
    pub fn is_empty(&self) -> bool {
        self.exif.is_empty() && self.iptc.is_empty() && self.culling.is_empty()
    }
}

/// Controls which metadata categories are preserved on export.
///
/// Spec §7: "preserve source metadata unless user opts out." Accordingly, [`Default`]
/// preserves everything.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportMetadataOptions {
    /// Preserve camera, lens, exposure and capture-date EXIF tags.
    pub include_camera_exif: bool,
    /// Preserve GPS coordinates, altitude, direction and IPTC location fields.
    pub include_location: bool,
    /// Preserve IPTC descriptive fields (title, caption, headline, credit, source, etc.).
    pub include_iptc: bool,
    /// Preserve copyright, creator, usage terms and copyright URL.
    pub include_copyright: bool,
    /// Preserve keywords, rating and color label in embedded XMP / IPTC.
    pub include_keywords_and_ratings: bool,
}

impl Default for ExportMetadataOptions {
    fn default() -> Self {
        Self::all()
    }
}

impl ExportMetadataOptions {
    /// Preserve all source and catalog metadata (the default).
    pub const fn all() -> Self {
        Self {
            include_camera_exif: true,
            include_location: true,
            include_iptc: true,
            include_copyright: true,
            include_keywords_and_ratings: true,
        }
    }

    /// Preserve everything except GPS and IPTC location fields (privacy preset).
    pub const fn no_location() -> Self {
        Self {
            include_camera_exif: true,
            include_location: false,
            include_iptc: true,
            include_copyright: true,
            include_keywords_and_ratings: true,
        }
    }

    /// Strip camera EXIF, GPS, IPTC descriptions and keywords; keep only creator and copyright.
    pub const fn copyright_only() -> Self {
        Self {
            include_camera_exif: false,
            include_location: false,
            include_iptc: false,
            include_copyright: true,
            include_keywords_and_ratings: false,
        }
    }

    /// Strip all metadata (explicit user opt-out). Only the embedded ICC profile remains.
    pub const fn strip_all() -> Self {
        Self {
            include_camera_exif: false,
            include_location: false,
            include_iptc: false,
            include_copyright: false,
            include_keywords_and_ratings: false,
        }
    }

    /// Parse a preset name (`"all"`, `"no-location"`, `"copyright-only"`, `"none"` / `"strip"`).
    pub fn from_preset(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "all" | "preserve" | "full" => Some(Self::all()),
            "no-location" | "no-gps" | "strip-gps" => Some(Self::no_location()),
            "copyright-only" | "copyright" => Some(Self::copyright_only()),
            "none" | "strip" | "strip-all" => Some(Self::strip_all()),
            _ => None,
        }
    }

    /// Human-readable label for export reports and UI.
    pub fn describe(self) -> &'static str {
        if self == Self::all() {
            "all metadata preserved"
        } else if self == Self::no_location() {
            "all metadata preserved except location/GPS"
        } else if self == Self::copyright_only() {
            "copyright and creator only"
        } else if self == Self::strip_all() {
            "all metadata stripped (opt-out)"
        } else {
            "custom metadata selection"
        }
    }

    /// True when every metadata group has been opted out of.
    pub const fn is_strip_all(self) -> bool {
        !self.include_camera_exif
            && !self.include_location
            && !self.include_iptc
            && !self.include_copyright
            && !self.include_keywords_and_ratings
    }
}

/// Prepared binary/XML payloads ready for JPEG or TIFF export embedding.
#[derive(Clone, Debug, Default)]
pub struct ExportMetadataPayloads {
    /// IFD0 (with EXIF and GPS sub-IFDs) to embed in JPEG APP1 or merge into TIFF IFD0.
    pub exif_ifd0: Option<IfdBuilder>,
    /// XMP XML packet to embed in JPEG APP1 (`http://ns.adobe.com/xap/1.0/\0`) or TIFF tag 700.
    pub xmp_packet: Option<String>,
    /// IPTC-IIM bytes to embed in JPEG APP13 (Photoshop IRB) or TIFF tag 33723.
    pub iptc_iim: Option<Vec<u8>>,
}

impl ExportMetadataPayloads {
    /// True when no metadata will be embedded.
    pub fn is_empty(&self) -> bool {
        self.exif_ifd0.is_none() && self.xmp_packet.is_none() && self.iptc_iim.is_none()
    }
}

/// Build the EXIF, XMP, and IPTC-IIM payloads to embed in an exported JPEG or TIFF.
pub fn build_export_payloads(
    meta: &PhotoMetadata,
    options: ExportMetadataOptions,
    software: &str,
    width: u32,
    height: u32,
    modify_date: Option<&str>,
) -> ExportMetadataPayloads {
    if options.is_strip_all() {
        return ExportMetadataPayloads::default();
    }

    // 1. EXIF IFD0 (with EXIF + GPS sub-IFDs).
    let exif_sel = ExifSelection {
        camera: options.include_camera_exif,
        gps: options.include_location,
        rights: options.include_copyright,
        description: options.include_iptc,
    };
    let artist = meta.iptc.creator.as_deref().or(meta.exif.artist.as_deref());
    let copyright = meta.iptc.copyright.as_deref().or(meta.exif.copyright.as_deref());
    let description = meta
        .iptc
        .caption
        .as_deref()
        .or(meta.exif.image_description.as_deref());

    let ifd0 = exif::build_export_ifd0(
        &meta.exif,
        exif_sel,
        artist,
        copyright,
        description,
        software,
        width,
        height,
        modify_date,
    );
    let exif_ifd0 = if ifd0.is_empty() { None } else { Some(ifd0) };

    // 2. Legacy IPTC-IIM.
    let keywords: &[String] = if options.include_keywords_and_ratings {
        &meta.culling.keywords
    } else {
        &[]
    };
    let iim_struct = meta.iptc.to_iim(
        options.include_iptc,
        options.include_location,
        options.include_copyright,
        keywords,
    );
    let iptc_iim = if iim_struct.is_empty() {
        None
    } else {
        Some(iptc::encode_iim(&iim_struct))
    };

    // 3. XMP packet (filtered according to options).
    let mut filtered = PhotoMetadata::default();
    if options.include_camera_exif {
        filtered.exif = meta.exif.clone();
        if !options.include_location {
            filtered.exif.gps = None;
        }
    } else if options.include_location {
        filtered.exif.gps = meta.exif.gps.clone();
    }
    if options.include_iptc {
        filtered.iptc = meta.iptc.clone();
        if !options.include_location {
            filtered.iptc.sublocation = None;
            filtered.iptc.city = None;
            filtered.iptc.state = None;
            filtered.iptc.country = None;
            filtered.iptc.country_code = None;
        }
        if !options.include_copyright {
            filtered.iptc.copyright = None;
            filtered.iptc.copyright_marked = None;
            filtered.iptc.copyright_url = None;
            filtered.iptc.usage_terms = None;
        }
    } else if options.include_copyright {
        filtered.iptc.creator = meta.iptc.creator.clone();
        filtered.iptc.copyright = meta.iptc.copyright.clone();
        filtered.iptc.copyright_marked = meta.iptc.copyright_marked;
        filtered.iptc.copyright_url = meta.iptc.copyright_url.clone();
        filtered.iptc.usage_terms = meta.iptc.usage_terms.clone();
    }
    if options.include_keywords_and_ratings {
        filtered.culling = meta.culling.clone();
    }

    let xmp_packet = if filtered.is_empty() {
        None
    } else {
        Some(xmp::serialize_xmp(&filtered, None, Some(software)))
    };

    ExportMetadataPayloads {
        exif_ifd0,
        xmp_packet,
        iptc_iim,
    }
}
