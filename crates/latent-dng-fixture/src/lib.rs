//! Generator for small, structurally valid DNG files used by Latent's tests.
//!
//! ## Why synthetic
//!
//! The integration tests need a real RAW file to push through LibRaw, but the
//! specification is explicit that the owner's photographs are not committed to the
//! repository (spec section 12), and third-party sample sets (camera manufacturer
//! samples, RAW sample archives) come with unclear or absent redistribution licences.
//! Committing any of them would be a licence problem waiting to happen.
//!
//! So Latent generates its own. These files are:
//!
//! * **Genuinely RAW.** Uncompressed Bayer CFA mosaics in a DNG 1.4 container, with
//!   `ColorMatrix1`, `AsShotNeutral`, `BlackLevel` and `WhiteLevel` set. LibRaw parses
//!   and demosaics them through exactly the same code path it uses for a camera file;
//!   nothing is stubbed or shortcut.
//! * **Wholly Latent's own work.** No bytes come from a camera, a manufacturer SDK or a
//!   third-party sample, so the licence is Latent's own and redistribution is
//!   unambiguous. See `docs/TEST_FIXTURES.md`.
//! * **Deterministic.** The same spec produces the same bytes, so a test failure is about
//!   the pipeline and not about a file that drifted.
//!
//! ## What they are not
//!
//! They are not a substitute for real camera files. They cannot tell you whether a
//! Panasonic S1R II or a Ricoh GR IV decodes correctly, because they contain none of the
//! quirks a real camera writes (compressed strips, maker notes, lens tables, real sensor
//! noise, real colour matrices). They test Latent's pipeline, not LibRaw's camera
//! coverage. Importing the owner's own RAWs remains the acceptance test for that, and
//! `latent capabilities` prints the camera table of the linked LibRaw build.

#![warn(missing_docs)]

use std::fs;
use std::io;
use std::path::Path;

/// Bayer colour filter array layouts.
///
/// DNG's `CFAPattern` encodes colours as 0 = red, 1 = green, 2 = blue, row-major over
/// the 2x2 repeat.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cfa {
    /// G R / B G — the most common layout, and what most DNG converters emit.
    Grbg,
    /// R G / G B
    Rggb,
    /// G B / R G
    Gbrg,
    /// B G / G R
    Bggr,
}

/// One colour channel of a Bayer mosaic.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Channel {
    /// Red.
    Red,
    /// Green.
    Green,
    /// Blue.
    Blue,
}

impl Cfa {
    /// The four `CFAPattern` bytes for this layout.
    pub fn pattern_bytes(self) -> [u8; 4] {
        let v = |c: Channel| match c {
            Channel::Red => 0u8,
            Channel::Green => 1,
            Channel::Blue => 2,
        };
        match self {
            Cfa::Grbg => [v(Channel::Green), v(Channel::Red), v(Channel::Blue), v(Channel::Green)],
            Cfa::Rggb => [v(Channel::Red), v(Channel::Green), v(Channel::Green), v(Channel::Blue)],
            Cfa::Gbrg => [v(Channel::Green), v(Channel::Blue), v(Channel::Red), v(Channel::Green)],
            Cfa::Bggr => [v(Channel::Blue), v(Channel::Green), v(Channel::Green), v(Channel::Red)],
        }
    }

    /// Which single channel the mosaic records at pixel `(x, y)`.
    pub fn channel_at(self, x: usize, y: usize) -> Channel {
        let idx = (y % 2) * 2 + (x % 2);
        match self.pattern_bytes()[idx] {
            0 => Channel::Red,
            2 => Channel::Blue,
            _ => Channel::Green,
        }
    }

    /// The four characters a decoder reports for this layout, e.g. `"GRBG"`.
    pub fn label(self) -> &'static str {
        match self {
            Cfa::Grbg => "GRBG",
            Cfa::Rggb => "RGGB",
            Cfa::Gbrg => "GBRG",
            Cfa::Bggr => "BGGR",
        }
    }
}

/// The intended (post-demosaic) content of a fixture, expressed in linear RGB.
///
/// Patterns are described in terms of the image a decoder *should* produce, not in terms
/// of mosaic samples. The writer converts to mosaic using the fixture's CFA, which is
/// what lets a test say "a neutral ramp" and have that mean the same thing whatever
/// Bayer layout is under test.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pattern {
    /// A single flat linear RGB value everywhere.
    Flat([u16; 3]),
    /// Vertical bands of increasing neutral level, from 0 up to `max`.
    ///
    /// Used to prove the decode is *linear*: doubling the band value must double the
    /// decoded value, which is false for any gamma-encoded output.
    NeutralRamp {
        /// Number of bands across the image width.
        bands: usize,
        /// Code value of the brightest band.
        max: u16,
    },
    /// Three equal vertical bands of pure red, pure green and pure blue at `max`.
    ///
    /// Exercises CFA colour separation: a decoder that mixed up the pattern would swap
    /// these bands.
    PrimaryPatches {
        /// Code value of each saturated patch.
        max: u16,
    },
    /// A hue sweep across the frame with a luminance ramp down it.
    ///
    /// Not a test of any particular property: it exists so a human can look at a render and
    /// judge smooth hue transitions, skin-adjacent colours and highlight behaviour at a
    /// glance, which flat patches and ramps cannot show.
    HueSweep {
        /// Peak code value at the top-left of the frame.
        max: u16,
    },
    /// A neutral checkerboard, to exercise demosaic interpolation at hard edges.
    Checkerboard {
        /// Size of each square in pixels.
        period: usize,
        /// Code value of the "on" squares.
        on: u16,
        /// Code value of the "off" squares.
        off: u16,
    },
}

