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

pub mod benchmark;
pub mod compare;
pub mod export;
pub mod gpu;
pub mod highlight_spike;
pub mod preset_io;
pub mod profile_io;
pub mod recipe;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use latent_color::display::{DisplayOutput, DisplayProfile};
use latent_color::spaces::{prophoto_to_acescg, WORKING_SPACE_NAME, WORKING_SPACE_VERSION};
use latent_color::tone::{DisplayTransform, ToneStats, DISPLAY_TRANSFORM_NAME};
use latent_color::display::DisplayPrecision;
use latent_color::{ExposureMode, ExposureStats, Mat3f, RenderIntent};
use latent_core::error::{Error, Result};
use latent_core::image::{ImageRgb8, ImageRgbF32};
use latent_edit::{EditKernel, EditParams};
use latent_core::meta::{PreviewKind, SourceMetadata};
use latent_raw::{DecodeReport, DecodedRaw, RawFile};

/// Rendering backend selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum RenderMode {
    /// CPU-only rendering (baseline, always available).
    #[default]
    Cpu,
    /// GPU rendering. Returns an error if unavailable.
    Gpu,
}

// Re-exported so callers can configure a decode and query the decoder without depending on
// latent-raw directly. `pub use` also brings the names into this module's scope.
pub use benchmark::{
    benchmark_demosaic_and_highlights, measure_demosaic_metrics, measure_highlight_metrics,
    DemosaicBenchRow, DemosaicBenchmarkReport, HighlightBenchRow,
};
pub use compare::{
    compare_images, image_channel_means, image_pixel_blake3, load_png_rgb8, render_diff_heatmap,
    render_side_by_side, render_triptych, write_png_rgb8, BaselineVerification,
    ComparisonTolerance, ImageMetrics, ReferenceBaseline, ToleranceCheck, BASELINE_SCHEMA,
};
pub use latent_raw::{
    audit_priority_cameras, camera_count, camera_in_libraw_table, decoder_summary,
    dng_version_text, libraw_version, looks_like_raw, supported_cameras as camera_list,
    CameraMatrixMode, DecodeOptions, Demosaic, HighlightMode, OutputSpace, PriorityCameraStatus,
    RawFileInfo, KNOWN_RAW_EXTENSIONS,
};
pub use preset_io::{
    default_presets_dir, load_lut_file, load_preset_file, save_preset_file, PresetLibrary,
};
pub use profile_io::{
    load_camera_profile, load_lens_profile, save_camera_profile_json, save_lens_profile,
    CameraProfileFile,
};
pub use recipe::{
    apply_recipe_postprocess, builtin_recipes, default_recipes_dir, ExportConflictPolicy,
    ExportRecipe, OutputSharpening, RecipeColorProfile, RecipeContainer, RecipeLibrary,
    RecipeMetadataPolicy, ResizeSpec, WatermarkPosition, WatermarkSpec, RECIPE_SCHEMA,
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
    /// Backend that performed the ACES transform.
    pub backend: RenderMode,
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
    /// The `latent-edit/v1` parameter set that was applied, so a render can be reproduced
    /// exactly and matches what the phone would render from the same document.
    pub edits: EditParams,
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
    /// True when this render reused a cached scene-linear working image and did not
    /// decode the original again.
    pub working_reused: bool,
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
             {reuse}\
             backend: {backend:?}\n\
             working space: {ws} ({wsv})\n\
             scene-linear range before tone map: [{lo:.6}, {hi:.6}]\n\
             {dt}: reference_white {rw:.6} ({rwsrc})\n\
             edits applied: {edits}\n\
             clipped samples: {ch} high, {cl} low ({clp:.4}% of {ts})\n\
             colour managed: intent {intent:?} to {prof} at {prec:?} precision\n\
             {intent_note}\n\
             output: {ow}x{oh}\n\
             timings: {timings}\n",
            backend = self.backend,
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
            reuse = if self.working_reused {
                "working image: reused cached scene-linear decode; the original was not decoded again\n"
            } else {
                ""
            },
            ws = self.working_space,
            wsv = self.working_space_version,
            lo = self.scene_linear_range.0,
            hi = self.scene_linear_range.1,
            dt = self.display_transform,
            rw = self.tone.reference_white,
            rwsrc = if self.exposure_stats.is_some() { "auto" } else { "fixed" },
            edits = describe_params(&self.edits),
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
    /// The `latent-edit/v1` parameters to apply. Neutral by default, so a render with no
    /// edits and a render with identity edits are literally the same code path.
    pub edits: EditParams,
    /// Rendering backend: CPU or GPU.
    pub mode: RenderMode,
    /// Route negative Highlights through the soft roll-off in the tone stage
    /// ([`latent_edit::EditKernel::with_soft_highlights`]). Experimental, off by default,
    /// and rendered on the CPU.
    pub soft_highlights: bool,
}

