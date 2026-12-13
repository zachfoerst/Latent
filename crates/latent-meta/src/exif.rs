//! EXIF and GPS: the typed subset Latent reads from originals and writes into exports.
//!
//! Values are kept close to how the file stores them (EXIF date strings, exposure time as a
//! rational) so that an export can write back exactly what the camera recorded rather than a
//! float that has been through a round trip. Maker notes are deliberately *not* read or
//! copied: they are proprietary, their internal offsets break when moved, and copying them
//! into an export is how editors produce files other tools call corrupt.

use serde::{Deserialize, Serialize};

use crate::tiff::{Ifd, TiffReader};
use crate::tiffwrite::{IfdBuilder, Value};

/// TIFF/EXIF tag numbers used here.
#[allow(missing_docs)]
pub mod tag {
    // IFD0
    pub const IMAGE_DESCRIPTION: u16 = 0x010E;
    pub const MAKE: u16 = 0x010F;
    pub const MODEL: u16 = 0x0110;
    pub const ORIENTATION: u16 = 0x0112;
    pub const SOFTWARE: u16 = 0x0131;
    pub const DATE_TIME: u16 = 0x0132;
    pub const ARTIST: u16 = 0x013B;
    pub const XMP: u16 = 0x02BC;
    pub const COPYRIGHT: u16 = 0x8298;
    pub const IPTC_NAA: u16 = 0x83BB;
    pub const EXIF_IFD: u16 = 0x8769;
    pub const GPS_IFD: u16 = 0x8825;
    // EXIF IFD
    pub const EXPOSURE_TIME: u16 = 0x829A;
    pub const F_NUMBER: u16 = 0x829D;
    pub const EXPOSURE_PROGRAM: u16 = 0x8822;
    pub const ISO: u16 = 0x8827;
    pub const EXIF_VERSION: u16 = 0x9000;
    pub const DATE_TIME_ORIGINAL: u16 = 0x9003;
    pub const DATE_TIME_DIGITIZED: u16 = 0x9004;
    pub const OFFSET_TIME: u16 = 0x9010;
    pub const OFFSET_TIME_ORIGINAL: u16 = 0x9011;
    pub const OFFSET_TIME_DIGITIZED: u16 = 0x9012;
    pub const EXPOSURE_BIAS: u16 = 0x9204;
    pub const METERING_MODE: u16 = 0x9207;
    pub const FLASH: u16 = 0x9209;
    pub const FOCAL_LENGTH: u16 = 0x920A;
    pub const SUBSEC_TIME_ORIGINAL: u16 = 0x9291;
    pub const COLOR_SPACE: u16 = 0xA001;
    pub const PIXEL_X_DIMENSION: u16 = 0xA002;
    pub const PIXEL_Y_DIMENSION: u16 = 0xA003;
    pub const EXPOSURE_MODE: u16 = 0xA402;
    pub const WHITE_BALANCE: u16 = 0xA403;
    pub const FOCAL_LENGTH_35MM: u16 = 0xA405;
    pub const CAMERA_OWNER: u16 = 0xA430;
    pub const BODY_SERIAL: u16 = 0xA431;
    pub const LENS_SPECIFICATION: u16 = 0xA432;
    pub const LENS_MAKE: u16 = 0xA433;
    pub const LENS_MODEL: u16 = 0xA434;
    pub const LENS_SERIAL: u16 = 0xA435;
    // GPS IFD
    pub const GPS_VERSION: u16 = 0x0000;
    pub const GPS_LAT_REF: u16 = 0x0001;
    pub const GPS_LAT: u16 = 0x0002;
    pub const GPS_LON_REF: u16 = 0x0003;
    pub const GPS_LON: u16 = 0x0004;
    pub const GPS_ALT_REF: u16 = 0x0005;
    pub const GPS_ALT: u16 = 0x0006;
    pub const GPS_TIME: u16 = 0x0007;
    pub const GPS_SPEED_REF: u16 = 0x000C;
    pub const GPS_SPEED: u16 = 0x000D;
    pub const GPS_IMG_DIR_REF: u16 = 0x0010;
    pub const GPS_IMG_DIR: u16 = 0x0011;
    pub const GPS_DATE: u16 = 0x001D;
}