impl Pattern {
    /// The intended linear RGB at `(x, y)`, in raw code values.
    pub fn rgb_at(self, x: usize, y: usize, width: usize, height: usize) -> [u16; 3] {
        match self {
            Pattern::Flat(rgb) => rgb,
            Pattern::NeutralRamp { bands, max } => {
                let bands = bands.max(1);
                let band = (x * bands / width.max(1)).min(bands - 1);
                let v = if bands == 1 {
                    max
                } else {
                    (u32::from(max) * band as u32 / (bands - 1) as u32) as u16
                };
                [v, v, v]
            }
            Pattern::PrimaryPatches { max } => {
                let third = (width / 3).max(1);
                if x < third {
                    [max, 0, 0]
                } else if x < 2 * third {
                    [0, max, 0]
                } else {
                    [0, 0, max]
                }
            }
            Pattern::Checkerboard { period, on, off } => {
                let period = period.max(1);
                let cell = (x / period) + (y / period);
                let v = if cell % 2 == 0 { on } else { off };
                [v, v, v]
            }
            Pattern::HueSweep { max } => {
                // Hue sweeps left to right; value falls from `max` at the top to a tenth of
                // it at the bottom, so a single render shows hue behaviour across the whole
                // range and shadow behaviour at once. Saturation is held at 0.7 so the
                // colours stay inside what a camera could plausibly record.
                let fx = if width > 1 { x as f64 / (width - 1) as f64 } else { 0.0 };
                let fy = if height > 1 { y as f64 / (height - 1) as f64 } else { 0.0 };
                let value = f64::from(max) * (1.0 - 0.9 * fy);
                hsv_to_rgb(fx * 360.0, 0.7, value)
            }
        }
    }
}

/// Convert HSV to raw RGB code values.
///
/// `hue` is in degrees, `saturation` in 0..1, `value` in code units. Written out here
/// rather than pulled from a crate because it is ten lines and the fixture crate has no
/// dependencies at all.
fn hsv_to_rgb(hue: f64, saturation: f64, value: f64) -> [u16; 3] {
    let h = ((hue % 360.0) + 360.0) % 360.0 / 60.0;
    let sector = h.floor() as usize % 6;
    let frac = h - h.floor();
    let s = saturation.clamp(0.0, 1.0);
    let p = value * (1.0 - s);
    let q = value * (1.0 - s * frac);
    let t = value * (1.0 - s * (1.0 - frac));
    let (r, g, b) = match sector {
        0 => (value, t, p),
        1 => (q, value, p),
        2 => (p, value, t),
        3 => (p, q, value),
        4 => (t, p, value),
        _ => (value, p, q),
    };
    let to_u16 = |v: f64| -> u16 {
        v.round().clamp(0.0, f64::from(u16::MAX)) as u16
    };
    [to_u16(r), to_u16(g), to_u16(b)]
}

/// A complete description of a fixture DNG.
#[derive(Clone, Debug)]
pub struct FixtureSpec {
    /// Image width in pixels. Must be even and at least 8, so that a Bayer mosaic has a
    /// whole number of repeats and a demosaic has something to work with.
    pub width: usize,
    /// Image height in pixels. Must be even and at least 8.
    pub height: usize,
    /// Bayer layout.
    pub cfa: Cfa,
    /// Content.
    pub pattern: Pattern,
    /// Sensor saturation level, written to DNG tag `WhiteLevel`.
    pub white_level: u32,
    /// Sensor black level, written to DNG tag `BlackLevel`.
    pub black_level: u32,
    /// Bits of real sensor data. Values are stored in 16-bit containers regardless, which
    /// is what real DNGs from 12- and 14-bit sensors do.
    pub raw_bits: u32,
    /// `UniqueCameraModel`; also written as `Make` and `Model`.
    pub camera_model: String,
    /// DNG `ColorMatrix1`: converts XYZ to camera-native RGB under
    /// `calibration_illuminant`. Identity by default, so camera space *is* XYZ and the
    /// fixture's expected colours do not depend on a matrix convention that would first
    /// have to be reverse-engineered from the decoder.
    pub color_matrix1: [[f64; 3]; 3],
    /// DNG `AsShotNeutral`: the camera-native values of a neutral colour. `[1,1,1]`
    /// means no white-balance shift is applied.
    pub as_shot_neutral: [f64; 3],
    /// DNG `CalibrationIlluminant1` as an EXIF LightSource value (21 = D65, 23 = D50).
    pub calibration_illuminant: u16,
}

impl Default for FixtureSpec {
    fn default() -> Self {
        FixtureSpec {
            width: 64,
            height: 48,
            cfa: Cfa::Grbg,
            pattern: Pattern::Flat([2048, 2048, 2048]),
            white_level: 16383,
            black_level: 0,
            raw_bits: 14,
            camera_model: "Latent Synthetic Test Camera".to_string(),
            color_matrix1: [
                [1.0, 0.0, 0.0],
                [0.0, 1.0, 0.0],
                [0.0, 0.0, 1.0],
            ],
            as_shot_neutral: [1.0, 1.0, 1.0],
            calibration_illuminant: 21,
        }
    }
}

impl FixtureSpec {
    /// Maximum code value this fixture will write, clamped to the sensor white level.
    pub fn max_code(&self) -> u16 {
        self.white_level.min(u32::from(u16::MAX)) as u16
    }

