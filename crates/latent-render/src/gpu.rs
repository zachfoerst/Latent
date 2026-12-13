//! GPU-accelerated rendering path.
//!
//! This module provides a GPU-accelerated alternative to the CPU-bound rendering in
//! [`crate::render_scene_with_edits`]. It uses the `latent-gpu` crate's compute shaders
//! to process the ACES display transform on the GPU, which should be significantly faster
//! for large images.

use std::sync::Arc;

use latent_color::display::{DisplayOutput, DisplayProfile};
use latent_color::spaces::{WORKING_SPACE_NAME, WORKING_SPACE_VERSION};
use latent_color::tone::{DisplayTransform, ToneStats, DISPLAY_TRANSFORM_NAME};
use latent_color::display::DisplayPrecision;
use latent_color::{ExposureMode, ExposureStats, RenderIntent};
use latent_core::error::{Error, Result};
use latent_core::image::{ImageRgb8, ImageRgbF32};
use latent_edit::{EditKernel, EditParams};
use latent_gpu::{GpuContext, GpuRenderer};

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
        _precision: DisplayPrecision,
    ) -> Result<DisplayOutput> {
        self.ensure_initialized().await?;

        let params = params.sanitised();
        let (exposure_stats, reference_white) =
            latent_color::display::resolve_reference_white(image, exposure_mode);
        let (src_w, src_h) = (image.width(), image.height());
        let (out_w, out_h) = latent_edit::render::output_size(src_w, src_h, &params, src_w, src_h);

        // Crop if needed
        let cropped: Option<Vec<f32>> = if params.crop.is_full() || src_w == 0 || src_h == 0 {
            None
        } else {
            let c = params.crop;
            let x0 = ((c.x * src_w as f32).round() as u32).min(src_w - out_w);
            let y0 = ((c.y * src_h as f32).round() as u32).min(src_h - out_h);
            let mut buf = Vec::with_capacity(out_w as usize * out_h as usize * 3);
            let data = image.data();
            for y in y0..y0 + out_h {
                let start = (y as usize * src_w as usize + x0 as usize) * 3;
                buf.extend_from_slice(&data[start..start + out_w as usize * 3]);
            }
            Some(buf)
        };
        let scene: &[f32] = cropped.as_deref().unwrap_or(image.data());
        let (out_w, out_h) = if cropped.is_some() { (out_w, out_h) } else { (src_w, src_h) };

        if out_w == 0 || out_h == 0 {
            return Ok(DisplayOutput {
                image: ImageRgb8::new(0, 0),
                tone: DisplayTransform {
                    exposure_stops: params.exposure,
                    reference_white,
                    ..Default::default()
                },
                tone_stats: ToneStats::default(),
                exposure_stats,
                intent,
                profile_label: display.label(),
                intent_note: display.intent_note(),
                precision: DisplayPrecision::Display8,
                working_space_version: WORKING_SPACE_VERSION,
            });
        }

        // Apply edit kernel on CPU (this is fast and not the bottleneck)
        let kernel = EditKernel::new(&params, reference_white);
        let mut edited = vec![0.0f32; scene.len()];
        let mut scratch = Vec::with_capacity(out_w as usize * 3);
        let mut tone_stats = ToneStats::default();
        for (src_chunk, dst_chunk) in scene.chunks_exact(3).zip(edited.chunks_exact_mut(3)) {
            dst_chunk.copy_from_slice(src_chunk);
            let stats = kernel.process_row(dst_chunk, &mut scratch);
            tone_stats.clipped_high += stats.clipped_high;
            tone_stats.clipped_low += stats.clipped_low;
            tone_stats.total_samples += stats.total_samples;
        }

        // Process through GPU ACES transform
        let gain = 2f32.powf(params.exposure) / reference_white.max(1e-4);
        let renderer = self.renderer.as_ref().unwrap();
        let display_linear = renderer
            .process_aces_tiled(&edited, out_w, out_h, gain, reference_white)
            .map_err(|e| Error::gpu(e))?;

        // Encode display-linear AP1 with the sRGB OETF on GPU, then run the real Little
        // CMS colour transform into the active monitor's ICC profile (matching the CPU
        // Display8 path so wide-gamut and per-monitor profiles are honoured identically).
        let ap1_encoded = renderer
            .encode_srgb_tiled(&display_linear, out_w, out_h)
            .map_err(|e| Error::gpu(e))?;

        let src_profile = latent_color::cms::working_space_display_referred_profile()?;
        let xform = latent_color::cms::Transform::new(
            Some(&src_profile),
            display.icc(),
            intent,
            latent_color::cms::PixelFormat::U8,
            latent_color::cms::PixelFormat::U8,
        )?;
        let mut out = ImageRgb8::new(out_w, out_h);
        xform.apply(&ap1_encoded, out.data_mut(), out_w * out_h)?;

        Ok(DisplayOutput {
            image: out,
            tone: DisplayTransform {
                exposure_stops: params.exposure,
                reference_white,
                ..Default::default()
            },
            tone_stats,
            exposure_stats,
            intent,
            profile_label: display.label(),
            intent_note: display.intent_note(),
            precision: DisplayPrecision::Display8,
            working_space_version: WORKING_SPACE_VERSION,
        })
    }
}