/// A rational as stored in the file, e.g. an exposure time of `1/250`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rational {
    /// Numerator.
    pub num: i64,
    /// Denominator (never zero once constructed by the reader).
    pub den: i64,
}

impl Rational {
    /// Value as a float.
    pub fn value(self) -> f64 {
        self.num as f64 / self.den as f64
    }

    /// Exposure-time style text: `1/250`, `0.5`, `2`, `30`.
    pub fn exposure_text(self) -> String {
        let v = self.value();
        if v > 0.0 && v < 0.3 {
            format!("1/{}", (1.0 / v).round() as i64)
        } else if (v - v.round()).abs() < 1e-6 {
            format!("{}", v.round() as i64)
        } else {
            format!("{v:.1}")
        }
    }
}

/// A position from the GPS IFD (or an XMP `exif:GPS*` property).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct GpsPosition {
    /// Decimal degrees, north positive.
    pub latitude: f64,
    /// Decimal degrees, east positive.
    pub longitude: f64,
    /// Metres above sea level (negative below), if recorded.
    pub altitude_m: Option<f64>,
}

impl GpsPosition {
    /// True when the position is a plausible point on Earth. Cameras without a fix write
    /// zeros or garbage; `(0, 0)` is treated as "no fix" because a real photograph at Null
    /// Island is far less likely than a GPS module that never locked.
    pub fn is_plausible(&self) -> bool {
        self.latitude.is_finite()
            && self.longitude.is_finite()
            && self.latitude.abs() <= 90.0
            && self.longitude.abs() <= 180.0
            && !(self.latitude == 0.0 && self.longitude == 0.0)
    }

    /// `47.60612° N, 122.33207° W` style text.
    pub fn text(&self) -> String {
        format!(
            "{:.5}° {}, {:.5}° {}",
            self.latitude.abs(),
            if self.latitude >= 0.0 { "N" } else { "S" },
            self.longitude.abs(),
            if self.longitude >= 0.0 { "E" } else { "W" }
        )
    }
}

/// GPS fields beyond the position.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Gps {
    /// The fix, when one is recorded and plausible.
    pub position: Option<GpsPosition>,
    /// UTC timestamp of the fix as `YYYY:MM:DD HH:MM:SS`, when both date and time are present.
    pub timestamp_utc: Option<String>,
    /// Direction the camera pointed, degrees.
    pub img_direction: Option<f64>,
    /// `T` (true north) or `M` (magnetic) for [`Gps::img_direction`].
    pub img_direction_ref: Option<String>,
}

impl Gps {
    /// True when nothing was recorded.
    pub fn is_empty(&self) -> bool {
        self.position.is_none() && self.timestamp_utc.is_none() && self.img_direction.is_none()
    }
}

/// The EXIF subset Latent understands, read from an original.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Exif {
    // ---- IFD0 ----
    /// Camera manufacturer.
    pub make: Option<String>,
    /// Camera model.
    pub model: Option<String>,
    /// Software that wrote the file (usually camera firmware).
    pub software: Option<String>,
    /// `Artist`: the photographer, if set in camera.
    pub artist: Option<String>,
    /// `Copyright`, if set in camera.
    pub copyright: Option<String>,
    /// `ImageDescription`.
    pub image_description: Option<String>,
    /// Orientation (1-8) as recorded. Exports never copy it: their pixels are upright.
    pub orientation: Option<u16>,
    /// `DateTime` (modification time) as written: `YYYY:MM:DD HH:MM:SS`.
    pub date_time: Option<String>,

    // ---- EXIF IFD ----
    /// Capture time as written: `YYYY:MM:DD HH:MM:SS` (camera local time).
    pub date_time_original: Option<String>,
    /// Digitisation time as written.
    pub date_time_digitized: Option<String>,
    /// UTC offset of [`Exif::date_time_original`], e.g. `-05:00`.
    pub offset_time_original: Option<String>,
    /// Sub-second digits of [`Exif::date_time_original`].
    pub subsec_time_original: Option<String>,
    /// Exposure time in seconds, as stored.
    pub exposure_time: Option<Rational>,
    /// F-number.
    pub f_number: Option<f64>,
    /// ISO speed.
    pub iso: Option<u32>,
    /// Exposure compensation in EV.
    pub exposure_bias: Option<f64>,
    /// Exposure program code (EXIF 2.32 table).
    pub exposure_program: Option<u16>,
    /// Metering mode code.
    pub metering_mode: Option<u16>,
    /// Flash bit field.
    pub flash: Option<u16>,
    /// Focal length in millimetres.
    pub focal_length: Option<f64>,
    /// 35 mm equivalent focal length.
    pub focal_length_35mm: Option<u16>,
    /// Exposure mode: 0 auto, 1 manual, 2 auto bracket.
    pub exposure_mode: Option<u16>,
    /// White balance: 0 auto, 1 manual.
    pub white_balance: Option<u16>,
    /// `CameraOwnerName`.
    pub camera_owner: Option<String>,
    /// `BodySerialNumber`.
    pub body_serial: Option<String>,
    /// `LensMake`.
    pub lens_make: Option<String>,
    /// `LensModel`.
    pub lens_model: Option<String>,
    /// `LensSerialNumber`.
    pub lens_serial: Option<String>,
    /// `LensSpecification`: min/max focal length, min/max f-number at those.
    pub lens_specification: Option<[f64; 4]>,

    // ---- GPS IFD ----
    /// GPS data, if the GPS IFD exists.
    pub gps: Option<Gps>,
}

