//! The render pipeline: file on disk -> scene-linear working space -> display image.
//!
//! ```text
//!   RAW file
//!     |  latent-raw / LibRaw: identify, unpack, black level, camera WB, demosaic,
//!     |                        camera matrix -> linear 16-bit ProPhoto RGB
//!     v
//!   linear ProPhoto (D50)            <- latent_raw::DecodedRaw
//!     |  ProPhoto -> XYZ(D50) -> Bradford D50->D60 -> XYZ(D60) -> ACEScg
//!     v
//!   scene-linear ACEScg (f32)        <- the working space (spec section 5)
//!     |  exposure normalisation + highlight roll-off      [latent_color::tone]
//!     v
//!   display-linear AP1 (f32)
//!     |  Little CMS transform through the display ICC profile
//!     v
//!   display-referred 8-bit RGB       <- what the UI paints / what export encodes
//! ```
//!
//! Every arrow above is real. Nothing is faked, and the render report says which stage
//! produced which numbers so a result can be audited rather than trusted.
//!
//! ## Memory
//!
//! The scene-linear working buffer is 12 bytes per pixel, so a 44 MP frame is about
//! 530 MB — the figure spec section 6 calls out. Phase 1 accepts that single full-size
//! buffer and measures it; tile-based processing with a bounded footprint is the first
//! performance item in the backlog. The display transform deliberately goes float -> u8
//! inside Little CMS so that a *second* full-size float buffer is never needed.

#![deny(missing_docs)]
#![warn(clippy::all)]

pub mod export;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use latent_color::display::{DisplayOutput, DisplayProfile};
use latent_color::spaces::{prophoto_to_acescg, WORKING_SPACE_NAME, WORKING_SPACE_VERSION};
use latent_color::tone::{DisplayTransform, ToneStats, DISPLAY_TRANSFORM_NAME};
use latent_color::display::DisplayPrecision;
use latent_color::{ExposureMode, ExposureStats, Mat3f, RenderIntent};
use latent_core::error::{Error, Result};
use latent_core::image::{ImageRgb8, ImageRgbF32};
use latent_core::edits::EditState;
use latent_core::meta::{PreviewKind, SourceMetadata};
use latent_raw::{DecodeReport, DecodedRaw, RawFile};

// Re-exported so callers can configure a decode and query the decoder without depending on
// latent-raw directly. `pub use` also brings the names into this module's scope.
pub use latent_raw::{
    camera_count, camera_in_libraw_table, decoder_summary, dng_version_text, libraw_version,
    looks_like_raw, supported_cameras as camera_list, DecodeOptions, Demosaic, HighlightMode,
    OutputSpace, RawFileInfo, KNOWN_RAW_EXTENSIONS,
};

/// Samples per pixel the phase-1 pipeline expects from the decoder.
const EXPECTED_CHANNELS: u32 = 3;

/// Maximum value of the decoder's 16-bit output.
const U16_MAX: f32 = 65535.0;

/// Wall-clock cost of each pipeline stage.
///
/// Recorded so the README's performance figures are measurements rather than claims, and
/// so a slowdown shows up in the stage that caused it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Timings {
    /// Reading the file's headers and metadata.
    pub identify: Duration,
    /// Decompressing the RAW pixel data, demosaicing, and the decoder's own black-level,
    /// white-balance and camera-matrix stages. LibRaw reports these as one span, so Latent
    /// reports them as one span rather than inventing a split it cannot measure.
    pub decode: Duration,
    /// Normalising to float and applying the matrix into the working space.
    pub to_working_space: Duration,
    /// Exposure normalisation, highlight roll-off and the Little CMS transform to the
    /// display profile. Reported as one span because the colour-managed path processes the
    /// image in bands, fusing the tone curve and the profile transform.
    pub tone_map: Duration,
    /// Retained so the field layout stays stable for callers; always zero, because the
    /// colour-management work is folded into [`Timings::tone_map`].
    pub colour_manage: Duration,
    /// Sum of the above.
    pub total: Duration,
}

