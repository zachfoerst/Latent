//! GPU ACES with the same edits and Little CMS output as the CPU renderer.

use latent_color::display::{DisplayOutput, DisplayPrecision, DisplayProfile};
use latent_color::{ExposureMode, RenderIntent};
use latent_core::error::{Error, Result};
use latent_core::image::ImageRgbF32;
use latent_edit::EditParams;
use latent_gpu::{GpuContext, GpuRenderer};
use std::sync::{Arc, Mutex, OnceLock};

/// Process-wide GPU renderer. Capture One and Lightroom keep the device and pipelines
/// alive across slider ticks; creating them per frame is what made Latent hitch.
struct SharedGpu {
    renderer: Mutex<Arc<GpuRenderer>>,
}

static SHARED_GPU: OnceLock<std::result::Result<SharedGpu, String>> = OnceLock::new();

fn shared_gpu() -> Result<&'static SharedGpu> {
    match SHARED_GPU.get_or_init(|| {
        let context = match GpuContext::new_blocking() {
            Ok(context) => Arc::new(context),
            Err(err) => return Err(err.to_string()),
        };
        let renderer = match GpuRenderer::new(context) {
            Ok(renderer) => renderer,
            Err(err) => return Err(err.to_string()),
        };
        Ok(SharedGpu {
            renderer: Mutex::new(Arc::new(renderer)),
        })
    }) {
        Ok(gpu) => Ok(gpu),
        Err(detail) => Err(Error::Gpu(detail.clone())),
    }
}

/// GPU-accelerated renderer with lazy initialization.
pub struct GpuRenderContext {
    renderer: Option<Arc<GpuRenderer>>,
    init_error: Option<String>,
}

impl GpuRenderContext {
    /// Create a new GPU render context. Attempts to initialize the GPU on first use.
    pub fn new() -> Self {
        Self {
            renderer: None,
            init_error: None,
        }
    }

    /// Initialize the GPU renderer if not already done.
    async fn ensure_initialized(&mut self) -> Result<()> {
        if self.renderer.is_some() {
            return Ok(());
        }
        if self.init_error.is_some() {
            return Err(Error::Gpu(self.init_error.clone().unwrap()));
        }

        match GpuContext::new().await {
            Ok(ctx) => {
                let ctx = Arc::new(ctx);
                match GpuRenderer::new(ctx) {
                    Ok(renderer) => {
                        self.renderer = Some(Arc::new(renderer));
                        Ok(())
                    }
                    Err(e) => {
                        self.init_error = Some(e.to_string());
                        Err(Error::Gpu(e.to_string()))
                    }
                }
            }
            Err(e) => {
                self.init_error = Some(e.to_string());
                Err(Error::Gpu(e.to_string()))
            }
        }
    }

    /// Render a scene-linear image using the GPU.
    ///
    /// This is the GPU-accelerated equivalent of [`crate::render_scene_with_edits`].
    pub async fn render_scene_with_edits(
        &mut self,
        image: &ImageRgbF32,
        display: &DisplayProfile,
        params: &EditParams,
        exposure_mode: ExposureMode,
        intent: RenderIntent,
        precision: DisplayPrecision,
    ) -> Result<DisplayOutput> {
        self.render_scene_with_edits_and_lut(
            image, display, params, exposure_mode, intent, precision, None,
        )
        .await
    }

    /// Render a scene-linear image with an optional `.cube`/`.3dl` LUT using the GPU.
    #[allow(clippy::too_many_arguments)]
    pub async fn render_scene_with_edits_and_lut(
        &mut self,
        image: &ImageRgbF32,
        display: &DisplayProfile,
        params: &EditParams,
        exposure_mode: ExposureMode,
        intent: RenderIntent,
        precision: DisplayPrecision,
        lut: Option<(&latent_edit::Lut, f32)>,
    ) -> Result<DisplayOutput> {
        self.ensure_initialized().await?;

        crate::render_scene_on_with_lut(
            image,
            display,
            params,
            exposure_mode,
            intent,
            precision,
            self.renderer.as_deref(),
            lut,
            0,
            false,
        )
    }
}