impl Exif {
    /// True when nothing at all was read.
    pub fn is_empty(&self) -> bool {
        *self == Exif::default()
    }

    /// Fill every field that is `None` here from `other`. Used to combine the EXIF found
    /// in several places in one file (e.g. RW2 IFD0 plus its embedded JPEG).
    pub fn fill_missing_from(&mut self, other: &Exif) {
        macro_rules! fill {
            ($($f:ident),*) => { $( if self.$f.is_none() { self.$f = other.$f.clone(); } )* };
        }
        fill!(
            make, model, software, artist, copyright, image_description, orientation, date_time,
            date_time_original, date_time_digitized, offset_time_original, subsec_time_original,
            exposure_time, f_number, iso, exposure_bias, exposure_program, metering_mode, flash,
            focal_length, focal_length_35mm, exposure_mode, white_balance, camera_owner,
            body_serial, lens_make, lens_model, lens_serial, lens_specification, gps
        );
    }
}

/// What one TIFF stream yielded: typed EXIF plus the raw IPTC and XMP blocks it carried.
#[derive(Clone, Debug, Default)]
pub struct TiffMetadata {
    /// Typed EXIF.
    pub exif: Exif,
    /// Raw IPTC-IIM bytes from tag 33723, if present.
    pub iptc: Option<Vec<u8>>,
    /// Raw XMP packet from tag 700, if present.
    pub xmp: Option<Vec<u8>>,
    /// True when an offset pointed beyond the buffer that was parsed.
    pub wanted_more: bool,
}

/// Read EXIF/GPS/IPTC/XMP from a TIFF stream (a TIFF-based RAW, or a JPEG APP1 payload).
pub fn read_tiff(data: &[u8]) -> Option<TiffMetadata> {
    let r = TiffReader::new(data)?;
    let ifd0 = r.ifd(r.first_ifd())?;
    let mut out = TiffMetadata::default();
    read_ifd0(&ifd0, &mut out.exif);
    out.iptc = ifd0.get(tag::IPTC_NAA).map(|e| e.bytes.to_vec());
    out.xmp = ifd0.get(tag::XMP).map(|e| e.bytes.to_vec());
    if let Some(exif) = r.sub_ifd(&ifd0, tag::EXIF_IFD) {
        read_exif_ifd(&exif, &mut out.exif);
    }
    if let Some(gps) = r.sub_ifd(&ifd0, tag::GPS_IFD) {
        out.exif.gps = read_gps_ifd(&gps);
    }
    out.wanted_more = r.wanted_more();
    Some(out)
}

/// Read the standard IFD0 fields into `exif`.
pub fn read_ifd0(ifd: &Ifd<'_>, exif: &mut Exif) {
    let text = |t| ifd.get(t).and_then(|e| e.text());
    exif.make = text(tag::MAKE);
    exif.model = text(tag::MODEL);
    exif.software = text(tag::SOFTWARE);
    exif.artist = text(tag::ARTIST);
    exif.copyright = ifd.get(tag::COPYRIGHT).and_then(|e| copyright_text(e.bytes));
    exif.image_description = text(tag::IMAGE_DESCRIPTION).filter(|d| !is_placeholder_description(d));
    exif.orientation = ifd.get(tag::ORIENTATION).and_then(|e| e.uint()).map(|v| v as u16);
    exif.date_time = text(tag::DATE_TIME).filter(|d| is_exif_datetime(d));
}

