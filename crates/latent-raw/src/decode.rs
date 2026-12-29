//! Decode options, decoded pixel data and embedded-preview types.

use latent_core::error::{Error, Result};
use latent_core::meta::PreviewKind;

use crate::ffi;

/// Which colour space the decoder should hand back.
///
/// Phase 1 uses [`OutputSpace::ProPhotoLinear`] for everything: it is the widest standard
/// RGB space LibRaw's processing path can emit, and emitting it *linearly* means no
/// decoder-side tone curve sits between the sensor and Latent's own pipeline.
///
/// [`OutputSpace::XyzLinear`] exists because it gives an independent check on that
/// choice — LibRaw's own ProPhoto->XYZ and Latent's derived matrix must agree, and
/// `tests/` asserts they do. If they ever diverge, one of the two is wrong and the
/// disagreement is measurable rather than hidden in a tinted photograph.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum OutputSpace {
    /// Linear (gamma 1.0) ProPhoto RGB. ProPhoto/ROMM is a D50 space, which is why
    /// `latent_color` applies a D50->D60 chromatic adaptation on the way to ACEScg.
    #[default]
    ProPhotoLinear,
    /// Linear CIE XYZ, D65 white point.
    XyzLinear,
}

impl OutputSpace {
    fn shim_code(self) -> i32 {
        match self {
            OutputSpace::ProPhotoLinear => ffi::OUTPUT_PROPHOTO_LINEAR,
            OutputSpace::XyzLinear => ffi::OUTPUT_XYZ,
        }
    }

    /// Name used in diagnostics and in the decode report.
    pub fn label(self) -> &'static str {
        match self {
            OutputSpace::ProPhotoLinear => "linear ProPhoto RGB (D50)",
            OutputSpace::XyzLinear => "linear CIE XYZ (D65)",
        }
    }

    /// Reconstruct from the code the shim reported, so a decode can be described from the
    /// report alone without trusting the request that was made.
    pub fn from_shim_code(code: i32) -> Option<Self> {
        match code {
            ffi::OUTPUT_PROPHOTO_LINEAR => Some(OutputSpace::ProPhotoLinear),
            ffi::OUTPUT_XYZ => Some(OutputSpace::XyzLinear),
            ffi::OUTPUT_SRGB => None,
            ffi::OUTPUT_ADOBE_RGB => None,
            ffi::OUTPUT_WIDE_GAMUT => None,
            _ => None,
        }
    }
}

/// Demosaicing method, mapped onto LibRaw's `user_qual`.
///
/// Covers all built-in LibRaw Bayer demosaic algorithms (0..4, 11, 12). `Ahd` is the
/// fast general-purpose default; `Dht` and `Dcb` reduce zippering and colour moiré on
/// high-frequency detail; `Aahd` offers a sharper AHD variant.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Demosaic {
    /// Fast bilinear interpolation (`user_qual = 0`). Useful for interactive low-quality passes.
    Fast,
    /// Variable Number of Gradients (`user_qual = 1`).
    Vng,
    /// Patterned Pixel Grouping (`user_qual = 2`). Fast, sharp on edges.
    Ppg,
    /// Adaptive Homogeneity-Directed (`user_qual = 3`). Balanced default.
    #[default]
    Ahd,
    /// Directional Color Balance (`user_qual = 4`, with refinement iterations + enhance).
    Dcb,
    /// Directional Homogeneity-Directed (`user_qual = 11`). Flagship low-artifact Bayer demosaic.
    Dht,
    /// Modified AHD (`user_qual = 12`). High detail with controlled chroma artifacts.
    Aahd,
    /// Alias for the highest-quality built-in Bayer demosaic (`Dht`, `user_qual = 11`).
    Best,
}

impl Demosaic {
    /// Every distinct built-in Bayer demosaic algorithm, in benchmark order.
    pub const ALL_ALGORITHMS: [Demosaic; 7] = [
        Demosaic::Fast,
        Demosaic::Vng,
        Demosaic::Ppg,
        Demosaic::Ahd,
        Demosaic::Dcb,
        Demosaic::Dht,
        Demosaic::Aahd,
    ];

    /// LibRaw `user_qual` value.
    pub fn quality(self) -> i32 {
        match self {
            Demosaic::Fast => 0,
            Demosaic::Vng => 1,
            Demosaic::Ppg => 2,
            Demosaic::Ahd => 3,
            Demosaic::Dcb => 4,
            Demosaic::Dht | Demosaic::Best => 11,
            Demosaic::Aahd => 12,
        }
    }