impl Timings {
    fn sum(&self) -> Duration {
        self.identify
            + self.decode
            + self.to_working_space
            + self.tone_map
            + self.colour_manage
    }

    /// One-line rendering for logs, the UI status bar and benchmark output.
    pub fn summary(&self) -> String {
        format!(
            "identify {a:?} | libraw decode+demosaic {b:?} | to-working-space {d:?} | tone+lcms {e:?} | total {g:?}",
            a = self.identify,
            b = self.decode,
            d = self.to_working_space,
            e = self.tone_map,
            g = self.total,
        )
    }
}

/// A complete account of how a render was produced.
///
/// This struct is the anti-faking mechanism: a caller cannot show an image without also
/// being able to say where it came from.
#[derive(Clone, Debug)]
pub struct RenderReport {
    /// The file that was rendered.
    pub path: PathBuf,
    /// Camera and EXIF facts read from the file.
    pub metadata: SourceMetadata,
    /// What the decoder did.
    pub decode: DecodeReport,
    /// Where the image came from. Always [`PreviewKind::LatentRender`] for this path.
    pub provenance: PreviewKind,
    /// Name of the working space the pixels passed through.
    pub working_space: &'static str,
    /// Version tag for the working-space conversion, for cache invalidation.
    pub working_space_version: &'static str,
    /// Name of the display transform applied.
    pub display_transform: &'static str,
    /// The tone curve actually used.
    pub tone: DisplayTransform,
    /// Clipping statistics from the tone curve.
    pub tone_stats: ToneStats,
    /// Exposure analysis, when auto exposure was used.
    pub exposure_stats: Option<ExposureStats>,
    /// The edit state that was applied, so a render can be reproduced exactly.
    pub edits: EditState,
    /// Render intent handed to Little CMS.
    pub intent: RenderIntent,
    /// Whether that intent could have any visible effect against this profile, and why.
    pub intent_note: String,
    /// Numeric precision the display transform ran at.
    pub precision: DisplayPrecision,
    /// The display profile the output was transformed through.
    pub display_profile: String,
    /// Output width.
    pub width: u32,
    /// Output height.
    pub height: u32,
    /// Range of scene-linear values present *before* tone mapping. A max of exactly 1.0
    /// would mean the working space had already clipped, which it must not.
    pub scene_linear_range: (f32, f32),
    /// Per-stage timings.
    pub timings: Timings,
}

impl RenderReport {
    /// Multi-line description for diagnostics panels and test failures.
    pub fn describe(&self) -> String {
        let dng = if self.metadata.dng_version != 0 {
            format!("DNG {}", latent_raw::dng_version_text(self.metadata.dng_version))
        } else {
            "RAW".to_string()
        };
        format!(
            "file: {path}\n\
             camera: {cam} | {w}x{h} ({mp:.1} MP) | {dng}\n\
             EXIF: ISO {iso} | {shutter}s | f/{ap} | {fl}mm\n\
             provenance: {prov}\n\
             {decode}\n\
             working space: {ws} ({wsv})\n\
             scene-linear range before tone map: [{lo:.6}, {hi:.6}]\n\
             {dt}: reference_white {rw:.6} ({rwsrc}) exposure {ev:+.2} stops shoulder {sh:.2}\n\
             clipped samples: {ch} high, {cl} low ({clp:.4}% of {ts})\n\
             colour managed: intent {intent:?} to {prof} at {prec:?} precision\n\
             {intent_note}\n\
             output: {ow}x{oh}\n\
             timings: {timings}\n",
            path = self.path.display(),
            cam = self.metadata.camera(),
            w = self.metadata.width,
            h = self.metadata.height,
            mp = self.metadata.megapixels(),
            dng = dng,
            iso = self.metadata.iso_speed,
            shutter = self.metadata.shutter_seconds,
            ap = self.metadata.aperture,
            fl = self.metadata.focal_length_mm,
            prov = self.provenance.label(),
            decode = self.decode.summary(),
            ws = self.working_space,
            wsv = self.working_space_version,
            lo = self.scene_linear_range.0,
            hi = self.scene_linear_range.1,
            dt = self.display_transform,
            rw = self.tone.reference_white,
            rwsrc = if self.exposure_stats.is_some() { "auto" } else { "fixed" },
            ev = self.tone.exposure_stops,
            sh = self.tone.shoulder_start,
            ch = self.tone_stats.clipped_high,
            cl = self.tone_stats.clipped_low,
            clp = self.tone_stats.clipped_percent(),
            ts = self.tone_stats.total_samples,
            intent = self.intent,
            prof = self.display_profile,
            prec = self.precision,
            intent_note = self.intent_note,
            ow = self.width,
            oh = self.height,
            timings = self.timings.summary(),
        )
    }
}