/// Read the EXIF sub-IFD fields into `exif`.
pub fn read_exif_ifd(ifd: &Ifd<'_>, exif: &mut Exif) {
    let text = |t| ifd.get(t).and_then(|e| e.text());
    let short = |t| ifd.get(t).and_then(|e| e.uint()).map(|v| v as u16);
    exif.date_time_original = text(tag::DATE_TIME_ORIGINAL).filter(|d| is_exif_datetime(d));
    exif.date_time_digitized = text(tag::DATE_TIME_DIGITIZED).filter(|d| is_exif_datetime(d));
    exif.offset_time_original = text(tag::OFFSET_TIME_ORIGINAL).filter(|o| is_utc_offset(o));
    exif.subsec_time_original = text(tag::SUBSEC_TIME_ORIGINAL).filter(|s| s.chars().all(|c| c.is_ascii_digit()));
    exif.exposure_time = ifd
        .get(tag::EXPOSURE_TIME)
        .and_then(|e| e.rationals().first().copied())
        .filter(|&(n, d)| d > 0 && n > 0)
        .map(|(num, den)| Rational { num, den });
    exif.f_number = ifd.get(tag::F_NUMBER).and_then(|e| e.float()).filter(|v| *v > 0.0);
    exif.iso = ifd.get(tag::ISO).and_then(|e| e.uint()).filter(|v| *v > 0);
    exif.exposure_bias = ifd.get(tag::EXPOSURE_BIAS).and_then(|e| e.float()).filter(|v| v.abs() < 100.0);
    exif.exposure_program = short(tag::EXPOSURE_PROGRAM);
    exif.metering_mode = short(tag::METERING_MODE);
    exif.flash = short(tag::FLASH);
    exif.focal_length = ifd.get(tag::FOCAL_LENGTH).and_then(|e| e.float()).filter(|v| *v > 0.0);
    exif.focal_length_35mm = short(tag::FOCAL_LENGTH_35MM).filter(|v| *v > 0);
    exif.exposure_mode = short(tag::EXPOSURE_MODE);
    exif.white_balance = short(tag::WHITE_BALANCE);
    exif.camera_owner = text(tag::CAMERA_OWNER);
    exif.body_serial = text(tag::BODY_SERIAL).filter(|s| !is_null_serial(s));
    exif.lens_make = text(tag::LENS_MAKE);
    exif.lens_model = text(tag::LENS_MODEL);
    exif.lens_serial = text(tag::LENS_SERIAL).filter(|s| !is_null_serial(s));
    exif.lens_specification = ifd.get(tag::LENS_SPECIFICATION).and_then(|e| {
        let r = e.rationals();
        if r.len() != 4 {
            return None;
        }
        // 0/0 entries mean "unknown"; keep them as 0.
        let f = |(n, d): (i64, i64)| if d == 0 { 0.0 } else { n as f64 / d as f64 };
        Some([f(r[0]), f(r[1]), f(r[2]), f(r[3])])
    });
}

