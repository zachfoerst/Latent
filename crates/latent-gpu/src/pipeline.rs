//! GPU rendering pipeline for fused EditKernel + ACES display transform.

use std::sync::{Arc, Mutex};

use bytemuck::{Pod, Zeroable};
use wgpu::util::DeviceExt;

use crate::context::{GpuContext, GpuError};
use crate::shaders;

/// Maximum pixels per tile. 65535 workgroups * 64 threads is just over 4M pixels, so a
/// 4M-pixel tile stays inside one dispatch. Interactive viewer proxies fit in that size
/// and can stay resident on the GPU between slider ticks.
const MAX_PIXELS_PER_TILE: usize = 4_000_000;

/// Pixel count that can stay uploaded as one resident scene.
pub const RESIDENT_SCENE_PIXELS: usize = MAX_PIXELS_PER_TILE;

/// Uniform block matching the WGSL `EditUniforms` layout (16-byte aligned).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct EditUniforms {
    /// WB matrix row 0 (xyz) + pad.
    pub wb0: [f32; 4],
    /// WB matrix row 1 (xyz) + pad.
    pub wb1: [f32; 4],
    /// WB matrix row 2 (xyz) + pad.
    pub wb2: [f32; 4],
    /// Look grade matrix row 0 (xyz) + pad.
    pub look0: [f32; 4],
    /// Look grade matrix row 1 (xyz) + pad.
    pub look1: [f32; 4],
    /// Look grade matrix row 2 (xyz) + pad.
    pub look2: [f32; 4],
    /// ACEScg luma coefficients (xyz) + pad.
    pub luma: [f32; 4],
    /// Exposure gain (`2^ev / reference_white`).
    pub gain: f32,
    /// Contrast power curve exponent.
    pub contrast_power: f32,
    /// Saturation factor (`(1 + sat/100) * look.saturation_scale`).
    pub saturation: f32,
    /// Alignment padding to 16 bytes.
    pub _pad: f32,
    /// Effective tonal adjustments `[highlights, shadows, whites, blacks]` (`-1.05..1.05`).
    pub tonal: [f32; 4],
    /// Levels `[black, gamma, white, active_flag]`.
    pub levels: [f32; 4],
    /// Feature flags `[has_luma_curve, has_rgb_curves, has_hsl, 0.0]`.
    pub flags: [f32; 4],
    /// 8-band HSL `[hue_rad, sat_delta, lum_stops, 0.0]`.
    pub hsl: [[f32; 4]; 8],
    /// Baked 256-entry `[luma, r, g, b]` tone-curve LUT.
    pub curve_lut: [[f32; 4]; 256],
}

fn identity_curve_lut() -> [[f32; 4]; 256] {
    let mut lut = [[0.0f32; 4]; 256];
    for (i, row) in lut.iter_mut().enumerate() {
        let v = i as f32 / 255.0;
        *row = [v, v, v, v];
    }
    lut
}

impl EditUniforms {
    /// Identity edits (gain/contrast/sat = 1, WB = I, look = I, tonal = 0, curves = identity).
    pub fn identity() -> Self {
        let luma = latent_color::acescg_luma();
        EditUniforms {
            wb0: [1.0, 0.0, 0.0, 0.0],
            wb1: [0.0, 1.0, 0.0, 0.0],
            wb2: [0.0, 0.0, 1.0, 0.0],
            look0: [1.0, 0.0, 0.0, 0.0],
            look1: [0.0, 1.0, 0.0, 0.0],
            look2: [0.0, 0.0, 1.0, 0.0],
            luma: [luma[0], luma[1], luma[2], 0.0],
            gain: 1.0,
            contrast_power: 1.0,
            saturation: 1.0,
            _pad: 0.0,
            tonal: [0.0; 4],
            levels: [0.0, 1.0, 1.0, 0.0],
            flags: [0.0; 4],
            hsl: [[0.0; 4]; 8],
            curve_lut: identity_curve_lut(),
        }
    }