    /// Validate the spec before building, so a bad fixture is a clear error from Latent
    /// rather than a file LibRaw rejects for an obscure reason.
    pub fn validate(&self) -> Result<(), String> {
        if self.width % 2 != 0 || self.height % 2 != 0 {
            return Err(format!(
                "fixture dimensions {}x{} are not both even; a Bayer mosaic needs a whole number of 2x2 repeats",
                self.width, self.height
            ));
        }
        if self.width < 8 || self.height < 8 {
            return Err(format!(
                "fixture {}x{} is smaller than 8x8; too small to demosaic meaningfully",
                self.width, self.height
            ));
        }
        if self.white_level <= self.black_level {
            return Err(format!(
                "white level {} must exceed black level {}",
                self.white_level, self.black_level
            ));
        }
        if self.white_level > u32::from(u16::MAX) {
            return Err(format!(
                "white level {} does not fit in a 16-bit container",
                self.white_level
            ));
        }
        if !(1..=16).contains(&self.raw_bits) {
            return Err(format!("raw_bits {} is not between 1 and 16", self.raw_bits));
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// TIFF / DNG encoding
// ---------------------------------------------------------------------------

const TYPE_BYTE: u16 = 1;
const TYPE_ASCII: u16 = 2;
const TYPE_SHORT: u16 = 3;
const TYPE_LONG: u16 = 4;
const TYPE_RATIONAL: u16 = 5;
const TYPE_SRATIONAL: u16 = 10;

const TAG_NEW_SUBFILE_TYPE: u16 = 254;
const TAG_IMAGE_WIDTH: u16 = 256;
const TAG_IMAGE_LENGTH: u16 = 257;
const TAG_BITS_PER_SAMPLE: u16 = 258;
const TAG_COMPRESSION: u16 = 259;
const TAG_PHOTOMETRIC: u16 = 262;
const TAG_MAKE: u16 = 271;
const TAG_MODEL: u16 = 272;
const TAG_STRIP_OFFSETS: u16 = 273;
const TAG_SAMPLES_PER_PIXEL: u16 = 277;
const TAG_ROWS_PER_STRIP: u16 = 278;
const TAG_STRIP_BYTE_COUNTS: u16 = 279;
const TAG_X_RESOLUTION: u16 = 282;
const TAG_Y_RESOLUTION: u16 = 283;
const TAG_PLANAR_CONFIG: u16 = 284;
const TAG_RESOLUTION_UNIT: u16 = 296;
const TAG_SOFTWARE: u16 = 305;
const TAG_CFA_REPEAT_PATTERN_DIM: u16 = 33421;
const TAG_CFA_PATTERN: u16 = 33422;
const TAG_DNG_VERSION: u16 = 50706;
const TAG_DNG_BACKWARD_VERSION: u16 = 50707;
const TAG_UNIQUE_CAMERA_MODEL: u16 = 50708;
const TAG_BLACK_LEVEL: u16 = 50714;
const TAG_WHITE_LEVEL: u16 = 50717;
const TAG_COLOR_MATRIX1: u16 = 50721;
const TAG_CALIBRATION_ILLUMINANT1: u16 = 50727;
const TAG_AS_SHOT_NEUTRAL: u16 = 50728;

/// One IFD entry under construction.
struct Entry {
    tag: u16,
    field_type: u16,
    count: u32,
    /// Inline 4-byte value field, or the bytes to place in the overflow area.
    payload: Vec<u8>,
    /// Size of one element, used to decide inline vs overflow.
    element_size: usize,
}

impl Entry {
    fn inline(&self) -> bool {
        (self.count as usize) * self.element_size <= 4
    }

    /// The 4-byte value field, left-justified as TIFF requires for little-endian files.
    fn value_field(&self) -> [u8; 4] {
        let mut out = [0u8; 4];
        let n = ((self.count as usize) * self.element_size).min(4);
        out[..n].copy_from_slice(&self.payload[..n]);
        out
    }
}

fn u16le(v: u16) -> [u8; 2] {
    v.to_le_bytes()
}

fn u32le(v: u32) -> [u8; 4] {
    v.to_le_bytes()
}

fn short(tag: u16, values: &[u16]) -> Entry {
    let mut payload = Vec::with_capacity(values.len() * 2);
    for v in values {
        payload.extend_from_slice(&u16le(*v));
    }
    Entry {
        tag,
        field_type: TYPE_SHORT,
        count: values.len() as u32,
        payload,
        element_size: 2,
    }
}

fn long(tag: u16, value: u32) -> Entry {
    Entry {
        tag,
        field_type: TYPE_LONG,
        count: 1,
        payload: u32le(value).to_vec(),
        element_size: 4,
    }
}

fn byte(tag: u16, values: &[u8]) -> Entry {
    Entry {
        tag,
        field_type: TYPE_BYTE,
        count: values.len() as u32,
        payload: values.to_vec(),
        element_size: 1,
    }
}

fn ascii(tag: u16, s: &str) -> Entry {
    let mut payload = s.as_bytes().to_vec();
    payload.push(0); // TIFF ASCII fields are NUL-terminated and the count includes it.
    Entry {
        tag,
        field_type: TYPE_ASCII,
        count: payload.len() as u32,
        payload,
        element_size: 1,
    }
}

fn rational(tag: u16, pairs: &[(u32, u32)]) -> Entry {
    let mut payload = Vec::with_capacity(pairs.len() * 8);
    for (n, d) in pairs {
        payload.extend_from_slice(&u32le(*n));
        payload.extend_from_slice(&u32le(*d));
    }
    Entry {
        tag,
        field_type: TYPE_RATIONAL,
        count: pairs.len() as u32,
        payload,
        element_size: 8,
    }
}

fn srational(tag: u16, values: &[f64], denominator: i32) -> Entry {
    let mut payload = Vec::with_capacity(values.len() * 8);
    for v in values {
        let numerator = (v * f64::from(denominator)).round() as i32;
        payload.extend_from_slice(&numerator.to_le_bytes());
        payload.extend_from_slice(&denominator.to_le_bytes());
    }
    Entry {
        tag,
        field_type: TYPE_SRATIONAL,
        count: values.len() as u32,
        payload,
        element_size: 8,
    }
}

/// Build a complete DNG file in memory.
///
/// Returns the file bytes, or a description of why the spec was rejected. The output is a
/// single-IFD, single-strip, uncompressed DNG 1.4 — the simplest container LibRaw accepts
/// as a real RAW file.
pub fn build_dng(spec: &FixtureSpec) -> Result<Vec<u8>, String> {
    spec.validate()?;

    let mosaic = build_mosaic(spec);
    let strip_bytes = (spec.width * spec.height * 2) as u32;

    // Make, Model and UniqueCameraModel are deliberately the same synthetic name. LibRaw
    // identifies a DNG by UniqueCameraModel, and having all three agree keeps the
    // metadata the tests assert on unambiguous.
    let mut entries: Vec<Entry> = vec![
        long(TAG_NEW_SUBFILE_TYPE, 0), // full-resolution image
        long(TAG_IMAGE_WIDTH, spec.width as u32),
        long(TAG_IMAGE_LENGTH, spec.height as u32),
        short(TAG_BITS_PER_SAMPLE, &[16]),
        short(TAG_COMPRESSION, &[1]), // uncompressed
        short(TAG_PHOTOMETRIC, &[32803]), // Color Filter Array
        ascii(TAG_MAKE, &spec.camera_model),
        ascii(TAG_MODEL, &spec.camera_model),
        long(TAG_STRIP_OFFSETS, 0), // patched once the layout is known
        short(TAG_SAMPLES_PER_PIXEL, &[1]),
        long(TAG_ROWS_PER_STRIP, spec.height as u32),
        long(TAG_STRIP_BYTE_COUNTS, strip_bytes),
        rational(TAG_X_RESOLUTION, &[(72, 1)]),
        rational(TAG_Y_RESOLUTION, &[(72, 1)]),
        short(TAG_PLANAR_CONFIG, &[1]),
        short(TAG_RESOLUTION_UNIT, &[2]), // inches
        ascii(TAG_SOFTWARE, "latent-dng-fixture"),
        short(TAG_CFA_REPEAT_PATTERN_DIM, &[2, 2]),
        byte(TAG_CFA_PATTERN, &spec.cfa.pattern_bytes()),
        byte(TAG_DNG_VERSION, &[1, 4, 0, 0]),
        byte(TAG_DNG_BACKWARD_VERSION, &[1, 4, 0, 0]),
        ascii(TAG_UNIQUE_CAMERA_MODEL, &spec.camera_model),
        // BlackLevel as RATIONAL so a sub-integer level would also be expressible;
        // LibRaw reads either form.
        rational(TAG_BLACK_LEVEL, &[(spec.black_level, 1)]),
        long(TAG_WHITE_LEVEL, spec.white_level),
        srational(
            TAG_COLOR_MATRIX1,
            &[
                spec.color_matrix1[0][0],
                spec.color_matrix1[0][1],
                spec.color_matrix1[0][2],
                spec.color_matrix1[1][0],
                spec.color_matrix1[1][1],
                spec.color_matrix1[1][2],
                spec.color_matrix1[2][0],
                spec.color_matrix1[2][1],
                spec.color_matrix1[2][2],
            ],
            100_000,
        ),
        short(TAG_CALIBRATION_ILLUMINANT1, &[spec.calibration_illuminant]),
        rational(
            TAG_AS_SHOT_NEUTRAL,
            &[
                ((spec.as_shot_neutral[0] * 100_000.0).round() as u32, 100_000),
                ((spec.as_shot_neutral[1] * 100_000.0).round() as u32, 100_000),
                ((spec.as_shot_neutral[2] * 100_000.0).round() as u32, 100_000),
            ],
        ),
    ];

    // TIFF requires IFD entries sorted by tag. LibRaw tolerates an unsorted IFD, other
    // readers do not, and a fixture only LibRaw can read would be a weak fixture.
    entries.sort_by_key(|e| e.tag);

    const HEADER_SIZE: usize = 8;
    let ifd_size = 2 + entries.len() * 12 + 4;
    let mut next_free = HEADER_SIZE + ifd_size;
    // Align the overflow area so RATIONAL/SRATIONAL values stay 4-byte aligned.
    while next_free % 4 != 0 {
        next_free += 1;
    }

    let mut overflow: Vec<u8> = Vec::new();
    let mut rendered: Vec<[u8; 12]> = Vec::with_capacity(entries.len());

    for e in &entries {
        let mut bytes = [0u8; 12];
        bytes[0..2].copy_from_slice(&u16le(e.tag));
        bytes[2..4].copy_from_slice(&u16le(e.field_type));
        bytes[4..8].copy_from_slice(&e.count.to_le_bytes());
        if e.inline() {
            bytes[8..12].copy_from_slice(&e.value_field());
        } else {
            bytes[8..12].copy_from_slice(&u32le(next_free as u32));
            overflow.extend_from_slice(&e.payload);
            next_free += e.payload.len();
            while next_free % 2 != 0 {
                overflow.push(0);
                next_free += 1;
            }
        }
        rendered.push(bytes);
    }

    // Pixel data goes last, 2-byte aligned, because it is 16-bit samples.
    while next_free % 2 != 0 {
        overflow.push(0);
        next_free += 1;
    }
    let strip_offset = next_free as u32;
    overflow.extend_from_slice(&mosaic);
    next_free += mosaic.len();

    for (e, bytes) in entries.iter().zip(rendered.iter_mut()) {
        if e.tag == TAG_STRIP_OFFSETS {
            bytes[8..12].copy_from_slice(&u32le(strip_offset));
        }
    }

    let overflow_start = next_free - overflow.len();
    let mut out = Vec::with_capacity(next_free);
    out.extend_from_slice(b"II"); // little-endian
    out.extend_from_slice(&u16le(42)); // TIFF magic
    out.extend_from_slice(&u32le(HEADER_SIZE as u32)); // offset of IFD0
    out.extend_from_slice(&u16le(entries.len() as u16));
    for b in &rendered {
        out.extend_from_slice(b);
    }
    out.extend_from_slice(&u32le(0)); // no next IFD
    while out.len() < overflow_start {
        out.push(0);
    }
    out.extend_from_slice(&overflow);

    assert_eq!(
        out.len(),
        next_free,
        "layout arithmetic drifted: built {} bytes, expected {next_free}",
        out.len()
    );
    Ok(out)
}

/// Rasterise the fixture's intended RGB into a single-channel Bayer mosaic.
///
/// Each mosaic sample takes the value of whichever colour channel the CFA records at that
/// position. That is exactly what a sensor does, and it is why a decoder that misreads the
/// CFA pattern produces visibly wrong colours rather than a merely shifted image.
fn build_mosaic(spec: &FixtureSpec) -> Vec<u8> {
    let max_code = spec.max_code();
    let floor = spec.black_level.min(u32::from(max_code)) as u16;
    let mut out = Vec::with_capacity(spec.width * spec.height * 2);
    for y in 0..spec.height {
        for x in 0..spec.width {
            let rgb = spec.pattern.rgb_at(x, y, spec.width, spec.height);
            let value = match spec.cfa.channel_at(x, y) {
                Channel::Red => rgb[0],
                Channel::Green => rgb[1],
                Channel::Blue => rgb[2],
            }
            .clamp(floor, max_code);
            out.extend_from_slice(&value.to_le_bytes());
        }
    }
    out
}

/// Write a fixture DNG to `path`, creating parent directories if needed.
///
/// Returns the number of bytes written. This is the only place in the fixture crate that
/// touches the file system, and it only ever writes to a path the caller supplies — tests
/// write into their own temp directories, never next to an original.
pub fn write_dng(path: &Path, spec: &FixtureSpec) -> io::Result<usize> {
    let bytes = build_dng(spec).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    fs::write(path, &bytes)?;
    Ok(bytes.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeSet, HashSet};

    fn read_u16(b: &[u8], at: usize) -> u16 {
        u16::from_le_bytes([b[at], b[at + 1]])
    }
    fn read_u32(b: &[u8], at: usize) -> u32 {
        u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
    }

    type IfdEntry = (u16, u16, u32, u32, Vec<u8>);

    /// Minimal TIFF IFD walker, so these tests check the file against the format rather
    /// than trusting the writer that produced it.
    fn entries_of(bytes: &[u8]) -> Vec<IfdEntry> {
        assert_eq!(&bytes[0..2], b"II", "fixture must be little-endian TIFF");
        assert_eq!(read_u16(bytes, 2), 42, "not a TIFF magic number");
        let ifd = read_u32(bytes, 4) as usize;
        let n = read_u16(bytes, ifd) as usize;
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let e = ifd + 2 + i * 12;
            let tag = read_u16(bytes, e);
            let ty = read_u16(bytes, e + 2);
            let count = read_u32(bytes, e + 4);
            let value_field = read_u32(bytes, e + 8);
            let elem = match ty {
                TYPE_BYTE | TYPE_ASCII => 1,
                TYPE_SHORT => 2,
                TYPE_LONG => 4,
                TYPE_RATIONAL | TYPE_SRATIONAL => 8,
                other => panic!("unexpected TIFF field type {other} for tag {tag}"),
            };
            let total = count as usize * elem;
            let payload = if total <= 4 {
                bytes[e + 8..e + 12].to_vec()
            } else {
                let off = value_field as usize;
                assert!(
                    off + total <= bytes.len(),
                    "tag {tag} points at {off}..{} outside a {}-byte file",
                    off + total,
                    bytes.len()
                );
                bytes[off..off + total].to_vec()
            };
            out.push((tag, ty, count, value_field, payload));
        }
        out
    }

    fn get<'a>(list: &'a [IfdEntry], tag: u16) -> &'a IfdEntry {
        list.iter()
            .find(|e| e.0 == tag)
            .unwrap_or_else(|| panic!("tag {tag} missing from the fixture"))
    }