impl Default for RenderOptions {
    fn default() -> Self {
        RenderOptions {
            decode: DecodeOptions::full_quality(),
            exposure_mode: ExposureMode::Auto,
            exposure_stops: 0.0,
            intent: RenderIntent::default(),
            precision: DisplayPrecision::default(),
            edits: EditParams::default(),
            mode: RenderMode::default(),
            soft_highlights: false,
        }
    }
}

/// One-line description of a `latent-edit/v2` parameter set, for reports and the CLI.
pub fn describe_params(p: &EditParams) -> String {
    if p.is_neutral() {
        return "none (latent-edit/v2 identity)".to_string();
    }
    let mut parts: Vec<String> = Vec::new();
    if p.look != latent_edit::Look::Neutral {
        parts.push(format!("look {}", p.look.name()));
    }
    if p.exposure != 0.0 {
        parts.push(format!("exposure {:+.2} stops", p.exposure));
    }
    if p.temperature != 0.0 {
        parts.push(format!("temperature {:+.1} (mireds from as-shot)", p.temperature));
    }
    if p.tint != 0.0 {
        parts.push(format!("tint {:+.1}", p.tint));
    }
    if p.contrast != 0.0 {
        parts.push(format!("contrast {:+.1}", p.contrast));
    }
    if p.highlights != 0.0 {
        parts.push(format!("highlights {:+.1}", p.highlights));
    }
    if p.shadows != 0.0 {
        parts.push(format!("shadows {:+.1}", p.shadows));
    }
    if p.whites != 0.0 {
        parts.push(format!("whites {:+.1}", p.whites));
    }
    if p.blacks != 0.0 {
        parts.push(format!("blacks {:+.1}", p.blacks));
    }
    if !p.levels.is_identity() {
        parts.push(format!(
            "levels ({:.2}/{:.2}/{:.2})",
            p.levels.black, p.levels.gamma, p.levels.white
        ));
    }
    if !p.curves.is_identity() {
        parts.push("curves".to_string());
    }
    if !p.hsl.is_neutral() {
        parts.push("hsl".to_string());
    }
    if p.saturation != 0.0 {
        parts.push(format!("saturation {:+.1}", p.saturation));
    }
    if p.clarity != 0.0 {
        parts.push(format!("clarity {:+.1}", p.clarity));
    }
    if p.sharpen_amount > 0.0 {
        parts.push(format!(
            "sharpen {:.0} (r={:.2}, t={:.0})",
            p.sharpen_amount, p.sharpen_radius, p.sharpen_threshold
        ));
    }
    if p.luma_nr > 0.0 || p.chroma_nr > 0.0 {
        parts.push(format!("nr (luma {:.0}, chroma {:.0})", p.luma_nr, p.chroma_nr));
    }
    if !p.optics.is_identity() {
        parts.push(format!(
            "optics (dist {:+.1}, vig {:+.1}, ca {:+.1}/{:+.1}, defringe {:.0}/{:.0})",
            p.optics.distortion,
            p.optics.vignette,
            p.optics.ca_red,
            p.optics.ca_blue,
            p.optics.defringe_purple,
            p.optics.defringe_green,
        ));
    }
    if !p.crop.is_full() {
        parts.push(format!(
            "crop ({:.3}, {:.3}, {:.3}×{:.3})",
            p.crop.x, p.crop.y, p.crop.w, p.crop.h
        ));
    }
    format!("latent-edit/v2: {}", parts.join(", "))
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
    /// Identity of this decoded buffer. The GPU keeps a matching scene uploaded so a
    /// slider tick does not re-send the same pixels.
    pub cache_id: u64,
}