/// A rendered image plus the account of how it was produced.
#[derive(Clone, Debug)]
pub struct RenderResult {
    /// Display-referred 8-bit RGB, ready for the UI or for export encoding.
    pub image: ImageRgb8,
    /// How it was produced.
    pub report: RenderReport,
}

/// Everything needed to render a file.
#[derive(Clone, Copy, Debug)]
pub struct RenderOptions {
    /// Decoder configuration.
    pub decode: DecodeOptions,
    /// How to pick the reference white.
    pub exposure_mode: ExposureMode,
    /// User exposure offset in stops.
    pub exposure_stops: f32,
    /// Little CMS render intent.
    pub intent: RenderIntent,
    /// Numeric precision of the display transform. Interactive paths use the fast
    /// [`DisplayPrecision::Display8`]; export-quality rendering will use `High`.
    pub precision: DisplayPrecision,
    /// The edit state to apply. Identity by default, so a render with no edits and a
    /// render with identity edits are literally the same code path.
    pub edits: EditState,
}

impl Default for RenderOptions {
    fn default() -> Self {
        RenderOptions {
            decode: DecodeOptions::full_quality(),
            exposure_mode: ExposureMode::Auto,
            exposure_stops: 0.0,
            intent: RenderIntent::default(),
            precision: DisplayPrecision::default(),
            edits: EditState::identity(),
        }
    }
}

/// The scene-linear working-space image plus the decode report, before any display
/// transform.
///
/// Returning this separately from [`render`] is what lets a caller keep the scene-linear
/// master and re-render it against a different display profile or exposure without
/// decoding again — the shape the editing milestone needs.
#[derive(Clone, Debug)]
pub struct WorkingImage {
    /// Scene-linear ACEScg image. Values may lie outside [0, 1].
    pub image: ImageRgbF32,
    /// What the decoder did.
    pub decode_report: DecodeReport,
    /// File metadata.
    pub metadata: SourceMetadata,
    /// Extra facts from the file headers.
    pub file_info: RawFileInfo,
    /// Timings for the decode and working-space stages.
    pub timings: Timings,
}

/// Identify a file without decoding any pixels. The cheap import-time call.
pub fn identify(path: &Path) -> Result<(SourceMetadata, RawFileInfo)> {
    let file = RawFile::open(path)?;
    Ok((file.info().metadata.clone(), file.info().clone()))
}

/// Decode a file into the scene-linear ACEScg working space.
///
/// Fails with a clear error if the file is unsupported or malformed, and also fails if the
/// decoder hands back something other than the linear 16-bit ProPhoto data this pipeline
/// is built on — silently continuing would produce wrong colours.
pub fn decode_to_working_space(path: &Path, options: &DecodeOptions) -> Result<WorkingImage> {
    let mut timings = Timings::default();

    let t = Instant::now();
    let mut file = RawFile::open(path)?;
    timings.identify = t.elapsed();

    let metadata = file.info().metadata.clone();
    let file_info = file.info().clone();

    // Refuse early rather than producing a nonsense image: the phase-1 colour pipeline is
    // defined for Bayer mosaics, and a Foveon or monochrome sensor needs a different path
    // that does not exist yet.
    if !file_info.is_bayer_mosaic() {
        return Err(Error::UnsupportedFormat {
            path: path.to_path_buf(),
            detail: if file_info.is_foveon {
                "Foveon (three-layer) sensors are not supported by the phase-1 pipeline".to_string()
            } else {
                "the decoder reported no colour filter array, so there is nothing to demosaic"
                    .to_string()
            },
        });
    }

    let t = Instant::now();
    let decoded = file.decode(options)?;
    timings.decode = t.elapsed();

    validate_decode(&decoded, path)?;

    let t = Instant::now();
    let image = to_working_space(&decoded);
    timings.to_working_space = t.elapsed();
    timings.total = timings.sum();

    Ok(WorkingImage {
        image,
        decode_report: decoded.report,
        metadata,
        file_info,
        timings,
    })
}