    /// Build from CPU [`latent_edit::EditKernel`] parts (`tonal = [highlights, shadows, whites, blacks]`).
    #[allow(clippy::too_many_arguments)]
    pub fn from_parts(
        wb_rows: [[f32; 3]; 3],
        look_rows: [[f32; 3]; 3],
        luma: [f32; 3],
        gain: f32,
        contrast_power: f32,
        saturation: f32,
        tonal: [f32; 4],
        levels: [f32; 4],
        flags: [f32; 4],
        hsl: [[f32; 4]; 8],
        curve_lut: [[f32; 4]; 256],
    ) -> Self {
        EditUniforms {
            wb0: [wb_rows[0][0], wb_rows[0][1], wb_rows[0][2], 0.0],
            wb1: [wb_rows[1][0], wb_rows[1][1], wb_rows[1][2], 0.0],
            wb2: [wb_rows[2][0], wb_rows[2][1], wb_rows[2][2], 0.0],
            look0: [look_rows[0][0], look_rows[0][1], look_rows[0][2], 0.0],
            look1: [look_rows[1][0], look_rows[1][1], look_rows[1][2], 0.0],
            look2: [look_rows[2][0], look_rows[2][1], look_rows[2][2], 0.0],
            luma: [luma[0], luma[1], luma[2], 0.0],
            gain,
            contrast_power,
            saturation,
            _pad: 0.0,
            tonal,
            levels,
            flags,
            hsl,
            curve_lut,
        }
    }
}

struct BandBuffers {
    capacity_floats: usize,
    input: wgpu::Buffer,
    output: wgpu::Buffer,
    staging: wgpu::Buffer,
}

/// Scene-linear pixels kept on the GPU so a slider tick only updates edit uniforms.
struct ResidentScene {
    scene_id: u64,
    float_count: usize,
    input: wgpu::Buffer,
    output: wgpu::Buffer,
    staging: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
}

/// GPU-accelerated renderer for the ACES display transform.
pub struct GpuRenderer {
    context: Arc<GpuContext>,
    aces_pipeline: wgpu::ComputePipeline,
    srgb_pipeline: wgpu::ComputePipeline,
    aces_bind_group_layout: wgpu::BindGroupLayout,
    srgb_bind_group_layout: wgpu::BindGroupLayout,
    edit_uniform_buffer: wgpu::Buffer,
    band_pool: Mutex<Option<BandBuffers>>,
    resident: Mutex<Option<ResidentScene>>,
}