    /// Short CLI/wire name.
    pub fn name(self) -> &'static str {
        match self {
            Demosaic::Fast => "fast",
            Demosaic::Vng => "vng",
            Demosaic::Ppg => "ppg",
            Demosaic::Ahd => "ahd",
            Demosaic::Dcb => "dcb",
            Demosaic::Dht => "dht",
            Demosaic::Aahd => "aahd",
            Demosaic::Best => "best",
        }
    }

    /// Parse a demosaic name (case-insensitive).
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "fast" | "bilinear" | "linear" => Some(Demosaic::Fast),
            "vng" => Some(Demosaic::Vng),
            "ppg" => Some(Demosaic::Ppg),
            "ahd" => Some(Demosaic::Ahd),
            "dcb" => Some(Demosaic::Dcb),
            "dht" => Some(Demosaic::Dht),
            "aahd" => Some(Demosaic::Aahd),
            "best" => Some(Demosaic::Best),
            _ => None,
        }
    }

    /// Name for diagnostics.
    pub fn label(self) -> &'static str {
        match self {
            Demosaic::Fast => "bilinear (fast)",
            Demosaic::Vng => "VNG",
            Demosaic::Ppg => "PPG",
            Demosaic::Ahd => "AHD",
            Demosaic::Dcb => "DCB",
            Demosaic::Dht => "DHT",
            Demosaic::Aahd => "AAHD",
            Demosaic::Best => "DHT (best)",
        }
    }
}

/// How the decoder should treat pixels at or above sensor saturation (LibRaw `-H`).
///
/// `Clip` is the conservative default (zero invented data). `Unclip`, `Blend`, and
/// `Reconstruct(3..=9)` are explicit opt-ins for recovering highlight detail when one or
/// two channels clip before the third.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum HighlightMode {
    /// Clip at the white level (`-H 0`). No invented data.
    #[default]
    Clip,
    /// Leave highlights unclipped without scaling (`-H 1`).
    Unclip,
    /// Blend clipped channels towards the unclipped ones (`-H 2`). Smooth roll-off.
    Blend,
    /// Reconstruct clipped highlights (`-H 3..=9`, clamped; `5` is balanced rebuild).
    Reconstruct(u8),
    /// Latent's own RAW-domain reconstruction ([`crate::highlight`]), run on the mosaic
    /// before demosaicing. Experimental and opt-in.
    RawReconstruct,
}

/// `highlight_mode` code reported for [`HighlightMode::RawReconstruct`]; outside LibRaw's
/// own 0..=9 range so a report cannot confuse the two.
pub const RAW_RECONSTRUCT_CODE: i32 = 100;

impl HighlightMode {
    /// LibRaw `-H` integer code.
    pub fn shim_code(self) -> i32 {
        match self {
            HighlightMode::Clip => 0,
            HighlightMode::Unclip => 1,
            HighlightMode::Blend => 2,
            HighlightMode::Reconstruct(level) => i32::from(level.clamp(3, 9)),
            HighlightMode::RawReconstruct => RAW_RECONSTRUCT_CODE,
        }
    }

    /// Parse a highlight mode name (`clip`, `unclip`, `blend`, `reconstruct`, `reconstruct:5`).
    pub fn parse(s: &str) -> Option<Self> {
        let lower = s.trim().to_ascii_lowercase();
        match lower.as_str() {
            "clip" => Some(HighlightMode::Clip),
            "unclip" => Some(HighlightMode::Unclip),
            "blend" => Some(HighlightMode::Blend),
            "raw" | "raw-reconstruct" => Some(HighlightMode::RawReconstruct),
            "reconstruct" | "rebuild" => Some(HighlightMode::Reconstruct(5)),
            _ => {
                let rest = lower
                    .strip_prefix("reconstruct:")
                    .or_else(|| lower.strip_prefix("rebuild:"))?;
                let level: u8 = rest.parse().ok()?;
                Some(HighlightMode::Reconstruct(level.clamp(3, 9)))
            }
        }
    }

    /// Name for diagnostics.
    pub fn label(self) -> &'static str {
        match self {
            HighlightMode::Clip => "clip",
            HighlightMode::Unclip => "unclip",
            HighlightMode::Blend => "blend",
            HighlightMode::Reconstruct(_) => "reconstruct",
            HighlightMode::RawReconstruct => "raw-reconstruct",
        }
    }
}