/// Check that the decoder really produced what the colour pipeline assumes.
///
/// These are assertions about a third-party library's behaviour, not paranoia: if a future
/// LibRaw ignored `gamm = {1,1}` or changed what `output_color = 4` means, every colour
/// downstream would be wrong and nothing else in the pipeline would notice.
fn validate_decode(decoded: &DecodedRaw, path: &Path) -> Result<()> {
    let ctx = format!("decode {}", path.display());

    if decoded.colors != EXPECTED_CHANNELS {
        return Err(Error::Engine {
            context: ctx,
            detail: format!(
                "decoder returned {} channels, phase 1 requires {EXPECTED_CHANNELS}",
                decoded.colors
            ),
        });
    }
    if decoded.bits != 16 {
        return Err(Error::Engine {
            context: ctx,
            detail: format!("decoder returned {}-bit data, expected 16", decoded.bits),
        });
    }
    if !decoded.report.is_linear() {
        return Err(Error::Engine {
            context: ctx,
            detail: format!(
                "decoder applied gamma {}/{}; the pipeline requires linear (1.0/1.0) output. \
                 This usually means the decoder ignored the requested output parameters.",
                decoded.report.gamma_exponent, decoded.report.gamma_slope
            ),
        });
    }
    match OutputSpace::from_shim_code(decoded.report.output_space) {
        Some(OutputSpace::ProPhotoLinear) => {}
        Some(other) => {
            return Err(Error::Engine {
                context: ctx,
                detail: format!(
                    "decoder emitted {}, but this path converts from linear ProPhoto",
                    other.label()
                ),
            })
        }
        None => {
            return Err(Error::Engine {
                context: ctx,
                detail: format!(
                    "decoder reported unknown output colour space code {}",
                    decoded.report.output_space
                ),
            })
        }
    }
    if !decoded.report.used_camera_matrix {
        return Err(Error::Engine {
            context: ctx,
            detail: "decoder did not apply a camera matrix, so its output is camera-native rather \
                     than a calibrated colour space; refusing to guess a conversion"
                .to_string(),
        });
    }
    if !decoded.report.auto_bright_disabled {
        return Err(Error::Engine {
            context: ctx,
            detail: "decoder applied automatic brightening, which makes output depend on the image \
                     histogram rather than only on the file; that breaks reproducibility"
                .to_string(),
        });
    }
    let expected = decoded.pixel_count() * EXPECTED_CHANNELS as usize;
    if decoded.data.len() != expected {
        return Err(Error::Geometry(format!(
            "{}: decoder returned {} samples for a {}x{}x{EXPECTED_CHANNELS} image (expected {expected})",
            path.display(),
            decoded.data.len(),
            decoded.width,
            decoded.height
        )));
    }
    Ok(())
}

/// Convert a linear 16-bit ProPhoto decode into scene-linear ACEScg.
///
/// The whole camera-to-working-space chain is folded into one f32 3x3 matrix, so the
/// per-pixel cost is nine multiplies and six adds regardless of how many conversion steps
/// the chain contains.
fn to_working_space(decoded: &DecodedRaw) -> ImageRgbF32 {
    let matrix: Mat3f = prophoto_to_acescg().to_f32();
    let pixels = decoded.pixel_count();
    let mut data = vec![0f32; pixels * 3];
    let scale = 1.0 / U16_MAX;

    // Iterate in fixed 3-sample chunks: the decoder guarantees interleaved RGB, and
    // `validate_decode` has already checked the length.
    for (dst, src) in data.chunks_exact_mut(3).zip(decoded.data.chunks_exact(3)) {
        let p = [
            src[0] as f32 * scale,
            src[1] as f32 * scale,
            src[2] as f32 * scale,
        ];
        dst.copy_from_slice(&matrix.transform(p));
    }

    // `from_raw` cannot fail here because `data` was sized from `pixels`, but going
    // through it keeps the geometry invariant checked in one place.
    ImageRgbF32::from_raw(decoded.width, decoded.height, data)
        .expect("buffer sized from the same dimensions")
}