    fn strip(bytes: &[u8]) -> (usize, usize) {
        let list = entries_of(bytes);
        (
            get(&list, TAG_STRIP_OFFSETS).3 as usize,
            get(&list, TAG_STRIP_BYTE_COUNTS).3 as usize,
        )
    }

    #[test]
    fn every_required_dng_tag_is_present_sorted_and_unique() {
        let bytes = build_dng(&FixtureSpec::default()).unwrap();
        let list = entries_of(&bytes);
        let required = [
            TAG_NEW_SUBFILE_TYPE,
            TAG_IMAGE_WIDTH,
            TAG_IMAGE_LENGTH,
            TAG_BITS_PER_SAMPLE,
            TAG_COMPRESSION,
            TAG_PHOTOMETRIC,
            TAG_MAKE,
            TAG_MODEL,
            TAG_STRIP_OFFSETS,
            TAG_SAMPLES_PER_PIXEL,
            TAG_ROWS_PER_STRIP,
            TAG_STRIP_BYTE_COUNTS,
            TAG_PLANAR_CONFIG,
            TAG_CFA_REPEAT_PATTERN_DIM,
            TAG_CFA_PATTERN,
            TAG_DNG_VERSION,
            TAG_DNG_BACKWARD_VERSION,
            TAG_UNIQUE_CAMERA_MODEL,
            TAG_BLACK_LEVEL,
            TAG_WHITE_LEVEL,
            TAG_COLOR_MATRIX1,
            TAG_CALIBRATION_ILLUMINANT1,
            TAG_AS_SHOT_NEUTRAL,
        ];
        for tag in required {
            assert!(list.iter().any(|e| e.0 == tag), "required tag {tag} is missing");
        }
        let tags: Vec<u16> = list.iter().map(|e| e.0).collect();
        let mut sorted = tags.clone();
        sorted.sort_unstable();
        assert_eq!(tags, sorted, "IFD entries must be sorted by tag");
        assert_eq!(
            tags.iter().collect::<HashSet<_>>().len(),
            tags.len(),
            "IFD contains duplicate tags"
        );
    }