/// How LibRaw applies the camera's colour matrix (`use_camera_matrix`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum CameraMatrixMode {
    /// Disable camera matrix (`0`).
    Off,
    /// Use embedded/DNG camera matrix when present (`1`, default).
    #[default]
    Embedded,
    /// Always use the camera matrix, even when an embedded profile exists (`3`).
    Force,
}

impl CameraMatrixMode {
    fn shim_code(self) -> i32 {
        match self {
            CameraMatrixMode::Off => 0,
            CameraMatrixMode::Embedded => 1,
            CameraMatrixMode::Force => 3,
        }
    }
}

/// Parameters for one decode.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DecodeOptions {
    /// Colour space to emit.
    pub output_space: OutputSpace,
    /// Demosaicing method.
    pub demosaic: Demosaic,
    /// Decode at half resolution. Halves each dimension, so roughly a quarter of the
    /// work and memory; intended for previews, never for export.
    pub half_size: bool,
    /// Highlight handling.
    pub highlight: HighlightMode,
    /// Apply the white balance recorded in the file. Off means "camera native, unbalanced".
    pub use_camera_wb: bool,
    /// Disable the decoder's automatic brightening.
    ///
    /// Must stay on for a deterministic pipeline: with auto-bright the output depends on
    /// the image histogram, so the same file would render differently after an unrelated
    /// edit and cached results would not be reproducible. Latent applies its own
    /// reported exposure normalisation instead.
    pub no_auto_bright: bool,
    /// Keep the two green channels separate instead of interpolating them together.
    pub four_color_rgb: bool,
    /// Orientation override. `None` honours the file's own EXIF orientation.
    pub flip: Option<u32>,
    /// Brightness multiplier passed to the decoder. 1.0 leaves the data untouched.
    pub bright: f32,
    /// DCB refinement passes (0..=10, used when `demosaic == Demosaic::Dcb`).
    pub dcb_iterations: u8,
    /// Enable DCB colour-enhancement pass (used when `demosaic == Demosaic::Dcb`).
    pub dcb_enhance: bool,
    /// Equalise Bayer G1/G2 channels to suppress maze artifacts on mismatched green channels.
    pub green_matching: bool,
    /// Camera colour-matrix handling.
    pub camera_matrix: CameraMatrixMode,
}

impl Default for DecodeOptions {
    fn default() -> Self {
        DecodeOptions {
            output_space: OutputSpace::default(),
            demosaic: Demosaic::default(),
            half_size: false,
            highlight: HighlightMode::default(),
            use_camera_wb: true,
            no_auto_bright: true,
            four_color_rgb: false,
            flip: None,
            bright: 1.0,
            dcb_iterations: 2,
            dcb_enhance: true,
            green_matching: false,
            camera_matrix: CameraMatrixMode::default(),
        }
    }
}

impl DecodeOptions {
    /// Options for a fast, low-quality preview decode.
    pub fn preview() -> Self {
        DecodeOptions {
            demosaic: Demosaic::Fast,
            half_size: true,
            ..Default::default()
        }
    }

    /// Options for the highest-quality full-size decode Latent currently offers.
    pub fn full_quality() -> Self {
        DecodeOptions {
            demosaic: Demosaic::Ahd,
            half_size: false,
            ..Default::default()
        }
    }

    pub(crate) fn apply_to(self, out: &mut ffi::RawOptionsC) {
        out.output_space = self.output_space.shim_code();
        out.demosaic_quality = self.demosaic.quality();
        out.half_size = i32::from(self.half_size);
        out.highlight_mode = self.highlight.shim_code();
        out.use_camera_wb = i32::from(self.use_camera_wb);
        out.no_auto_bright = i32::from(self.no_auto_bright);
        out.four_color_rgb = i32::from(self.four_color_rgb);
        out.user_flip = self.flip.map_or(-1, |f| f as i32);
        out.bright = self.bright;
        out.dcb_iterations = i32::from(self.dcb_iterations.min(10));
        out.dcb_enhance = i32::from(self.dcb_enhance);
        out.green_matching = i32::from(self.green_matching);
        out.use_camera_matrix = self.camera_matrix.shim_code();
        out.camera_profile_path = std::ptr::null();
    }
}