/// Render with the process-wide GPU device and pipelines.
///
/// The first call creates the adapter, device and compute pipelines. Later calls reuse
/// them, which is what makes a slider drag stay continuous.
#[allow(clippy::too_many_arguments)]
pub fn render_with_shared_gpu(
    image: &ImageRgbF32,
    display: &DisplayProfile,
    params: &EditParams,
    exposure_mode: ExposureMode,
    intent: RenderIntent,
    precision: DisplayPrecision,
    lut: Option<(&latent_edit::Lut, f32)>,
    scene_id: u64,
) -> Result<DisplayOutput> {
    let gpu = shared_gpu()?;
    let renderer = gpu
        .renderer
        .lock()
        .map_err(|_| Error::Gpu("GPU renderer lock poisoned".into()))?;
    crate::render_scene_on_with_lut(
        image,
        display,
        params,
        exposure_mode,
        intent,
        precision,
        Some(renderer.as_ref()),
        lut,
        scene_id,
        false,
    )
}

#[test]
fn gpu_matches_cpu_through_colour_management() {
    // An adapter (hardware or software) is required. Never accept CPU fallback here.
    let mut scene = ImageRgbF32::new(263, 257);
    for (index, pixel) in scene.data_mut().chunks_exact_mut(3).enumerate() {
        let rgb = match index % 263 {
            0 => [0.18; 3],
            1 => [1., 0., 0.],
            2 => [0., 1., 0.],
            3 => [0., 0., 1.],
            4 => [0.046, 0.003, 0.001],
            5 => [0.025, 0.001, 0.013],
            6 => [45., 2., 0.01],
            x => [(x - 7) as f32 / 255.; 3],
        };
        pixel.copy_from_slice(&rgb);
    }
    let mut edits = EditParams::default();
    edits.crop.x = 0.1;
    edits.crop.w = 0.8;
    edits.exposure = 0.75;
    edits.contrast = 15.;
    edits.saturation = -20.;
    edits.tint = 5.;
    let icc = latent_color::working_space_profile().unwrap();
    let custom = DisplayProfile::from_display_icc(icc.icc().to_vec()).unwrap();
    let srgb = DisplayProfile::srgb_fallback();
    for (display, params, intent) in [
        (
            &srgb,
            EditParams::default(),
            RenderIntent::RelativeColorimetric,
        ),
        (
            &custom,
            EditParams::default(),
            RenderIntent::AbsoluteColorimetric,
        ),
        (&srgb, edits, RenderIntent::Perceptual),
    ] {
        for precision in [DisplayPrecision::Display8, DisplayPrecision::High] {
            let mode = ExposureMode::Fixed(1.);
            let cpu =
                crate::render_scene_with_edits(&scene, display, &params, mode, intent, precision)
                    .unwrap();
            let gpu =
                crate::try_gpu_render_with_lut(&scene, display, &params, mode, intent, precision, None, 0).unwrap();
            assert_eq!(gpu.precision, precision);
            assert_eq!(gpu.intent, intent);
            assert_eq!(gpu.profile_label, cpu.profile_label);
            assert_eq!(gpu.image.width(), cpu.image.width());
            assert_eq!(gpu.image.height(), cpu.image.height());
            assert_eq!(gpu.tone_stats.total_samples, cpu.tone_stats.total_samples);
            if display.icc().is_none() && params.crop.is_full() {
                assert_eq!(&gpu.image.data()[..3], &[91; 3]);
            }
            // Allow one 8-bit code for floating point differences near quantisation boundaries.
            for (i, (&a, &b)) in cpu.image.data().iter().zip(gpu.image.data()).enumerate() {
                assert!(
                    a.abs_diff(b) <= 1,
                    "{intent:?} {precision:?} sample {i}: CPU {a}, GPU {b}"
                );
            }
        }
    }
}