    #[test]
    fn dng_version_is_1_4_and_photometric_is_cfa() {
        let bytes = build_dng(&FixtureSpec::default()).unwrap();
        let list = entries_of(&bytes);
        let v = &get(&list, TAG_DNG_VERSION).4;
        assert_eq!(&v[..4], &[1, 4, 0, 0]);
        let photo = get(&list, TAG_PHOTOMETRIC);
        assert_eq!(photo.1, TYPE_SHORT);
        assert_eq!(read_u16(&photo.4, 0), 32803, "must be CFA, not RGB");
        assert_eq!(get(&list, TAG_SAMPLES_PER_PIXEL).4[0], 1);
        assert_eq!(read_u16(&get(&list, TAG_BITS_PER_SAMPLE).4, 0), 16);
        assert_eq!(read_u16(&get(&list, TAG_COMPRESSION).4, 0), 1, "must be uncompressed");
    }

    #[test]
    fn strip_offset_points_at_real_pixel_data_of_the_declared_size() {
        let spec = FixtureSpec {
            width: 32,
            height: 16,
            ..Default::default()
        };
        let bytes = build_dng(&spec).unwrap();
        let (offset, count) = strip(&bytes);
        assert_eq!(count, 32 * 16 * 2);
        assert!(
            offset + count <= bytes.len(),
            "strip {offset}..{} runs past the end of a {}-byte file",
            offset + count,
            bytes.len()
        );
        assert_eq!(
            bytes.len(),
            offset + count,
            "pixel data should be the last thing in the file"
        );
        assert_eq!(offset % 2, 0, "16-bit samples must be 2-byte aligned");
    }