/// What the decoder actually did, as reported back by LibRaw rather than assumed from the
/// request. Recorded with every render so an image can be explained after the fact.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DecodeReport {
    /// Colour space code the decoder reported.
    pub output_space: i32,
    /// `user_qual` the decoder reported.
    pub demosaic_quality: i32,
    /// Whether a half-size decode was produced.
    pub half_size: bool,
    /// Bits per sample in the returned data.
    pub bits: u32,
    /// Colour channels in the returned data.
    pub colors: u32,
    /// Whether the decoder applied a camera matrix.
    pub used_camera_matrix: bool,
    /// Whether the decoder applied the recorded white balance.
    pub used_camera_wb: bool,
    /// Whether automatic brightening was disabled.
    pub auto_bright_disabled: bool,
    /// Highlight mode (`-H`) actually applied by the decoder.
    pub highlight_mode: i32,
    /// Multiplier that returns decoded samples to the usual scale, where 1.0 is the level
    /// the default clipping decode tops out at. 1.0 except for
    /// [`HighlightMode::RawReconstruct`], which stores samples darker to keep headroom.
    pub scene_scale: f32,
    /// Whether an external/embedded ICC camera profile was passed to LibRaw.
    pub used_camera_profile: bool,
    /// Gamma exponent applied by the decoder. 1.0 means linear.
    pub gamma_exponent: f32,
    /// Gamma slope applied by the decoder. 1.0 means linear.
    pub gamma_slope: f32,
    /// Brightness multiplier the decoder applied.
    pub bright: f32,
    /// Pixels in the returned image.
    pub pixels: u64,
    /// Bytes in the returned image.
    pub bytes: u64,
}

impl DecodeReport {
    pub(crate) fn from_c(c: &ffi::DecodeReportC) -> Self {
        DecodeReport {
            output_space: c.output_space,
            demosaic_quality: c.demosaic_quality,
            half_size: c.half_size != 0,
            bits: c.bits as u32,
            colors: c.colors as u32,
            used_camera_matrix: c.used_camera_matrix != 0,
            used_camera_wb: c.used_camera_wb != 0,
            auto_bright_disabled: c.auto_bright_disabled != 0,
            highlight_mode: c.highlight_mode,
            scene_scale: 1.0,
            used_camera_profile: c.used_camera_profile != 0,
            gamma_exponent: c.gamma_exponent,
            gamma_slope: c.gamma_slope,
            bright: c.bright,
            pixels: c.pixels,
            bytes: c.bytes,
        }
    }

    /// True when the decoder really produced linear data.
    ///
    /// This is checked rather than assumed: if a future LibRaw ignored `gamm = {1,1}`,
    /// every colour downstream would be wrong and the failure would be invisible without
    /// this assertion.
    pub fn is_linear(&self) -> bool {
        (self.gamma_exponent - 1.0).abs() < 1e-3 && (self.gamma_slope - 1.0).abs() < 1e-3
    }

    /// One-line description for logs, the UI status bar and test failures.
    pub fn summary(&self) -> String {
        format!(
            "LibRaw decode: {space} {bits}-bit x{colors}, demosaic=user_qual {q}, highlight=-H {hm}, camera matrix={cm}, camera profile={cp}, camera WB={wb}, auto-bright disabled={ab}, gamma={g}/{gs}, bright={b}, {px} pixels / {by} bytes",
            space = OutputSpace::from_shim_code(self.output_space)
                .map(|s| s.label())
                .unwrap_or("unknown colour space"),
            bits = self.bits,
            colors = self.colors,
            q = self.demosaic_quality,
            hm = self.highlight_mode,
            cm = self.used_camera_matrix,
            cp = self.used_camera_profile,
            wb = self.used_camera_wb,
            ab = self.auto_bright_disabled,
            g = self.gamma_exponent,
            gs = self.gamma_slope,
            b = self.bright,
            px = self.pixels,
            by = self.bytes,
        )
    }
}

/// A decoded, demosaiced image in the requested output space.
///
/// Interleaved, tightly packed, 16-bit per channel, `colors` channels per pixel.
#[derive(Clone, Debug)]
pub struct DecodedRaw {
    /// Image width.
    pub width: u32,
    /// Image height.
    pub height: u32,
    /// Channels per pixel (3 for the phase-1 pipeline).
    pub colors: u32,
    /// Bits per channel; always 16.
    pub bits: u32,
    /// Interleaved 16-bit samples, length `width * height * colors`.
    pub data: Vec<u16>,
    /// What the decoder reported it did.
    pub report: DecodeReport,
}

impl DecodedRaw {
    /// Number of pixels.
    pub fn pixel_count(&self) -> usize {
        (self.width as usize) * (self.height as usize)
    }