impl GpuRenderer {
    /// Create a new GPU renderer.
    pub fn new(context: Arc<GpuContext>) -> Result<Self, GpuError> {
        // Create ACES bind group layout (edit uniforms + input/output storage).
        let aces_bind_group_layout = context.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ACES Bind Group Layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });

        // Create sRGB bind group layout (no params uniform)
        let srgb_bind_group_layout = context.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("sRGB Bind Group Layout"),
            entries: &[
                // Storage buffer for input
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                // Storage buffer for output
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });

        // Create ACES RRT/ODT pipeline
        let aces_shader = context.device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("ACES RRT/ODT Shader"),
            source: wgpu::ShaderSource::Wgsl(shaders::aces_shader().into()),
        });

        let aces_pipeline_layout = context.device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("ACES Pipeline Layout"),
            bind_group_layouts: &[&aces_bind_group_layout],
            push_constant_ranges: &[],
        });

        let aces_pipeline = context.device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("ACES Compute Pipeline"),
            layout: Some(&aces_pipeline_layout),
            module: &aces_shader,
            entry_point: Some("main"),
            compilation_options: Default::default(),
            cache: None,
        });

        // Create sRGB OETF pipeline
        let srgb_shader = context.device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("sRGB OETF Shader"),
            source: wgpu::ShaderSource::Wgsl(shaders::SRGB_OETF_SHADER.into()),
        });

        let srgb_pipeline_layout = context.device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("sRGB Pipeline Layout"),
            bind_group_layouts: &[&srgb_bind_group_layout],
            push_constant_ranges: &[],
        });

        let srgb_pipeline = context.device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("sRGB Compute Pipeline"),
            layout: Some(&srgb_pipeline_layout),
            module: &srgb_shader,
            entry_point: Some("main"),
            compilation_options: Default::default(),
            cache: None,
        });

        let edit_uniform_buffer = context.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Edit Uniforms"),
            size: std::mem::size_of::<EditUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        Ok(Self {
            context,
            aces_pipeline,
            srgb_pipeline,
            aces_bind_group_layout,
            srgb_bind_group_layout,
            edit_uniform_buffer,
            band_pool: Mutex::new(None),
            resident: Mutex::new(None),
        })
    }

    /// Process an image through the ACES display transform on the GPU.
    ///
    /// # Arguments
    /// * `input` - Scene-linear AP1 f32 RGB data (3 floats per pixel)
    /// * `width` - Image width in pixels
    /// * `height` - Image height in pixels
    /// * `gain` - Exposure gain (2^exposure_stops / reference_white)
    /// * `reference_white` - Already included in gain, retained for API compatibility
    ///
    /// # Returns
    /// Display-linear AP1 f32 RGB data, clamped to [0, 1]
    pub fn process_aces_tiled(
        &self,
        input: &[f32],
        width: u32,
        height: u32,
        gain: f32,
        _reference_white: f32,
    ) -> Result<Vec<f32>, GpuError> {
        let pixel_count = (width as usize) * (height as usize);
        if pixel_count.checked_mul(3) != Some(input.len()) {
            return Err(GpuError::ComputeDispatch("invalid RGB dimensions".into()));
        }
        let mut output = input.to_vec();
        self.process_unclamped(&mut output, gain)?;
        for sample in &mut output {
            *sample = sample.clamp(0.0, 1.0);
        }
        Ok(output)
    }

    /// Transform in place with identity edits (gain applied as uniform exposure).
    /// Leaves the final clamp to callers collecting clipping stats.
    pub fn process_unclamped(&self, rgb: &mut [f32], gain: f32) -> Result<(), GpuError> {
        let mut edits = EditUniforms::identity();
        edits.gain = gain;
        self.process_band_edited(rgb, &edits)
    }

    /// Apply EditKernel + ACES in one GPU pass, in place on a band (or full frame).
    /// Leaves the final clamp to callers collecting clipping stats.
    pub fn process_band_edited(
        &self,
        rgb: &mut [f32],
        edits: &EditUniforms,
    ) -> Result<(), GpuError> {
        if rgb.len() % 3 != 0 {
            return Err(GpuError::ComputeDispatch("incomplete RGB pixel".into()));
        }
        self.context
            .queue
            .write_buffer(&self.edit_uniform_buffer, 0, bytemuck::bytes_of(edits));
        for tile in rgb.chunks_mut(MAX_PIXELS_PER_TILE * 3) {
            self.dispatch_aces_tile(tile)?;
        }
        Ok(())
    }

    fn ensure_band_buffers(&self, float_count: usize) -> Result<(), GpuError> {
        let bytes = (float_count * std::mem::size_of::<f32>()) as u64;
        let mut pool = self.band_pool.lock().map_err(|_| {
            GpuError::ComputeDispatch("band buffer pool lock poisoned".into())
        })?;
        let needs_new = match pool.as_ref() {
            None => true,
            Some(b) => b.capacity_floats < float_count,
        };
        if needs_new {
            let capacity = float_count.max(MAX_PIXELS_PER_TILE * 3);
            let size = (capacity * std::mem::size_of::<f32>()) as u64;
            *pool = Some(BandBuffers {
                capacity_floats: capacity,
                input: self.context.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("Pooled Input Buffer"),
                    size,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }),
                output: self.context.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("Pooled Output Buffer"),
                    size,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
                    mapped_at_creation: false,
                }),
                staging: self.context.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("Pooled Staging Buffer"),
                    size,
                    usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                    mapped_at_creation: false,
                }),
            });
        }
        let _ = bytes;
        Ok(())
    }

    /// Process a single tile through the fused edit+ACES transform into `tile` in place.
    fn dispatch_aces_tile(&self, tile: &mut [f32]) -> Result<(), GpuError> {
        let pixel_count = tile.len() / 3;
        if pixel_count == 0 {
            return Ok(());
        }
        self.ensure_band_buffers(tile.len())?;
        let pool = self.band_pool.lock().map_err(|_| {
            GpuError::ComputeDispatch("band buffer pool lock poisoned".into())
        })?;
        let buffers = pool.as_ref().expect("pool just ensured");

        self.context
            .queue
            .write_buffer(&buffers.input, 0, bytemuck::cast_slice(tile));

        let bind_group = self.context.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("ACES Bind Group"),
            layout: &self.aces_bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.edit_uniform_buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: buffers.input.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: buffers.output.as_entire_binding(),
                },
            ],
        });

        let mut encoder = self.context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("ACES Compute Encoder"),
        });
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("ACES Compute Pass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.aces_pipeline);
            pass.set_bind_group(0, &bind_group, &[]);
            let workgroup_count = (pixel_count as u32 + 63) / 64;
            pass.dispatch_workgroups(workgroup_count, 1, 1);
        }
        let bytes = (tile.len() * std::mem::size_of::<f32>()) as u64;
        encoder.copy_buffer_to_buffer(&buffers.output, 0, &buffers.staging, 0, bytes);
        self.context.queue.submit(std::iter::once(encoder.finish()));

        let buffer_slice = buffers.staging.slice(0..bytes);
        let (sender, receiver) = std::sync::mpsc::channel();
        buffer_slice.map_async(wgpu::MapMode::Read, move |result| {
            let _ = sender.send(result);
        });
        self.context
            .device
            .poll(wgpu::PollType::wait())
            .map_err(|e| GpuError::ComputeDispatch(e.to_string()))?;
        receiver
            .recv()
            .map_err(|e| GpuError::ComputeDispatch(e.to_string()))?
            .map_err(|e| GpuError::ComputeDispatch(format!("buffer mapping failed: {e:?}")))?;

        {
            let data = buffer_slice.get_mapped_range();
            tile.copy_from_slice(bytemuck::cast_slice(&data[..bytes as usize]));
        }
        buffers.staging.unmap();
        Ok(())
    }

    /// Develop a viewer-sized scene that stays uploaded between slider ticks.
    ///
    /// Capture One and Lightroom keep the cached RAW/proxy on the GPU and only rerun the
    /// develop kernel when a control moves. `scene_id` identifies the working image; a
    /// matching id skips the upload. Pass `0` when the source is a temporary buffer.
    pub fn process_resident_scene(
        &self,
        src: &[f32],
        dst: &mut [f32],
        edits: &EditUniforms,
        scene_id: u64,
    ) -> Result<(), GpuError> {
        if src.len() != dst.len() || src.len() % 3 != 0 {
            return Err(GpuError::ComputeDispatch(
                "resident scene source and destination must be equal RGB lengths".into(),
            ));
        }
        let pixel_count = src.len() / 3;
        if pixel_count == 0 {
            return Ok(());
        }
        if pixel_count > RESIDENT_SCENE_PIXELS {
            return Err(GpuError::ComputeDispatch(
                "resident scene exceeds one GPU dispatch".into(),
            ));
        }

        self.context
            .queue
            .write_buffer(&self.edit_uniform_buffer, 0, bytemuck::bytes_of(edits));

        let mut resident = self.resident.lock().map_err(|_| {
            GpuError::ComputeDispatch("resident scene lock poisoned".into())
        })?;
        let needs_new = match resident.as_ref() {
            Some(scene) => scene.float_count != src.len(),
            None => true,
        };
        if needs_new {
            *resident = Some(self.create_resident_scene(src.len())?);
        }
        let scene = resident.as_mut().expect("resident scene just ensured");
        let reuse_upload = scene_id != 0 && scene.scene_id == scene_id && scene.float_count == src.len();
        if !reuse_upload {
            self.context
                .queue
                .write_buffer(&scene.input, 0, bytemuck::cast_slice(src));
            scene.scene_id = scene_id;
            scene.float_count = src.len();
        }

        let mut encoder = self.context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("Resident ACES Compute Encoder"),
        });
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("Resident ACES Compute Pass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.aces_pipeline);
            pass.set_bind_group(0, &scene.bind_group, &[]);
            let workgroup_count = (pixel_count as u32 + 63) / 64;
            pass.dispatch_workgroups(workgroup_count, 1, 1);
        }
        let bytes = (src.len() * std::mem::size_of::<f32>()) as u64;
        encoder.copy_buffer_to_buffer(&scene.output, 0, &scene.staging, 0, bytes);
        self.context.queue.submit(std::iter::once(encoder.finish()));

        let buffer_slice = scene.staging.slice(0..bytes);
        let (sender, receiver) = std::sync::mpsc::channel();
        buffer_slice.map_async(wgpu::MapMode::Read, move |result| {
            let _ = sender.send(result);
        });
        self.context
            .device
            .poll(wgpu::PollType::wait())
            .map_err(|e| GpuError::ComputeDispatch(e.to_string()))?;
        receiver
            .recv()
            .map_err(|e| GpuError::ComputeDispatch(e.to_string()))?
            .map_err(|e| GpuError::ComputeDispatch(format!("buffer mapping failed: {e:?}")))?;
        {
            let data = buffer_slice.get_mapped_range();
            dst.copy_from_slice(bytemuck::cast_slice(&data[..bytes as usize]));
        }
        scene.staging.unmap();
        Ok(())
    }

    fn create_resident_scene(&self, float_count: usize) -> Result<ResidentScene, GpuError> {
        let size = (float_count * std::mem::size_of::<f32>()) as u64;
        let input = self.context.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Resident Scene Input"),
            size,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let output = self.context.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Resident Scene Output"),
            size,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let staging = self.context.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Resident Scene Staging"),
            size,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let bind_group = self.context.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Resident ACES Bind Group"),
            layout: &self.aces_bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.edit_uniform_buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: input.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: output.as_entire_binding(),
                },
            ],
        });
        Ok(ResidentScene {
            scene_id: 0,
            float_count,
            input,
            output,
            staging,
            bind_group,
        })
    }

    /// Process an image through the ACES display transform on the GPU (non-tiled version).
    ///
    /// # Arguments
    /// * `input` - Scene-linear AP1 f32 RGB data (3 floats per pixel)
    /// * `gain` - Exposure gain (2^exposure_stops / reference_white)
    /// * `reference_white` - Already included in gain, retained for API compatibility
    ///
    /// # Returns
    /// Display-linear AP1 f32 RGB data, clamped to [0, 1]
    pub fn process_aces(
        &self,
        input: &[f32],
        gain: f32,
        reference_white: f32,
    ) -> Result<Vec<f32>, GpuError> {
        let pixels = u32::try_from(input.len() / 3)
            .map_err(|_| GpuError::ComputeDispatch("too many pixels".into()))?;
        self.process_aces_tiled(input, pixels, 1, gain, reference_white)
    }

    /// Apply only the sRGB transfer function. Input must already use sRGB primaries.
    pub fn encode_srgb_tiled(&self, input: &[f32], width: u32, height: u32) -> Result<Vec<u8>, GpuError> {
        let pixels = width as usize * height as usize;
        if pixels.checked_mul(3) != Some(input.len()) {
            return Err(GpuError::ComputeDispatch("invalid RGB dimensions".into()));
        }
        self.encode_srgb(input)
    }

    /// Encode a single tile to sRGB.
    fn encode_srgb_tile(&self, input: &[f32]) -> Result<Vec<u8>, GpuError> {
        let pixel_count = input.len() / 3;
        if pixel_count == 0 {
            return Ok(Vec::new());
        }

        // Create input buffer
        let input_buffer = self.context.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("sRGB Input Buffer"),
            contents: bytemuck::cast_slice(input),
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        });

        // Create output buffer (packed u32 per pixel)
        let output_buffer = self.context.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("sRGB Output Buffer"),
            size: (pixel_count * std::mem::size_of::<u32>()) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });

        // Create bind group
        let bind_group = self.context.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("sRGB Bind Group"),
            layout: &self.srgb_bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: input_buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: output_buffer.as_entire_binding(),
                },
            ],
        });

        // Create command encoder
        let mut encoder = self.context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("sRGB Compute Encoder"),
        });

        // Dispatch compute shader
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("sRGB Compute Pass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.srgb_pipeline);
            pass.set_bind_group(0, &bind_group, &[]);
            let workgroup_count = (pixel_count as u32 + 63) / 64;
            pass.dispatch_workgroups(workgroup_count, 1, 1);
        }

        // Create staging buffer for readback
        let staging_buffer = self.context.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("sRGB Staging Buffer"),
            size: output_buffer.size(),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });

        encoder.copy_buffer_to_buffer(&output_buffer, 0, &staging_buffer, 0, output_buffer.size());

        // Submit commands
        self.context.queue.submit(std::iter::once(encoder.finish()));

        // Read back results - map_async will block until ready
        let buffer_slice = staging_buffer.slice(..);
        let (sender, receiver) = std::sync::mpsc::channel();
        buffer_slice.map_async(wgpu::MapMode::Read, move |result| {
            let _ = sender.send(result);
        });
        
        // Poll device to make progress on GPU operations
        self.context.device.poll(wgpu::PollType::wait()).map_err(|e| GpuError::ComputeDispatch(e.to_string()))?;
        
        receiver.recv().map_err(|e| GpuError::ComputeDispatch(e.to_string()))?.map_err(|e| {
            GpuError::ComputeDispatch(format!("buffer mapping failed: {:?}", e))
        })?;

        let data = buffer_slice.get_mapped_range();
        let packed: Vec<u32> = bytemuck::cast_slice(&data).to_vec();
        drop(data);
        staging_buffer.unmap();

        // Unpack to RGB bytes
        let mut result = Vec::with_capacity(pixel_count * 3);
        for p in packed {
            result.push((p & 0xFF) as u8);
            result.push(((p >> 8) & 0xFF) as u8);
            result.push(((p >> 16) & 0xFF) as u8);
        }

        Ok(result)
    }

    /// Encode linear sRGB samples to 8-bit sRGB without converting primaries.
    pub fn encode_srgb(&self, input: &[f32]) -> Result<Vec<u8>, GpuError> {
        if input.len() % 3 != 0 {
            return Err(GpuError::ComputeDispatch("incomplete RGB pixel".into()));
        }
        let mut output = Vec::with_capacity(input.len());
        for tile in input.chunks(MAX_PIXELS_PER_TILE * 3) {
            output.extend(self.encode_srgb_tile(tile)?);
        }
        Ok(output)
    }
}