fn next_working_cache_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

impl WorkingImage {
    /// The as-shot colour temperature estimated from the camera's recorded WB multipliers,
    /// or `None` when the file has none or the implied illuminant is far off the Planckian
    /// locus. A display label for the relative v1 temperature slider; it never changes the
    /// pixels (decision 0005, point 3).
    pub fn as_shot_kelvin(&self) -> Option<f64> {
        self.file_info
            .cam_mul
            .as_ref()
            .and_then(|m| latent_edit::wb::as_shot_kelvin(m, &self.file_info.cam_xyz))
    }

    /// Box-filter the scene-linear buffer so the longest edge is at most `max_edge`.
    ///
    /// Metadata and the original decode report are preserved. The output size after a
    /// later render is the honest record of the reduced preview resolution.
    pub fn downscale_to_max_edge(&self, max_edge: u32) -> Result<WorkingImage> {
        Ok(WorkingImage {
            image: self.image.downscale_to_max_edge(max_edge)?,
            decode_report: self.decode_report,
            metadata: self.metadata.clone(),
            file_info: self.file_info.clone(),
            timings: self.timings,
            cache_id: next_working_cache_id(),
        })
    }

    /// Bytes retained by the scene-linear buffer.
    pub fn byte_len(&self) -> u64 {
        self.image.data().len() as u64 * 4
    }
}

/// The as-shot colour temperature of a file, from its headers alone (no pixel decode).
pub fn as_shot_kelvin(path: &Path) -> Result<Option<f64>> {
    let (_, info) = identify(path)?;
    Ok(info
        .cam_mul
        .as_ref()
        .and_then(|m| latent_edit::wb::as_shot_kelvin(m, &info.cam_xyz)))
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
    decode_to_working_space_with_profile(path, options, None)
}