    /// One sample, for tests and diagnostics.
    pub fn sample(&self, x: u32, y: u32, channel: usize) -> Result<u16> {
        if x >= self.width || y >= self.height || channel >= self.colors as usize {
            return Err(Error::Geometry(format!(
                "sample ({x}, {y}, ch {channel}) is outside a {}x{}x{} image",
                self.width, self.height, self.colors
            )));
        }
        let i = ((y as usize) * (self.width as usize) + (x as usize)) * (self.colors as usize)
            + channel;
        Ok(self.data[i])
    }

    /// Mean of each channel, normalised to 0..1, over a stride so it stays cheap.
    ///
    /// Used by tests to check that a decode is linear (a gamma-encoded image has a much
    /// higher mean for the same data) and that the channels are balanced.
    pub fn channel_means(&self) -> [f64; 3] {
        if self.colors < 3 || self.data.is_empty() {
            return [0.0; 3];
        }
        let stride = (self.pixel_count() / 65536).max(1);
        let mut sums = [0.0f64; 3];
        let mut count = 0u64;
        for px in (0..self.pixel_count()).step_by(stride) {
            let base = px * self.colors as usize;
            if base + 2 >= self.data.len() {
                break;
            }
            for c in 0..3 {
                sums[c] += f64::from(self.data[base + c]);
            }
            count += 1;
        }
        if count == 0 {
            return [0.0; 3];
        }
        [
            sums[0] / (count as f64 * 65535.0),
            sums[1] / (count as f64 * 65535.0),
            sums[2] / (count as f64 * 65535.0),
        ]
    }

    /// Largest sample present in any channel, normalised to 0..1.
    pub fn max_normalised(&self) -> f64 {
        self.data.iter().map(|&v| f64::from(v)).fold(0.0f64, f64::max) / 65535.0
    }
}

/// What kind of payload an embedded preview holds.
///
/// LibRaw can hand back JPEG, a raw bitmap, H.265 or JPEG XL. Latent must not guess which
/// it got: the UI can only display JPEG and bitmap today, and saying "this is an H.265
/// preview we cannot show" is honest in a way that showing a black tile is not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThumbFormat {
    /// Payload type not reported.
    Unknown,
    /// JPEG.
    Jpeg,
    /// 8-bit RGB bitmap.
    Bitmap,
    /// 16-bit RGB bitmap.
    Bitmap16,
    /// Layered preview.
    Layer,
    /// Rollei preview.
    Rollei,
    /// H.265 video-frame preview.
    H265,
    /// JPEG XL preview.
    JpegXl,
}

impl ThumbFormat {
    pub(crate) fn from_shim(code: u32) -> Self {
        match code {
            1 => ThumbFormat::Jpeg,
            2 => ThumbFormat::Bitmap,
            3 => ThumbFormat::Bitmap16,
            4 => ThumbFormat::Layer,
            5 => ThumbFormat::Rollei,
            6 => ThumbFormat::H265,
            7 => ThumbFormat::JpegXl,
            _ => ThumbFormat::Unknown,
        }
    }

    /// Name for diagnostics.
    pub fn label(self) -> &'static str {
        match self {
            ThumbFormat::Unknown => "unknown",
            ThumbFormat::Jpeg => "JPEG",
            ThumbFormat::Bitmap => "8-bit bitmap",
            ThumbFormat::Bitmap16 => "16-bit bitmap",
            ThumbFormat::Layer => "layered",
            ThumbFormat::Rollei => "Rollei",
            ThumbFormat::H265 => "H.265 video frame",
            ThumbFormat::JpegXl => "JPEG XL",
        }
    }

    /// True when Latent's phase-1 UI can display this payload.
    pub fn is_displayable(self) -> bool {
        matches!(self, ThumbFormat::Jpeg)
    }
}

/// A preview embedded in the file by the camera.
///
/// **This is not a Latent render.** It is the camera's own JPEG, with the camera's own
/// white balance, tone curve and colour look already baked in. It is used to make the
/// import-time grid cheap and must always be labelled as such (spec section 6).
#[derive(Clone, Debug)]
pub struct EmbeddedPreview {
    /// The payload, as stored in the file.
    pub bytes: Vec<u8>,
    /// What the payload is.
    pub format: ThumbFormat,
    /// Preview width, as reported by the decoder.
    pub width: u32,
    /// Preview height, as reported by the decoder.
    pub height: u32,
    /// Bits per sample for bitmap payloads; meaningless for JPEG.
    pub bits: u32,
}