/// Read a GPS IFD.
pub fn read_gps_ifd(ifd: &Ifd<'_>) -> Option<Gps> {
    let text = |t| ifd.get(t).and_then(|e| e.text());
    let dms = |t| -> Option<f64> {
        let r = ifd.get(t)?.rationals();
        if r.len() != 3 || r.iter().any(|&(_, d)| d == 0) {
            return None;
        }
        let v = r[0].0 as f64 / r[0].1 as f64 + r[1].0 as f64 / r[1].1 as f64 / 60.0
            + r[2].0 as f64 / r[2].1 as f64 / 3600.0;
        Some(v)
    };
    let mut gps = Gps::default();
    if let (Some(lat), Some(lon)) = (dms(tag::GPS_LAT), dms(tag::GPS_LON)) {
        let lat = if text(tag::GPS_LAT_REF).as_deref() == Some("S") { -lat } else { lat };
        let lon = if text(tag::GPS_LON_REF).as_deref() == Some("W") { -lon } else { lon };
        let altitude_m = ifd.get(tag::GPS_ALT).and_then(|e| e.float()).map(|a| {
            let below = ifd.get(tag::GPS_ALT_REF).and_then(|e| e.uint()) == Some(1);
            if below {
                -a
            } else {
                a
            }
        });
        let p = GpsPosition {
            latitude: lat,
            longitude: lon,
            altitude_m,
        };
        if p.is_plausible() {
            gps.position = Some(p);
        }
    }
    if let (Some(date), Some(time)) = (text(tag::GPS_DATE), ifd.get(tag::GPS_TIME).map(|e| e.floats())) {
        if time.len() == 3 && is_exif_date(&date) {
            let secs = time[2].floor() as u32;
            gps.timestamp_utc = Some(format!(
                "{date} {:02}:{:02}:{:02}",
                time[0] as u32, time[1] as u32, secs
            ));
        }
    }
    gps.img_direction = ifd.get(tag::GPS_IMG_DIR).and_then(|e| e.float()).filter(|d| (0.0..=360.0).contains(d));
    if gps.img_direction.is_some() {
        gps.img_direction_ref = text(tag::GPS_IMG_DIR_REF);
    }
    if gps.is_empty() {
        None
    } else {
        Some(gps)
    }
}

/// EXIF `Copyright` may hold "photographer\0editor"; join the parts readably.
fn copyright_text(bytes: &[u8]) -> Option<String> {
    let parts: Vec<String> = bytes
        .split(|&b| b == 0)
        .filter_map(crate::tiff::decode_text)
        .collect();
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("; "))
    }
}

/// Cameras fill `ImageDescription` with boilerplate; storing it as a caption would be noise.
fn is_placeholder_description(d: &str) -> bool {
    let t = d.trim().to_ascii_uppercase();
    t.is_empty()
        || t == "OLYMPUS DIGITAL CAMERA"
        || t == "SONY DSC"
        || t == "DIGITAL CAMERA"
        || t == "DCIM"
        || t.starts_with("KODAK")
        || t.chars().all(|c| c == ' ' || c == '?')
}

fn is_null_serial(s: &str) -> bool {
    s.chars().all(|c| c == '0' || c == ' ')
}

/// `YYYY:MM:DD HH:MM:SS` with plausible numbers (not `0000:00:00 00:00:00`).
pub fn is_exif_datetime(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() < 19 {
        return false;
    }
    let digits = [0, 1, 2, 3, 5, 6, 8, 9, 11, 12, 14, 15, 17, 18];
    if !digits.iter().all(|&i| b[i].is_ascii_digit()) {
        return false;
    }
    if b[4] != b':' || b[7] != b':' || b[10] != b' ' || b[13] != b':' || b[16] != b':' {
        return false;
    }
    is_exif_date(&s[..10])
}

fn is_exif_date(s: &str) -> bool {
    let p: Vec<&str> = s.split(':').collect();
    if p.len() != 3 {
        return false;
    }
    let (Ok(y), Ok(m), Ok(d)) = (p[0].parse::<u32>(), p[1].parse::<u32>(), p[2].parse::<u32>()) else {
        return false;
    };
    y >= 1800 && (1..=12).contains(&m) && (1..=31).contains(&d)
}

fn is_utc_offset(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 6
        && (b[0] == b'+' || b[0] == b'-')
        && b[1].is_ascii_digit()
        && b[2].is_ascii_digit()
        && b[3] == b':'
        && b[4].is_ascii_digit()
        && b[5].is_ascii_digit()
}

// ---------------------------------------------------------------------------
// Writing
// ---------------------------------------------------------------------------

fn rational_u(v: f64, den: u32) -> (u32, u32) {
    ((v * f64::from(den)).round().max(0.0) as u32, den)
}

fn rational_s(v: f64, den: i32) -> (i32, i32) {
    ((v * f64::from(den)).round() as i32, den)
}

fn dms(v: f64) -> Vec<(u32, u32)> {
    let v = v.abs();
    let d = v.floor();
    let m = ((v - d) * 60.0).floor();
    let s = ((v - d) * 60.0 - m) * 60.0;
    vec![(d as u32, 1), (m as u32, 1), rational_u(s, 10_000)]
}

/// Which groups of EXIF to write into an export.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExifSelection {
    /// Camera, lens, exposure and capture-time fields.
    pub camera: bool,
    /// The GPS IFD.
    pub gps: bool,
    /// `Artist` and `Copyright`.
    pub rights: bool,
    /// `ImageDescription`.
    pub description: bool,
}