    #[test]
    fn the_mosaic_records_the_channel_the_cfa_says_it_should() {
        let max = 16383u16;
        let spec = FixtureSpec {
            width: 16,
            height: 16,
            cfa: Cfa::Grbg,
            pattern: Pattern::PrimaryPatches { max },
            white_level: u32::from(max),
            ..Default::default()
        };
        let bytes = build_dng(&spec).unwrap();
        let (offset, _) = strip(&bytes);

        let sample = |x: usize, y: usize| -> u16 {
            let at = offset + (y * spec.width + x) * 2;
            u16::from_le_bytes([bytes[at], bytes[at + 1]])
        };

        // Left third is pure red. GRBG puts G at (0,0), R at (1,0), B at (0,1), G at (1,1).
        assert_eq!(sample(1, 0), max, "(1,0) is a red site in a red patch");
        assert_eq!(sample(0, 0), 0, "(0,0) is a green site in a red patch");
        assert_eq!(sample(0, 1), 0, "(0,1) is a blue site in a red patch");

        // Middle third is pure green, and GRBG has two green sites per 2x2 repeat.
        let gx = spec.width / 3 + 1;
        assert_eq!(sample(gx, 0), max, "({gx},0) is a green site in a green patch");
        assert_eq!(sample(gx + 1, 1), max, "green site on the other diagonal");
        assert_eq!(sample(gx + 1, 0), 0, "({gx},0) red site in a green patch");

        // Right third is pure blue.
        let bx = spec.width - 2;
        assert_eq!(sample(bx, 1), max, "({bx},1) is a blue site in a blue patch");
        assert_eq!(sample(bx + 1, 0), 0, "({bx},0) is a red site in a blue patch");
    }