impl EmbeddedPreview {
    /// Always [`PreviewKind::EmbeddedCameraPreview`].
    ///
    /// Exposed as a method so the value flows through the same field as a real render's
    /// provenance and cannot be forgotten by a caller.
    pub fn kind(&self) -> PreviewKind {
        PreviewKind::EmbeddedCameraPreview
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_options_are_the_deterministic_ones() {
        let o = DecodeOptions::default();
        assert_eq!(o.output_space, OutputSpace::ProPhotoLinear);
        assert!(o.no_auto_bright, "auto-bright must be off for reproducible renders");
        assert!(o.use_camera_wb);
        assert_eq!(o.demosaic, Demosaic::Ahd);
        assert_eq!(o.bright, 1.0);
        assert_eq!(o.flip, None);
        assert!(!o.half_size);
    }

    #[test]
    fn options_round_trip_through_the_shim_struct() {
        let mut c: ffi::RawOptionsC = unsafe { std::mem::zeroed() };
        unsafe { ffi::latent_raw_options_default(&mut c) };
        let defaults = DecodeOptions::default();
        defaults.apply_to(&mut c);
        assert_eq!(c.output_space, ffi::OUTPUT_PROPHOTO_LINEAR);
        assert_eq!(c.demosaic_quality, 3);
        assert_eq!(c.no_auto_bright, 1);
        assert_eq!(c.use_camera_wb, 1);
        assert_eq!(c.user_flip, -1, "None must mean 'honour the file'");
        assert_eq!(c.bright, 1.0);

        let preview = DecodeOptions::preview();
        preview.apply_to(&mut c);
        assert_eq!(c.demosaic_quality, 0);
        assert_eq!(c.half_size, 1);

        let custom = DecodeOptions {
            flip: Some(6),
            output_space: OutputSpace::XyzLinear,
            ..Default::default()
        };
        custom.apply_to(&mut c);
        assert_eq!(c.user_flip, 6);
        assert_eq!(c.output_space, ffi::OUTPUT_XYZ);
    }

    #[test]
    fn output_space_codes_round_trip() {
        assert_eq!(
            OutputSpace::from_shim_code(ffi::OUTPUT_PROPHOTO_LINEAR),
            Some(OutputSpace::ProPhotoLinear)
        );
        assert_eq!(
            OutputSpace::from_shim_code(ffi::OUTPUT_XYZ),
            Some(OutputSpace::XyzLinear)
        );
        assert_eq!(OutputSpace::from_shim_code(999), None);
    }

    #[test]
    fn a_linear_report_is_distinguished_from_a_gamma_encoded_one() {
        let mut c: ffi::DecodeReportC = Default::default();
        c.gamma_exponent = 1.0;
        c.gamma_slope = 1.0;
        assert!(DecodeReport::from_c(&c).is_linear());

        c.gamma_exponent = 2.2;
        c.gamma_slope = 0.0;
        assert!(
            !DecodeReport::from_c(&c).is_linear(),
            "a gamma-encoded decode must not report itself as linear"
        );
    }

    #[test]
    fn thumb_formats_are_named_and_honest_about_displayability() {
        assert_eq!(ThumbFormat::from_shim(1), ThumbFormat::Jpeg);
        assert_eq!(ThumbFormat::from_shim(6), ThumbFormat::H265);
        assert_eq!(ThumbFormat::from_shim(7), ThumbFormat::JpegXl);
        assert_eq!(ThumbFormat::from_shim(42), ThumbFormat::Unknown);
        assert!(ThumbFormat::Jpeg.is_displayable());
        assert!(
            !ThumbFormat::H265.is_displayable(),
            "an H.265 preview must not be claimed as displayable in phase 1"
        );
        assert_eq!(ThumbFormat::Unknown.label(), "unknown");
    }

    #[test]
    fn sample_access_is_bounds_checked() {
        let img = DecodedRaw {
            width: 2,
            height: 2,
            colors: 3,
            bits: 16,
            data: vec![0u16; 12],
            report: DecodeReport::from_c(&Default::default()),
        };
        assert!(img.sample(0, 0, 0).is_ok());
        assert!(img.sample(1, 1, 2).is_ok());
        assert!(matches!(img.sample(2, 0, 0), Err(Error::Geometry(_))));
        assert!(matches!(img.sample(0, 0, 3), Err(Error::Geometry(_))));
    }

    #[test]
    fn channel_means_ignore_thin_images() {
        let img = DecodedRaw {
            width: 2,
            height: 2,
            colors: 1,
            bits: 16,
            data: vec![100u16; 4],
            report: DecodeReport::from_c(&Default::default()),
        };
        assert_eq!(img.channel_means(), [0.0; 3]);
    }
}