/// Build the IFD0 (with EXIF and GPS children) for an export.
///
/// `artist`, `copyright` and `description` are the catalog's current values, which override
/// the camera's. `width`/`height` are the exported pixel dimensions. `software` names the
/// writer. Orientation is always written as 1 when anything is written: an export's pixels
/// are already upright, and copying the camera's orientation would rotate them twice.
pub fn build_export_ifd0(
    source: &Exif,
    selection: ExifSelection,
    artist: Option<&str>,
    copyright: Option<&str>,
    description: Option<&str>,
    software: &str,
    width: u32,
    height: u32,
    modify_date: Option<&str>,
) -> IfdBuilder {
    let mut ifd0 = IfdBuilder::new();
    if selection.camera {
        ifd0.set_text(tag::MAKE, source.make.as_deref());
        ifd0.set_text(tag::MODEL, source.model.as_deref());
    }
    if selection.rights {
        ifd0.set_text(tag::ARTIST, artist);
        ifd0.set_text(tag::COPYRIGHT, copyright);
    }
    if selection.description {
        ifd0.set_text(tag::IMAGE_DESCRIPTION, description);
    }

    let mut exif = IfdBuilder::new();
    if selection.camera {
        let e = source;
        exif.set_text(tag::DATE_TIME_ORIGINAL, e.date_time_original.as_deref());
        exif.set_text(tag::DATE_TIME_DIGITIZED, e.date_time_digitized.as_deref());
        exif.set_text(tag::OFFSET_TIME_ORIGINAL, e.offset_time_original.as_deref());
        exif.set_text(tag::SUBSEC_TIME_ORIGINAL, e.subsec_time_original.as_deref());
        if let Some(t) = e.exposure_time {
            if let (Ok(n), Ok(d)) = (u32::try_from(t.num), u32::try_from(t.den)) {
                exif.set(tag::EXPOSURE_TIME, Value::Rational(vec![(n, d)]));
            }
        }
        if let Some(f) = e.f_number {
            exif.set(tag::F_NUMBER, Value::Rational(vec![rational_u(f, 100)]));
        }
        if let Some(iso) = e.iso {
            exif.set(tag::ISO, Value::Short(vec![iso.min(65535) as u16]));
        }
        if let Some(b) = e.exposure_bias {
            exif.set(tag::EXPOSURE_BIAS, Value::SRational(vec![rational_s(b, 100)]));
        }
        if let Some(v) = e.exposure_program {
            exif.set(tag::EXPOSURE_PROGRAM, Value::Short(vec![v]));
        }
        if let Some(v) = e.metering_mode {
            exif.set(tag::METERING_MODE, Value::Short(vec![v]));
        }
        if let Some(v) = e.flash {
            exif.set(tag::FLASH, Value::Short(vec![v]));
        }
        if let Some(f) = e.focal_length {
            exif.set(tag::FOCAL_LENGTH, Value::Rational(vec![rational_u(f, 100)]));
        }
        if let Some(v) = e.focal_length_35mm {
            exif.set(tag::FOCAL_LENGTH_35MM, Value::Short(vec![v]));
        }
        if let Some(v) = e.exposure_mode {
            exif.set(tag::EXPOSURE_MODE, Value::Short(vec![v]));
        }
        if let Some(v) = e.white_balance {
            exif.set(tag::WHITE_BALANCE, Value::Short(vec![v]));
        }
        exif.set_text(tag::CAMERA_OWNER, e.camera_owner.as_deref());
        exif.set_text(tag::BODY_SERIAL, e.body_serial.as_deref());
        exif.set_text(tag::LENS_MAKE, e.lens_make.as_deref());
        exif.set_text(tag::LENS_MODEL, e.lens_model.as_deref());
        exif.set_text(tag::LENS_SERIAL, e.lens_serial.as_deref());
        if let Some(s) = e.lens_specification {
            exif.set(
                tag::LENS_SPECIFICATION,
                Value::Rational(s.iter().map(|v| rational_u(*v, 100)).collect()),
            );
        }
    }

    let mut gps_ifd = IfdBuilder::new();
    if selection.gps {
        if let Some(gps) = &source.gps {
            if let Some(p) = gps.position.filter(|p| p.is_plausible()) {
                gps_ifd.set(tag::GPS_VERSION, Value::Byte(vec![2, 3, 0, 0]));
                gps_ifd.set(tag::GPS_LAT_REF, Value::Ascii(if p.latitude >= 0.0 { "N" } else { "S" }.into()));
                gps_ifd.set(tag::GPS_LAT, Value::Rational(dms(p.latitude)));
                gps_ifd.set(tag::GPS_LON_REF, Value::Ascii(if p.longitude >= 0.0 { "E" } else { "W" }.into()));
                gps_ifd.set(tag::GPS_LON, Value::Rational(dms(p.longitude)));
                if let Some(a) = p.altitude_m.filter(|a| a.is_finite()) {
                    gps_ifd.set(tag::GPS_ALT_REF, Value::Byte(vec![u8::from(a < 0.0)]));
                    gps_ifd.set(tag::GPS_ALT, Value::Rational(vec![rational_u(a.abs(), 100)]));
                }
            }
            if let Some(ts) = gps.timestamp_utc.as_deref().filter(|t| is_exif_datetime(t)) {
                gps_ifd.set(tag::GPS_DATE, Value::Ascii(ts[..10].to_string()));
                let h: u32 = ts[11..13].parse().unwrap_or(0);
                let m: u32 = ts[14..16].parse().unwrap_or(0);
                let s: u32 = ts[17..19].parse().unwrap_or(0);
                gps_ifd.set(tag::GPS_TIME, Value::Rational(vec![(h, 1), (m, 1), (s, 1)]));
            }
            if let Some(d) = gps.img_direction {
                gps_ifd.set(
                    tag::GPS_IMG_DIR_REF,
                    Value::Ascii(gps.img_direction_ref.clone().unwrap_or_else(|| "T".into())),
                );
                gps_ifd.set(tag::GPS_IMG_DIR, Value::Rational(vec![rational_u(d, 100)]));
            }
        }
    }

    let anything = !ifd0.is_empty() || !exif.is_empty() || !gps_ifd.is_empty();
    if !anything {
        return IfdBuilder::new();
    }
    ifd0.set(tag::ORIENTATION, Value::Short(vec![1]));
    ifd0.set_text(tag::SOFTWARE, Some(software));
    ifd0.set_text(tag::DATE_TIME, modify_date.filter(|d| is_exif_datetime(d)));
    exif.set(tag::EXIF_VERSION, Value::Undefined(b"0232".to_vec()));
    exif.set(tag::COLOR_SPACE, Value::Short(vec![1])); // sRGB: exports embed sRGB
    exif.set(tag::PIXEL_X_DIMENSION, Value::Long(vec![width]));
    exif.set(tag::PIXEL_Y_DIMENSION, Value::Long(vec![height]));
    ifd0.set_child(tag::EXIF_IFD, exif);
    ifd0.set_child(tag::GPS_IFD, gps_ifd);
    ifd0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tiffwrite::tiff_stream;

    fn sample_exif() -> Exif {
        Exif {
            make: Some("Panasonic".into()),
            model: Some("DC-S1RM2".into()),
            artist: Some("Camera Artist".into()),
            copyright: Some("Camera Copyright".into()),
            orientation: Some(6),
            date_time_original: Some("2026:11:02 14:03:07".into()),
            offset_time_original: Some("-05:00".into()),
            subsec_time_original: Some("42".into()),
            exposure_time: Some(Rational { num: 1, den: 250 }),
            f_number: Some(5.6),
            iso: Some(400),
            exposure_bias: Some(-0.33),
            focal_length: Some(50.0),
            focal_length_35mm: Some(50),
            lens_model: Some("LUMIX S 50/F1.8".into()),
            body_serial: Some("XS1234".into()),
            gps: Some(Gps {
                position: Some(GpsPosition {
                    latitude: 47.606_12,
                    longitude: -122.332_07,
                    altitude_m: Some(-12.5),
                }),
                timestamp_utc: Some("2026:11:02 19:03:05".into()),
                img_direction: Some(271.5),
                img_direction_ref: Some("T".into()),
            }),
            ..Default::default()
        }
    }

    const ALL: ExifSelection = ExifSelection {
        camera: true,
        gps: true,
        rights: true,
        description: true,
    };

    #[test]
    fn export_ifd_round_trips_through_the_reader() {
        let src = sample_exif();
        let ifd0 = build_export_ifd0(
            &src,
            ALL,
            Some("Catalog Creator"),
            Some("© Catalog"),
            Some("A caption"),
            "Latent test",
            4000,
            3000,
            Some("2026:12:12 10:00:00"),
        );
        let bytes = tiff_stream(&ifd0);
        let back = read_tiff(&bytes).unwrap().exif;
        assert_eq!(back.make.as_deref(), Some("Panasonic"));
        assert_eq!(back.artist.as_deref(), Some("Catalog Creator"), "catalog value wins");
        assert_eq!(back.copyright.as_deref(), Some("© Catalog"));
        assert_eq!(back.image_description.as_deref(), Some("A caption"));
        assert_eq!(back.orientation, Some(1), "exports are upright; never copy orientation 6");
        assert_eq!(back.date_time_original, src.date_time_original);
        assert_eq!(back.offset_time_original, src.offset_time_original);
        assert_eq!(back.subsec_time_original, src.subsec_time_original);
        assert_eq!(back.exposure_time, Some(Rational { num: 1, den: 250 }));
        assert_eq!(back.f_number, Some(5.6));
        assert_eq!(back.iso, Some(400));
        assert_eq!(back.exposure_bias, Some(-0.33));
        assert_eq!(back.focal_length_35mm, Some(50));
        assert_eq!(back.lens_model, src.lens_model);
        assert_eq!(back.body_serial, src.body_serial);
        let g = back.gps.unwrap();
        let p = g.position.unwrap();
        assert!((p.latitude - 47.606_12).abs() < 1e-6);
        assert!((p.longitude + 122.332_07).abs() < 1e-6);
        assert!((p.altitude_m.unwrap() + 12.5).abs() < 1e-6);
        assert_eq!(g.timestamp_utc.as_deref(), Some("2026:11:02 19:03:05"));
        assert_eq!(g.img_direction, Some(271.5));
    }

    #[test]
    fn deselected_groups_are_not_written() {
        let src = sample_exif();
        let sel = ExifSelection {
            camera: true,
            gps: false,
            rights: false,
            description: false,
        };
        let ifd0 = build_export_ifd0(&src, sel, Some("A"), Some("C"), Some("D"), "L", 10, 10, None);
        let back = read_tiff(&tiff_stream(&ifd0)).unwrap().exif;
        assert!(back.gps.is_none(), "GPS must be stripped");
        assert!(back.artist.is_none() && back.copyright.is_none() && back.image_description.is_none());
        assert_eq!(back.iso, Some(400));

        let none = ExifSelection {
            camera: false,
            gps: false,
            rights: false,
            description: false,
        };
        assert!(build_export_ifd0(&src, none, Some("A"), None, None, "L", 1, 1, None).is_empty());
    }

    #[test]
    fn implausible_values_are_dropped_on_read() {
        assert!(!is_exif_datetime("0000:00:00 00:00:00"));
        assert!(!is_exif_datetime("    :  :     :  :  "));
        assert!(is_exif_datetime("2026:01:31 23:59:59"));
        assert!(!GpsPosition { latitude: 0.0, longitude: 0.0, altitude_m: None }.is_plausible());
        assert!(!GpsPosition { latitude: 91.0, longitude: 0.0, altitude_m: None }.is_plausible());
        assert!(is_placeholder_description("OLYMPUS DIGITAL CAMERA         "));
    }

    #[test]
    fn exposure_text_is_photographic() {
        assert_eq!(Rational { num: 1, den: 250 }.exposure_text(), "1/250");
        assert_eq!(Rational { num: 10, den: 2500 }.exposure_text(), "1/250");
        assert_eq!(Rational { num: 30, den: 1 }.exposure_text(), "30");
        assert_eq!(Rational { num: 1, den: 2 }.exposure_text(), "0.5");
    }

    #[test]
    fn fill_missing_keeps_existing_values() {
        let mut a = Exif { make: Some("A".into()), ..Default::default() };
        let b = Exif { make: Some("B".into()), iso: Some(100), ..Default::default() };
        a.fill_missing_from(&b);
        assert_eq!(a.make.as_deref(), Some("A"));
        assert_eq!(a.iso, Some(100));
    }
}