    #[test]
    fn all_four_cfa_layouts_are_distinguishable() {
        let mut seen = HashSet::new();
        for cfa in [Cfa::Grbg, Cfa::Rggb, Cfa::Gbrg, Cfa::Bggr] {
            let bytes = build_dng(&FixtureSpec {
                cfa,
                ..Default::default()
            })
            .unwrap();
            let list = entries_of(&bytes);
            let p = &get(&list, TAG_CFA_PATTERN).4;
            seen.insert([p[0], p[1], p[2], p[3]]);
            // Every Bayer layout has exactly two green sites in its 2x2 repeat.
            let greens = p.iter().filter(|&&c| c == 1).count();
            assert_eq!(greens, 2, "{cfa:?} has {greens} green sites, expected 2");
            let pattern_dim = get(&list, TAG_CFA_REPEAT_PATTERN_DIM);
            assert_eq!(read_u16(&pattern_dim.4, 0), 2);
            assert_eq!(read_u16(&pattern_dim.4, 2), 2);
        }
        assert_eq!(seen.len(), 4, "CFA layouts collapsed onto each other");
    }

    #[test]
    fn black_and_white_levels_are_written_as_declared() {
        let spec = FixtureSpec {
            black_level: 512,
            white_level: 4095,
            raw_bits: 12,
            ..Default::default()
        };
        let bytes = build_dng(&spec).unwrap();
        let list = entries_of(&bytes);
        let black = get(&list, TAG_BLACK_LEVEL);
        assert_eq!(black.1, TYPE_RATIONAL);
        assert_eq!(read_u32(&black.4, 0), 512);
        assert_eq!(read_u32(&black.4, 4), 1);
        assert_eq!(get(&list, TAG_WHITE_LEVEL).3, 4095);
    }

    #[test]
    fn values_are_clamped_to_the_declared_range() {
        // A pattern asking for more than the sensor can hold must not produce codes above
        // WhiteLevel, or the fixture would exercise a clipping path a real sensor never
        // produces.
        let spec = FixtureSpec {
            width: 16,
            height: 16,
            black_level: 64,
            white_level: 4095,
            pattern: Pattern::Flat([60000, 60000, 60000]),
            ..Default::default()
        };
        let bytes = build_dng(&spec).unwrap();
        let (offset, count) = strip(&bytes);
        for i in 0..(count / 2) {
            let at = offset + i * 2;
            let v = u16::from_le_bytes([bytes[at], bytes[at + 1]]);
            assert!(v <= 4095, "sample {i} is {v}, above the declared white level");
            assert!(v >= 64, "sample {i} is {v}, below the declared black level");
        }
    }

    #[test]
    fn the_neutral_ramp_is_actually_a_ramp() {
        let spec = FixtureSpec {
            width: 64,
            height: 8,
            pattern: Pattern::NeutralRamp { bands: 8, max: 8192 },
            white_level: 16383,
            ..Default::default()
        };
        let mut levels = BTreeSet::new();
        for x in 0..spec.width {
            let [r, g, b] = spec.pattern.rgb_at(x, 0, spec.width, spec.height);
            assert_eq!(r, g, "ramp must be neutral");
            assert_eq!(g, b, "ramp must be neutral");
            levels.insert(r);
        }
        assert_eq!(levels.len(), 8, "expected 8 distinct ramp levels");
        assert_eq!(*levels.iter().next().unwrap(), 0);
        assert_eq!(*levels.iter().next_back().unwrap(), 8192);

        // And the mosaic carries those levels at the green sites, unaltered.
        let bytes = build_dng(&spec).unwrap();
        let (offset, _) = strip(&bytes);
        let sample = |x: usize, y: usize| -> u16 {
            let at = offset + (y * spec.width + x) * 2;
            u16::from_le_bytes([bytes[at], bytes[at + 1]])
        };
        for band in 0..8 {
            let x = band * 8 + 1; // a red site under GRBG
            let expected = (8192u32 * band as u32 / 7) as u16;
            assert_eq!(sample(x, 0), expected, "band {band} at x={x}");
        }
    }

    #[test]
    fn the_hue_sweep_covers_the_wheel_and_stays_in_range() {
        let spec = FixtureSpec {
            width: 64,
            height: 32,
            white_level: 16383,
            pattern: Pattern::HueSweep { max: 14000 },
            ..Default::default()
        };
        let mut hues = std::collections::BTreeSet::new();
        for x in 0..spec.width {
            let [r, g, b] = spec.pattern.rgb_at(x, 0, spec.width, spec.height);
            assert!(r <= 14000 && g <= 14000 && b <= 14000, "sweep exceeded its max");
            let max = r.max(g).max(b) as f64;
            let min = r.min(g).min(b) as f64;
            if max > 0.0 {
                // Coarse hue bucket: enough to prove the sweep moves around the wheel.
                let chroma = max - min;
                let hue = if chroma == 0.0 {
                    0.0
                } else if max == r as f64 {
                    60.0 * (((g as f64 - b as f64) / chroma) % 6.0)
                } else if max == g as f64 {
                    60.0 * (((b as f64 - r as f64) / chroma) + 2.0)
                } else {
                    60.0 * (((r as f64 - g as f64) / chroma) + 4.0)
                };
                hues.insert(((hue + 360.0) % 360.0) as u32 / 30);
            }
        }
        assert!(
            hues.len() >= 8,
            "the sweep only covered {} of 12 hue buckets",
            hues.len()
        );
        // Value must fall towards the bottom of the frame.
        let top = spec.pattern.rgb_at(0, 0, spec.width, spec.height);
        let bottom = spec.pattern.rgb_at(0, spec.height - 1, spec.width, spec.height);
        assert!(top[0] > bottom[0], "the vertical ramp did not darken");
    }