/// Decode a file into the scene-linear ACEScg working space with an optional camera profile.
///
/// - When `camera_profile` is `Some(CameraProfileFile::Icc(path))`, the ICC/ICM camera
///   input profile is handed directly to LibRaw (`-p`) so the sensor-to-PCS transform uses
///   the calibrated camera profile instead of the generic built-in matrix.
/// - When `camera_profile` is `Some(CameraProfileFile::CalibratedJson(profile))`, the
///   validated 3×3 AP1 calibration matrix (and optional exposure offset) is applied in
///   scene-linear ACEScg immediately after the working-space conversion.
pub fn decode_to_working_space_with_profile(
    path: &Path,
    options: &DecodeOptions,
    camera_profile: Option<&CameraProfileFile>,
) -> Result<WorkingImage> {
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

    let icc_path = match camera_profile {
        Some(CameraProfileFile::Icc(p)) => Some(p.as_path()),
        _ => None,
    };

    let t = Instant::now();
    let decoded = file.decode_with_icc_profile(options, icc_path)?;
    timings.decode = t.elapsed();

    validate_decode(&decoded, path)?;

    let t = Instant::now();
    let mut image = to_working_space(&decoded);
    if let Some(CameraProfileFile::CalibratedJson(cal)) = camera_profile {
        cal.apply_in_place(&mut image);
    }
    timings.to_working_space = t.elapsed();
    timings.total = timings.sum();

    Ok(WorkingImage {
        image,
        decode_report: decoded.report,
        metadata,
        file_info,
        timings,
        cache_id: next_working_cache_id(),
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
    if !decoded.report.used_camera_matrix && !decoded.report.used_camera_profile {
        return Err(Error::Engine {
            context: ctx,
            detail: "decoder did not apply a camera matrix or input ICC profile, so its output is \
                     camera-native rather than a calibrated colour space; refusing to guess"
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
    let scale = decoded.report.scene_scale / U16_MAX;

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
    render_working(&working, display, options, path)
}

/// Decode a file with an explicit camera profile (`.icc`/`.icm` or calibrated `.json`)
/// and render it to display-referred 8-bit RGB.
pub fn render_with_camera_profile(
    path: &Path,
    display: &DisplayProfile,
    options: &RenderOptions,
    camera_profile: Option<&CameraProfileFile>,
) -> Result<RenderResult> {
    let working = decode_to_working_space_with_profile(path, &options.decode, camera_profile)?;
    render_working(&working, display, options, path)
}

/// Decode a file with an optional camera profile and/or creative LUT (`.cube` or `.3dl`)
/// and render it to display-referred 8-bit RGB.
pub fn render_with_camera_profile_and_lut(
    path: &Path,
    display: &DisplayProfile,
    options: &RenderOptions,
    camera_profile: Option<&CameraProfileFile>,
    lut: Option<(&latent_edit::Lut, f32)>,
) -> Result<RenderResult> {
    let working = decode_to_working_space_with_profile(path, &options.decode, camera_profile)?;
    render_working_with_lut(&working, display, options, path, lut)
}

/// Render an already-decoded working-space image. Use this to re-render without decoding
/// again.
pub fn render_working(
    working: &WorkingImage,
    display: &DisplayProfile,
    options: &RenderOptions,
    path: &Path,
) -> Result<RenderResult> {
    render_working_with_lut(working, display, options, path, None)
}

/// Render an already-decoded working-space image with an optional `.cube`/`.3dl` LUT and
/// intensity (`0.0..=1.0`).
pub fn render_working_with_lut(
    working: &WorkingImage,
    display: &DisplayProfile,
    options: &RenderOptions,
    path: &Path,
    lut: Option<(&latent_edit::Lut, f32)>,
) -> Result<RenderResult> {
    // Captured before tone mapping mutates the buffer, so the report can prove the working
    // space still held out-of-range values.
    let scene_range = working.image.sample_range();

    // The request's exposure offset stacks on top of the stored parameters' exposure: the
    // stored edit is the photographer's committed adjustment, the offset is a view-time
    // nudge (the CLI's --exposure, a future "compare at +1 stop" control). Clamped so the
    // sum cannot leave the documented v1 range.
    let mut params = options.edits.sanitised();
    params.exposure = (params.exposure + options.exposure_stops)
        .clamp(latent_edit::params::EXPOSURE_RANGE.0, latent_edit::params::EXPOSURE_RANGE.1);

    let mut timings = working.timings;
    let t = Instant::now();
    
    // The GPU shader has no soft roll-off yet, so those renders run on the CPU and the
    // report says so.
    let soft = options.soft_highlights && params.highlights < 0.0;
    let mode = if soft { RenderMode::Cpu } else { options.mode };
    let output = match mode {
        RenderMode::Gpu => try_gpu_render_with_lut(
            &working.image,
            display,
            &params,
            options.exposure_mode,
            options.intent,
            options.precision,
            lut,
            working.cache_id,
        )?,
        RenderMode::Cpu => render_scene_on_with_lut(
            &working.image,
            display,
            &params,
            options.exposure_mode,
            options.intent,
            options.precision,
            None,
            lut,
            0,
            options.soft_highlights,
        )?,
    };
    
    // The edit kernel, the ACES display transform and the Little CMS transform are fused
    // per band (that fusion is what avoids a full-size intermediate buffer), so report
    // the combined span rather than inventing a split that was never measured.
    timings.tone_map = t.elapsed();
    timings.colour_manage = Duration::ZERO;
    timings.total = timings.sum();

    let report = RenderReport {
        backend: mode,
        path: path.to_path_buf(),
        metadata: working.metadata.clone(),
        decode: working.decode_report,
        edits: params,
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
        working_reused: false,
    };

    Ok(RenderResult {
        image: output.image,
        report,
    })
}

/// Render a scene-linear working-space image with a `latent-edit/v1` parameter set to
/// display-referred 8-bit RGB through Little CMS.
///
/// This is the desktop's one edit renderer (decision 0005, point 2): crop, then
/// [`latent_edit::EditKernel`] (white balance, exposure, contrast, saturation and the
/// shared ACES display transform, the same code the phone runs), then the Little CMS
/// display or output profile transform, band by band. Exposure 0 means the auto
/// reference white measured on the **full** frame before cropping, as on the phone.
pub fn render_scene_with_edits(
    image: &ImageRgbF32,
    display: &DisplayProfile,
    params: &EditParams,
    exposure_mode: ExposureMode,
    intent: RenderIntent,
    precision: DisplayPrecision,
) -> Result<DisplayOutput> {
    render_scene_on(image, display, params, exposure_mode, intent, precision, None)
}

fn render_scene_on(
    image: &ImageRgbF32,
    display: &DisplayProfile,
    params: &EditParams,
    exposure_mode: ExposureMode,
    intent: RenderIntent,
    precision: DisplayPrecision,
    gpu: Option<&latent_gpu::GpuRenderer>,
) -> Result<DisplayOutput> {
    render_scene_on_with_lut(image, display, params, exposure_mode, intent, precision, gpu, None, 0, false)
}

fn develop_gpu_scene(
    renderer: &latent_gpu::GpuRenderer,
    scene: &[f32],
    edits: &latent_gpu::EditUniforms,
    scene_id: u64,
) -> Result<Vec<f32>> {
    let mut disp = vec![0.0; scene.len()];
    if scene.len() / 3 <= latent_gpu::RESIDENT_SCENE_PIXELS {
        renderer
            .process_resident_scene(scene, &mut disp, edits, scene_id)
            .map_err(Error::gpu)?;
    } else {
        disp.copy_from_slice(scene);
        renderer
            .process_band_edited(&mut disp, edits)
            .map_err(Error::gpu)?;
    }
    Ok(disp)
}

#[allow(clippy::too_many_arguments)]
fn render_scene_on_with_lut(
    image: &ImageRgbF32,
    display: &DisplayProfile,
    params: &EditParams,
    exposure_mode: ExposureMode,
    intent: RenderIntent,
    precision: DisplayPrecision,
    gpu: Option<&latent_gpu::GpuRenderer>,
    lut: Option<(&latent_edit::Lut, f32)>,
    scene_id: u64,
    soft_highlights: bool,
) -> Result<DisplayOutput> {
    let params = params.sanitised();
    let (exposure_stats, reference_white) =
        latent_color::display::resolve_reference_white(image, exposure_mode);
    let (src_w, src_h) = (image.width(), image.height());
    // Lens optics (distortion, lateral CA, vignetting, axial defringe) run on the full
    // uncropped scene-linear frame so radial distance r is always referenced to the lens
    // optical axis.
    let optics_buf: Option<Vec<f32>> = if !params.optics.is_identity() && src_w > 0 && src_h > 0 {
        Some(latent_edit::apply_optics_scene(
            image.data(),
            src_w,
            src_h,
            &params.optics,
        ))
    } else {
        None
    };
    let (out_w, out_h) = latent_edit::render::output_size(src_w, src_h, &params, src_w, src_h);
    // Crop at full resolution is an exact pixel copy of the crop rectangle (rounded to whole
    // pixels the same way `output_size` rounds it), never a resample: a 1:1 box filter over
    // a fractional origin would average neighbouring pixels and soften every export.
    let cropped: Option<Vec<f32>> = if params.crop.is_full() || src_w == 0 || src_h == 0 {
        optics_buf
    } else {
        let full_scene: &[f32] = optics_buf.as_deref().unwrap_or(image.data());
        let c = params.crop;
        let x0 = ((c.x * src_w as f32).round() as u32).min(src_w - out_w);
        let y0 = ((c.y * src_h as f32).round() as u32).min(src_h - out_h);
        let mut buf = Vec::with_capacity(out_w as usize * out_h as usize * 3);
        for y in y0..y0 + out_h {
            let start = (y as usize * src_w as usize + x0 as usize) * 3;
            buf.extend_from_slice(&full_scene[start..start + out_w as usize * 3]);
        }
        Some(buf)
    };
    let (out_w, out_h) = if params.crop.is_full() || src_w == 0 || src_h == 0 {
        (src_w, src_h)
    } else {
        (out_w, out_h)
    };
    let has_scene_lut = matches!(
        lut,
        Some((l, k)) if k > 0.0 && l.color_space == latent_edit::LutColorSpace::SceneLinearAp1
    );
    let has_display_lut = matches!(
        lut,
        Some((l, k)) if k > 0.0 && l.color_space != latent_edit::LutColorSpace::SceneLinearAp1
    );
    let spatial_buf: Option<Vec<f32>> =
        if (latent_edit::spatial::has_scene_spatial(&params) || has_scene_lut) && out_w > 0 && out_h > 0 {
            let mut buf = match cropped {
                Some(c) => c,
                None => image.data().to_vec(),
            };
            if latent_edit::spatial::has_scene_spatial(&params) {
                latent_edit::spatial::apply_scene_spatial(&mut buf, out_w, out_h, reference_white, &params);
            }
            if let Some((l, k)) = lut {
                if l.color_space == latent_edit::LutColorSpace::SceneLinearAp1 && k > 0.0 {
                    l.apply_scene_ap1_in_place(&mut buf, k);
                }
            }
            Some(buf)
        } else {
            cropped
        };
    let scene: &[f32] = spatial_buf.as_deref().unwrap_or(image.data());
    let mut kernel = EditKernel::new(&params, reference_white);
    if soft_highlights {
        kernel = kernel.with_soft_highlights();
    }
    let mut out = ImageRgb8::new(out_w, out_h);
    let tone_stats = if out_w == 0 || out_h == 0 {
        ToneStats::default()
    } else if latent_edit::spatial::has_display_sharpening(&params) || has_display_lut {
        // Run EditKernel/GPU to display-linear AP1, apply optional display LUT and
        // sharpening in display space, then ICC-encode.
        let mut disp = scene.to_vec();
        let mut stats = ToneStats::default();
        if let Some(renderer) = gpu {
            let gp = kernel.gpu_parts();
            let edits = latent_gpu::EditUniforms::from_parts(
                gp.wb,
                gp.look_matrix,
                gp.luma,
                gp.gain,
                gp.contrast_power,
                gp.saturation,
                [gp.highlights, gp.shadows, gp.whites, gp.blacks],
                gp.levels,
                gp.flags,
                gp.hsl,
                gp.curve_lut,
            );
            let resident_id = if std::ptr::eq(scene.as_ptr(), image.data().as_ptr()) {
                scene_id
            } else {
                0
            };
            disp = develop_gpu_scene(renderer, scene, &edits, resident_id)?;
            DisplayTransform::clamp_display(&mut disp, &mut stats);
        } else {
            let mut scratch = Vec::with_capacity(out_w as usize * 3);
            for row in disp.chunks_exact_mut(out_w as usize * 3) {
                let s = kernel.process_row(row, &mut scratch);
                stats.clipped_high += s.clipped_high;
                stats.clipped_low += s.clipped_low;
                stats.total_samples += s.total_samples;
            }
        }
        if let Some((l, k)) = lut {
            if l.color_space != latent_edit::LutColorSpace::SceneLinearAp1 && k > 0.0 {
                l.apply_display_ap1_in_place(&mut disp, k);
            }
        }
        if latent_edit::spatial::has_display_sharpening(&params) {
            latent_edit::spatial::apply_display_sharpening(&mut disp, out_w, out_h, &params);
        }
        latent_color::display::render_bands_with(
            &disp, out_w, out_h, display, intent, precision, &mut out,
            |_row| ToneStats::default(),
        )?;
        stats
    } else if let Some(renderer) = gpu {
        let gp = kernel.gpu_parts();
        let edits = latent_gpu::EditUniforms::from_parts(
            gp.wb,
            gp.look_matrix,
            gp.luma,
            gp.gain,
            gp.contrast_power,
            gp.saturation,
            [gp.highlights, gp.shadows, gp.whites, gp.blacks],
            gp.levels,
            gp.flags,
            gp.hsl,
            gp.curve_lut,
        );
        let resident_id = if std::ptr::eq(scene.as_ptr(), image.data().as_ptr()) {
            scene_id
        } else {
            0
        };
        let pixel_count = out_w as usize * out_h as usize;
        if pixel_count <= latent_gpu::RESIDENT_SCENE_PIXELS {
            // Viewer-sized proxies fit in one dispatch. Keep that scene on the GPU and
            // only send the new edit uniforms, which is how Capture One and Lightroom
            // keep a slider attached to the picture.
            let mut disp = develop_gpu_scene(renderer, scene, &edits, resident_id)?;
            let mut stats = ToneStats::default();
            DisplayTransform::clamp_display(&mut disp, &mut stats);
            latent_color::display::render_bands_with(
                &disp, out_w, out_h, display, intent, precision, &mut out,
                |_row| ToneStats::default(),
            )?;
            stats
        } else {
            latent_color::display::try_render_bands_with(
                scene, out_w, out_h, display, intent, precision, &mut out,
                |band| {
                    renderer
                        .process_band_edited(band, &edits)
                        .map_err(Error::gpu)?;
                    let mut stats = ToneStats::default();
                    DisplayTransform::clamp_display(band, &mut stats);
                    Ok(stats)
                },
            )?
        }
    } else {
        let mut scratch = Vec::with_capacity(out_w as usize * 3);
        latent_color::display::render_bands_with(
            scene, out_w, out_h, display, intent, precision, &mut out,
            |row| kernel.process_row(row, &mut scratch),
        )?
    };
    Ok(DisplayOutput {
        image: out,
        tone: DisplayTransform { exposure_stops: params.exposure, reference_white, ..Default::default() },
        tone_stats,
        exposure_stats,
        intent,
        profile_label: display.label(),
        intent_note: display.intent_note(),
        precision,
        working_space_version: WORKING_SPACE_VERSION,
    })
}

/// Try to render using GPU acceleration. Returns an error if GPU is unavailable or fails.
fn try_gpu_render_with_lut(
    image: &ImageRgbF32,
    display: &DisplayProfile,
    params: &EditParams,
    exposure_mode: ExposureMode,
    intent: RenderIntent,
    precision: DisplayPrecision,
    lut: Option<(&latent_edit::Lut, f32)>,
    scene_id: u64,
) -> Result<DisplayOutput> {
    crate::gpu::render_with_shared_gpu(
        image,
        display,
        params,
        exposure_mode,
        intent,
        precision,
        lut,
        scene_id,
    )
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
                highlight_mode: 0,
                scene_scale: 1.0,
                half_size: false,
                bits: 16,
                colors: EXPECTED_CHANNELS,
                used_camera_matrix: true,
                used_camera_profile: false,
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
    fn identity_edits_render_like_the_composed_display_path() {
        // With neutral latent-edit/v1 parameters the EditKernel reduces to the shared
        // exposure gain and ACES display transform, so the one desktop renderer must
        // agree with the composed path (`render_to_display`) to within a level of f32
        // rounding.
        let scene = {
            let mut img = ImageRgbF32::new(16, 16);
            for (i, px) in img.data_mut().chunks_exact_mut(3).enumerate() {
                let v = (i % 200) as f32 / 200.0;
                px.copy_from_slice(&[v, v * 0.9, v * 0.7]);
            }
            img
        };
        let display = DisplayProfile::srgb_fallback();
        for precision in [DisplayPrecision::Display8, DisplayPrecision::High] {
            let composed = latent_color::display::render_to_display(
                &scene,
                &display,
                ExposureMode::Auto,
                0.0,
                RenderIntent::RelativeColorimetric,
                precision,
            )
            .unwrap();
            let v1 = render_scene_with_edits(
                &scene,
                &display,
                &EditParams::default(),
                ExposureMode::Auto,
                RenderIntent::RelativeColorimetric,
                precision,
            )
            .unwrap();
            let worst = composed
                .image
                .data()
                .iter()
                .zip(v1.image.data())
                .map(|(a, b)| a.abs_diff(*b))
                .max()
                .unwrap();
            assert!(worst <= 1, "{precision:?}: worst difference {worst} levels");
            assert_eq!(composed.tone.reference_white, v1.tone.reference_white);
        }
    }

    #[test]
    fn soft_highlights_only_act_on_negative_highlights_above_the_knee() {
        let mut scene = ImageRgbF32::new(64, 1);
        for (i, px) in scene.data_mut().chunks_exact_mut(3).enumerate() {
            px.copy_from_slice(&[0.05 * (i + 1) as f32; 3]);
        }
        let render = |highlights: f32, soft: bool| {
            let params = EditParams { highlights, ..Default::default() };
            render_scene_on_with_lut(
                &scene,
                &DisplayProfile::srgb_fallback(),
                &params,
                ExposureMode::Fixed(1.0),
                RenderIntent::RelativeColorimetric,
                DisplayPrecision::High,
                None,
                None,
                0,
                soft,
            )
            .unwrap()
            .image
        };
        assert_eq!(render(0.0, true).data(), render(0.0, false).data());
        assert_eq!(render(40.0, true).data(), render(40.0, false).data());
        let (neutral, soft) = (render(0.0, false), render(-100.0, true));
        for (i, (n, s)) in neutral.data().chunks(3).zip(soft.data().chunks(3)).enumerate() {
            if 0.05 * (i + 1) as f32 <= 0.5 {
                assert_eq!(n, s, "level {i} is below the knee and must not move");
            } else {
                assert!(s[0] <= n[0], "level {i} got brighter");
            }
        }
        assert!(soft.data()[63 * 3] < neutral.data()[63 * 3]);
        assert!(soft.data().chunks(3).map(|p| p[0]).is_sorted(), "roll-off reversed tones");
    }

    #[test]
    fn crop_is_an_exact_pixel_copy_at_full_resolution() {
        let mut scene = ImageRgbF32::new(10, 8);
        for (i, px) in scene.data_mut().chunks_exact_mut(3).enumerate() {
            let v = 0.01 + (i % 10) as f32 * 0.02 + (i / 10) as f32 * 0.001;
            px.copy_from_slice(&[v, v, v]);
        }
        let display = DisplayProfile::srgb_fallback();
        let full = render_scene_with_edits(&scene, &display, &EditParams::default(), ExposureMode::Fixed(1.0), RenderIntent::RelativeColorimetric, DisplayPrecision::High).unwrap();
        let p = EditParams { crop: latent_edit::Crop { x: 0.3, y: 0.25, w: 0.5, h: 0.5 }, ..Default::default() };
        let crop = render_scene_with_edits(&scene, &display, &p, ExposureMode::Fixed(1.0), RenderIntent::RelativeColorimetric, DisplayPrecision::High).unwrap();
        assert_eq!((crop.image.width(), crop.image.height()), (5, 4));
        for y in 0..4usize {
            for x in 0..5usize {
                let c = (y * 5 + x) * 3;
                let f = ((y + 2) * 10 + x + 3) * 3;
                assert_eq!(&crop.image.data()[c..c + 3], &full.image.data()[f..f + 3], "pixel {x},{y}");
            }
        }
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