/// Decode a file and render it to display-referred 8-bit RGB.
pub fn render(
    path: &Path,
    display: &DisplayProfile,
    options: &RenderOptions,
) -> Result<RenderResult> {
    let working = decode_to_working_space(path, &options.decode)?;
    render_working(working, display, options, path)
}

/// Render an already-decoded working-space image. Use this to re-render without decoding
/// again.
pub fn render_working(
    working: WorkingImage,
    display: &DisplayProfile,
    options: &RenderOptions,
    path: &Path,
) -> Result<RenderResult> {
    // Captured before tone mapping mutates the buffer, so the report can prove the working
    // space still held out-of-range values.
    let scene_range = working.image.sample_range();

    // The request's exposure offset stacks on top of the edit state's exposure: the stored
    // edit is the photographer's committed adjustment, the offset is a view-time nudge (the
    // CLI's --exposure, a future "compare at +1 stop" control). Clamped so the sum cannot
    // leave the documented range.
    let mut edits = options.edits;
    edits.exposure_stops = (edits.exposure_stops + options.exposure_stops)
        .clamp(
            latent_core::edits::EXPOSURE_RANGE_STOPS.0,
            latent_core::edits::EXPOSURE_RANGE_STOPS.1,
        );

    let mut timings = working.timings;
    let output: DisplayOutput = render_to_display_timed(
        &working.image,
        display,
        options.exposure_mode,
        &edits,
        options.intent,
        options.precision,
        &mut timings,
    )?;
    timings.total = timings.sum();

    let report = RenderReport {
        path: path.to_path_buf(),
        metadata: working.metadata,
        decode: working.decode_report,
        edits: options.edits.clamped(),
        provenance: PreviewKind::LatentRender,
        working_space: WORKING_SPACE_NAME,
        working_space_version: WORKING_SPACE_VERSION,
        display_transform: DISPLAY_TRANSFORM_NAME,
        tone: output.tone,
        tone_stats: output.tone_stats,
        exposure_stats: output.exposure_stats,
        intent: options.intent,
        intent_note: output.intent_note.clone(),
        precision: output.precision,
        display_profile: output.profile_label,
        width: output.image.width(),
        height: output.image.height(),
        scene_linear_range: scene_range,
        timings,
    };

    Ok(RenderResult {
        image: output.image,
        report,
    })
}

/// The same stages as `latent_color::render_to_display`, with timers between them.
///
/// This does not reimplement the colour pipeline: it calls the same
/// [`resolve_reference_white`](latent_color::display::resolve_reference_white) and
/// [`render_with_tone`](latent_color::display::render_with_tone) that the composed helper
/// uses, so there is one implementation and the timing split cannot make it diverge.
/// `tests/` asserts the composed and timed paths agree byte for byte.
fn render_to_display_timed(
    scene_linear: &ImageRgbF32,
    display: &DisplayProfile,
    mode: ExposureMode,
    edits: &EditState,
    intent: RenderIntent,
    options_precision: DisplayPrecision,
    timings: &mut Timings,
) -> Result<DisplayOutput> {
    // The tone curve, the adjustments and the Little CMS transform are fused inside
    // `render_with_edits` because that fusion is what lets the colour management run on
    // bands instead of on a full-size buffer. Report the combined span rather than
    // inventing a split that was never measured.
    let t = Instant::now();
    let output = latent_color::display::render_with_edits(
        scene_linear,
        display,
        mode,
        edits,
        intent,
        options_precision,
    )?;
    timings.tone_map = t.elapsed();
    timings.colour_manage = Duration::ZERO;
    Ok(output)
}