    #[test]
    fn hsv_conversion_matches_its_definition_at_the_primaries() {
        assert_eq!(hsv_to_rgb(0.0, 1.0, 1000.0), [1000, 0, 0]);
        assert_eq!(hsv_to_rgb(120.0, 1.0, 1000.0), [0, 1000, 0]);
        assert_eq!(hsv_to_rgb(240.0, 1.0, 1000.0), [0, 0, 1000]);
        assert_eq!(hsv_to_rgb(0.0, 0.0, 500.0), [500, 500, 500], "zero saturation is grey");
        // Hue wraps rather than panicking or going negative.
        assert_eq!(hsv_to_rgb(360.0, 1.0, 1000.0), hsv_to_rgb(0.0, 1.0, 1000.0));
        assert_eq!(hsv_to_rgb(-120.0, 1.0, 1000.0), hsv_to_rgb(240.0, 1.0, 1000.0));
    }

    #[test]
    fn invalid_specs_are_rejected_with_a_reason() {
        let odd = FixtureSpec {
            width: 33,
            ..Default::default()
        };
        assert!(build_dng(&odd).unwrap_err().contains("even"));

        let tiny = FixtureSpec {
            width: 4,
            height: 4,
            ..Default::default()
        };
        assert!(build_dng(&tiny).unwrap_err().contains("smaller than 8x8"));

        let inverted = FixtureSpec {
            black_level: 1000,
            white_level: 500,
            ..Default::default()
        };
        assert!(build_dng(&inverted).unwrap_err().contains("must exceed"));

        let toobig = FixtureSpec {
            white_level: 70000,
            ..Default::default()
        };
        assert!(build_dng(&toobig).unwrap_err().contains("16-bit"));

        let bits = FixtureSpec {
            raw_bits: 20,
            ..Default::default()
        };
        assert!(build_dng(&bits).unwrap_err().contains("raw_bits"));
    }

    #[test]
    fn building_is_byte_for_byte_deterministic() {
        let spec = FixtureSpec {
            pattern: Pattern::Checkerboard {
                period: 4,
                on: 12000,
                off: 900,
            },
            ..Default::default()
        };
        assert_eq!(build_dng(&spec).unwrap(), build_dng(&spec).unwrap());
    }

    #[test]
    fn a_non_identity_colour_matrix_survives_the_round_trip() {
        let spec = FixtureSpec {
            color_matrix1: [
                [1.5, -0.3, -0.2],
                [-0.1, 1.2, -0.1],
                [0.0, -0.4, 1.4],
            ],
            as_shot_neutral: [0.9, 1.0, 1.1],
            ..Default::default()
        };
        let bytes = build_dng(&spec).unwrap();
        let list = entries_of(&bytes);
        let cm = get(&list, TAG_COLOR_MATRIX1);
        assert_eq!(cm.1, TYPE_SRATIONAL);
        assert_eq!(cm.2, 9);
        let flat = [
            spec.color_matrix1[0][0],
            spec.color_matrix1[0][1],
            spec.color_matrix1[0][2],
            spec.color_matrix1[1][0],
            spec.color_matrix1[1][1],
            spec.color_matrix1[1][2],
            spec.color_matrix1[2][0],
            spec.color_matrix1[2][1],
            spec.color_matrix1[2][2],
        ];
        for i in 0..9 {
            let num = i32::from_le_bytes(cm.4[i * 8..i * 8 + 4].try_into().unwrap());
            let den = i32::from_le_bytes(cm.4[i * 8 + 4..i * 8 + 8].try_into().unwrap());
            assert!(
                (f64::from(num) / f64::from(den) - flat[i]).abs() < 1e-5,
                "matrix element {i} round-tripped to {num}/{den}"
            );
        }
        let asn = get(&list, TAG_AS_SHOT_NEUTRAL);
        assert_eq!(asn.1, TYPE_RATIONAL);
        assert_eq!(asn.2, 3);
        // Three RATIONALs, each 8 bytes: numerator then denominator.
        assert_eq!(read_u32(&asn.4, 0), 90_000);
        assert_eq!(read_u32(&asn.4, 4), 100_000);
        assert_eq!(read_u32(&asn.4, 8), 100_000);
        assert_eq!(read_u32(&asn.4, 16), 110_000);
        assert_eq!(read_u32(&asn.4, 20), 100_000);
    }

    #[test]
    fn camera_model_is_written_to_all_three_identity_tags() {
        let bytes = build_dng(&FixtureSpec::default()).unwrap();
        let list = entries_of(&bytes);
        let as_text = |tag: u16| {
            let e = get(&list, tag);
            assert_eq!(e.1, TYPE_ASCII);
            let s = &e.4[..(e.2 as usize) - 1];
            String::from_utf8(s.to_vec()).unwrap()
        };
        let expected = FixtureSpec::default().camera_model;
        assert_eq!(as_text(TAG_MAKE), expected);
        assert_eq!(as_text(TAG_MODEL), expected);
        assert_eq!(as_text(TAG_UNIQUE_CAMERA_MODEL), expected);
        assert_eq!(as_text(TAG_SOFTWARE), "latent-dng-fixture");
    }

    #[test]
    fn writing_creates_parent_directories() {
        let dir = std::env::temp_dir().join(format!("latent-fixture-test-{}", std::process::id()));
        let path = dir.join("nested").join("fixture.dng");
        let n = write_dng(&path, &FixtureSpec::default()).unwrap();
        assert!(n > 0);
        let on_disk = std::fs::read(&path).unwrap();
        assert_eq!(on_disk.len(), n);
        assert_eq!(&on_disk[0..2], b"II");
        std::fs::remove_dir_all(&dir).ok();
    }
}