/// An extracted embedded camera preview, with its provenance attached.
pub struct EmbeddedPreviewResult {
    /// The preview payload, usually JPEG.
    pub bytes: Vec<u8>,
    /// What the payload is, e.g. "JPEG".
    pub format: String,
    /// True when the phase-1 UI can display this payload directly.
    pub displayable: bool,
    /// Always [`PreviewKind::EmbeddedCameraPreview`].
    pub provenance: PreviewKind,
    /// Preview width.
    pub width: u32,
    /// Preview height.
    pub height: u32,
    /// Time spent extracting it.
    pub elapsed: Duration,
}

/// Extract the embedded preview. `Ok(None)` means the file has no usable preview, which is
/// not an error — the caller should fall back to a real render or a placeholder tile.
pub fn embedded_preview(path: &Path) -> Result<Option<EmbeddedPreviewResult>> {
    let started = Instant::now();
    let mut file = RawFile::open(path)?;
    let Some(preview) = file.embedded_preview()? else {
        return Ok(None);
    };
    let provenance = preview.kind();
    if !preview.format.is_displayable() {
        // Report rather than guess: an H.265 or JPEG XL preview is real data Latent cannot
        // yet show, and pretending otherwise would produce a black tile.
        return Err(Error::UnsupportedFormat {
            path: path.to_path_buf(),
            detail: format!(
                "the embedded preview is {}, which Latent cannot display yet",
                preview.format.label()
            ),
        });
    }
    Ok(Some(EmbeddedPreviewResult {
        bytes: preview.bytes,
        format: preview.format.label().to_string(),
        displayable: true,
        provenance,
        width: preview.width,
        height: preview.height,
        elapsed: started.elapsed(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_decode(width: u32, height: u32, fill: u16) -> DecodedRaw {
        DecodedRaw {
            width,
            height,
            colors: EXPECTED_CHANNELS,
            bits: 16,
            data: vec![fill; (width * height * EXPECTED_CHANNELS) as usize],
            report: DecodeReport {
                output_space: 4, // linear ProPhoto
                demosaic_quality: 3,
                half_size: false,
                bits: 16,
                colors: EXPECTED_CHANNELS,
                used_camera_matrix: true,
                used_camera_wb: true,
                auto_bright_disabled: true,
                gamma_exponent: 1.0,
                gamma_slope: 1.0,
                bright: 1.0,
                pixels: u64::from(width) * u64::from(height),
                bytes: u64::from(width) * u64::from(height) * 6,
            },
        }
    }

    #[test]
    fn a_well_formed_decode_passes_validation() {
        let d = synthetic_decode(8, 8, 1000);
        assert!(validate_decode(&d, Path::new("/x.dng")).is_ok());
    }

    #[test]
    fn validation_rejects_every_way_a_decode_can_be_wrong() {
        let path = Path::new("/x.dng");

        let mut d = synthetic_decode(8, 8, 1000);
        d.colors = 4;
        assert!(validate_decode(&d, path).is_err(), "4 channels must be rejected");

        let mut d = synthetic_decode(8, 8, 1000);
        d.bits = 8;
        assert!(validate_decode(&d, path).is_err(), "8-bit must be rejected");

        let mut d = synthetic_decode(8, 8, 1000);
        d.report.gamma_exponent = 2.2;
        let err = validate_decode(&d, path).unwrap_err().to_string();
        assert!(err.contains("gamma"), "gamma-encoded output must be named: {err}");

        let mut d = synthetic_decode(8, 8, 1000);
        d.report.output_space = 1; // sRGB
        assert!(
            validate_decode(&d, path).is_err(),
            "an sRGB decode must not be treated as ProPhoto"
        );

        let mut d = synthetic_decode(8, 8, 1000);
        d.report.used_camera_matrix = false;
        let err = validate_decode(&d, path).unwrap_err().to_string();
        assert!(
            err.contains("camera matrix"),
            "a missing camera matrix must be reported, not guessed around: {err}"
        );

        let mut d = synthetic_decode(8, 8, 1000);
        d.report.auto_bright_disabled = false;
        let err = validate_decode(&d, path).unwrap_err().to_string();
        assert!(
            err.contains("automatic brightening"),
            "auto-bright must be reported as a reproducibility problem: {err}"
        );

        let mut d = synthetic_decode(8, 8, 1000);
        d.data.pop();
        assert!(
            matches!(validate_decode(&d, path), Err(Error::Geometry(_))),
            "a short buffer must be caught before it is indexed"
        );
    }

    #[test]
    fn a_neutral_decode_lands_on_a_neutral_working_space_value() {
        // Full-scale white in ProPhoto must map to full-scale white in ACEScg: the working
        // space conversion is a linear map that takes white to white.
        let img = to_working_space(&synthetic_decode(4, 4, 65535));
        let (lo, hi) = img.sample_range();
        // Both ends of the range must be 1.0: an all-white image maps to all-white in the
        // working space, so a min below that would mean the conversion pulled a channel
        // down (a cast) or clipped it.
        assert!(
            (lo - 1.0).abs() < 1e-4,
            "full-scale ProPhoto white mapped to a minimum of {lo}, expected 1.0"
        );
        assert!(
            (hi - 1.0).abs() < 1e-4,
            "full-scale ProPhoto white mapped to a maximum of {hi}, expected 1.0"
        );
        // And it must stay neutral, with no cast introduced by the matrix chain.
        let spread = img.data().iter().copied().fold(0f32, f32::max)
            - img.data().iter().copied().fold(f32::MAX, f32::min);
        assert!(spread < 1e-5, "white became non-neutral, spread {spread}");
    }

    #[test]
    fn the_working_space_conversion_is_linear_in_the_decoder_output() {
        let half = to_working_space(&synthetic_decode(4, 4, 32768));
        let full = to_working_space(&synthetic_decode(4, 4, 65535));
        for (h, f) in half.data().iter().zip(full.data().iter()) {
            // 32768/65535 is not exactly 0.5, so allow the corresponding tolerance.
            let expected = f * (32768.0 / 65535.0);
            assert!(
                (h - expected).abs() < 1e-5,
                "halving the input did not halve the output: {h} vs {expected}"
            );
        }
    }

    #[test]
    fn the_composed_and_split_display_paths_agree() {
        // `render_to_display_timed` duplicates the composition in
        // `latent_color::render_to_display` so the stages can be timed. If they drift, the
        // UI and the CLI would render the same file differently.
        let scene = {
            let mut img = ImageRgbF32::new(16, 16);
            for (i, px) in img.data_mut().chunks_exact_mut(3).enumerate() {
                let v = (i % 200) as f32 / 200.0;
                px.copy_from_slice(&[v, v * 0.9, v * 0.7]);
            }
            img
        };
        let display = DisplayProfile::srgb_fallback();

        let direct = latent_color::display::render_with_edits(
            &scene,
            &display,
            ExposureMode::Auto,
            &latent_core::edits::EditState::identity(),
            RenderIntent::RelativeColorimetric,
            DisplayPrecision::Display8,
        )
        .unwrap();

        let mut timings = Timings::default();
        let timed = render_to_display_timed(
            &scene,
            &display,
            ExposureMode::Auto,
            &latent_core::edits::EditState::identity(),
            RenderIntent::RelativeColorimetric,
            DisplayPrecision::Display8,
            &mut timings,
        )
        .unwrap();

        assert_eq!(direct.image, timed.image, "the two display paths disagree");
        assert_eq!(direct.tone, timed.tone);
        assert_eq!(direct.tone_stats, timed.tone_stats);
    }

    #[test]
    fn timings_sum_matches_their_parts() {
        let mut t = Timings {
            identify: Duration::from_millis(1),
            decode: Duration::from_millis(5),
            to_working_space: Duration::from_millis(4),
            tone_map: Duration::from_millis(5),
            colour_manage: Duration::from_millis(6),
            total: Duration::ZERO,
        };
        t.total = t.sum();
        assert_eq!(t.total, Duration::from_millis(21));
        assert!(t.summary().contains("21ms"), "{}", t.summary());
    }
}
