//! GPU rendering pipeline for EditKernel and ACES display transform.

use std::sync::Arc;
use wgpu::util::DeviceExt;

use crate::context::{GpuContext, GpuError};
use crate::shaders;
use latent_edit::{EditKernel, EditKernelGpuUniforms, EditParams};

/// Maximum pixels per tile (conservative limit to stay within dispatch workgroup count).
/// 65535 workgroups * 64 threads = ~4M pixels max, but we use 2M for safety.
const MAX_PIXELS_PER_TILE: usize = 2_000_000;

/// GPU-accelerated renderer for EditKernel and the ACES display transform.
pub struct GpuRenderer {
    context: Arc<GpuContext>,
    edit_pipeline: wgpu::ComputePipeline,
    aces_pipeline: wgpu::ComputePipeline,
    srgb_pipeline: wgpu::ComputePipeline,
    edit_bind_group_layout: wgpu::BindGroupLayout,
    aces_bind_group_layout: wgpu::BindGroupLayout,
    srgb_bind_group_layout: wgpu::BindGroupLayout,
}

impl GpuRenderer {
    /// Create a new GPU renderer.
    pub fn new(context: Arc<GpuContext>) -> Result<Self, GpuError> {
        // EditKernel: uniform + input + output
        let edit_bind_group_layout = context.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("EditKernel Bind Group Layout"),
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

        // Create ACES bind group layout
        let aces_bind_group_layout = context.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ACES Bind Group Layout"),
            entries: &[
                // Storage buffer for input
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
                // Storage buffer for output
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

        // Create EditKernel pipeline
        let edit_shader = context.device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("EditKernel Shader"),
            source: wgpu::ShaderSource::Wgsl(shaders::EDIT_KERNEL_SHADER.into()),
        });

        let edit_pipeline_layout = context.device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("EditKernel Pipeline Layout"),
            bind_group_layouts: &[&edit_bind_group_layout],
            push_constant_ranges: &[],
        });

        let edit_pipeline = context.device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("EditKernel Compute Pipeline"),
            layout: Some(&edit_pipeline_layout),
            module: &edit_shader,
            entry_point: Some("main"),
            compilation_options: Default::default(),
            cache: None,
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

        Ok(Self {
            context,
            edit_pipeline,
            aces_pipeline,
            srgb_pipeline,
            edit_bind_group_layout,
            aces_bind_group_layout,
            srgb_bind_group_layout,
        })
    }

    /// Apply the EditKernel on the GPU (scene-linear AP1 RGB interleaved f32).
    ///
    /// Mirrors [`latent_edit::EditKernel::process_scene_row`]: WB 3×3, gain, contrast
    /// power (pivot 0.18), saturation, using the given ACEScg luma coefficients.
    pub fn process_edit_kernel(
        &self,
        input: &[f32],
        wb: [[f32; 3]; 3],
        gain: f32,
        contrast_power: f32,
        saturation: f32,
        luma: [f32; 3],
    ) -> Result<Vec<f32>, GpuError> {
        if input.len() % 3 != 0 {
            return Err(GpuError::ComputeDispatch("incomplete RGB pixel".into()));
        }
        let uniforms = EditKernelGpuUniforms {
            wb_rows: [
                [wb[0][0], wb[0][1], wb[0][2], 0.0],
                [wb[1][0], wb[1][1], wb[1][2], 0.0],
                [wb[2][0], wb[2][1], wb[2][2], 0.0],
            ],
            gain,
            contrast_power,
            saturation,
            luma,
        };
        self.process_edit_kernel_uniforms(input, &uniforms)
    }

    /// Apply EditKernel from sanitised [`EditParams`] and `reference_white`.
    pub fn process_edit_params(
        &self,
        input: &[f32],
        params: &EditParams,
        reference_white: f32,
    ) -> Result<Vec<f32>, GpuError> {
        let uniforms = EditKernel::new(params, reference_white).gpu_uniforms();
        self.process_edit_kernel_uniforms(input, &uniforms)
    }

    /// Apply EditKernel using a pre-packed [`EditKernelGpuUniforms`] buffer.
    pub fn process_edit_kernel_uniforms(
        &self,
        input: &[f32],
        uniforms: &EditKernelGpuUniforms,
    ) -> Result<Vec<f32>, GpuError> {
        if input.len() % 3 != 0 {
            return Err(GpuError::ComputeDispatch("incomplete RGB pixel".into()));
        }
        if input.is_empty() {
            return Ok(Vec::new());
        }
        let mut output = Vec::with_capacity(input.len());
        for tile in input.chunks(MAX_PIXELS_PER_TILE * 3) {
            output.extend(self.process_edit_tile(tile, uniforms)?);
        }
        Ok(output)
    }

    fn process_edit_tile(
        &self,
        input: &[f32],
        uniforms: &EditKernelGpuUniforms,
    ) -> Result<Vec<f32>, GpuError> {
        let pixel_count = input.len() / 3;
        if pixel_count == 0 {
            return Ok(Vec::new());
        }

        let uniform_bytes = uniforms.as_bytes();
        let uniform_buffer = self.context.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("EditKernel Uniforms"),
            contents: &uniform_bytes,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });

        let input_buffer = self.context.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("EditKernel Input"),
            contents: bytemuck::cast_slice(input),
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        });

        let output_buffer = self.context.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("EditKernel Output"),
            size: (input.len() * std::mem::size_of::<f32>()) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });

        let bind_group = self.context.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("EditKernel Bind Group"),
            layout: &self.edit_bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: uniform_buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: input_buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: output_buffer.as_entire_binding(),
                },
            ],
        });

        let mut encoder = self.context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("EditKernel Compute Encoder"),
        });

        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("EditKernel Compute Pass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.edit_pipeline);
            pass.set_bind_group(0, &bind_group, &[]);
            let workgroup_count = (pixel_count as u32 + 63) / 64;
            pass.dispatch_workgroups(workgroup_count, 1, 1);
        }

        let staging_buffer = self.context.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("EditKernel Staging"),
            size: output_buffer.size(),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });

        encoder.copy_buffer_to_buffer(&output_buffer, 0, &staging_buffer, 0, output_buffer.size());
        self.context.queue.submit(std::iter::once(encoder.finish()));

        let buffer_slice = staging_buffer.slice(..);
        let (sender, receiver) = std::sync::mpsc::channel();
        buffer_slice.map_async(wgpu::MapMode::Read, move |result| {
            let _ = sender.send(result);
        });

        self.context.device.poll(wgpu::PollType::wait()).map_err(|e| GpuError::ComputeDispatch(e.to_string()))?;

        receiver.recv().map_err(|e| GpuError::ComputeDispatch(e.to_string()))?.map_err(|e| {
            GpuError::ComputeDispatch(format!("buffer mapping failed: {:?}", e))
        })?;

        let data = buffer_slice.get_mapped_range();
        let result: Vec<f32> = bytemuck::cast_slice(&data).to_vec();
        drop(data);
        staging_buffer.unmap();

        Ok(result)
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

    /// Transform in place, leaving the final clamp to callers collecting clipping stats.
    pub fn process_unclamped(&self, rgb: &mut [f32], gain: f32) -> Result<(), GpuError> {
        if rgb.len() % 3 != 0 {
            return Err(GpuError::ComputeDispatch("incomplete RGB pixel".into()));
        }
        for tile in rgb.chunks_mut(MAX_PIXELS_PER_TILE * 3) {
            // Match CPU sanitisation before upload. WGSL may assume finite arithmetic.
            for value in tile.iter_mut() {
                *value *= gain;
                if !value.is_finite() {
                    *value = if *value > 0.0 { latent_color::aces::HALF_MAX } else { 0.0 };
                }
            }
            tile.copy_from_slice(&self.process_aces_tile(tile)?);
        }
        Ok(())
    }

    /// Process a single tile through the ACES transform.
    fn process_aces_tile(&self, input: &[f32]) -> Result<Vec<f32>, GpuError> {
        let pixel_count = input.len() / 3;
        if pixel_count == 0 {
            return Ok(Vec::new());
        }

        // Create input buffer
        let input_buffer = self.context.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("Input Buffer"),
            contents: bytemuck::cast_slice(input),
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        });

        // Create output buffer
        let output_buffer = self.context.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Output Buffer"),
            size: (input.len() * std::mem::size_of::<f32>()) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });

        // Create bind group
        let bind_group = self.context.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("ACES Bind Group"),
            layout: &self.aces_bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: input_buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: output_buffer.as_entire_binding(),
                },
            ],
        });

        // Create command encoder
        let mut encoder = self.context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("ACES Compute Encoder"),
        });

        // Dispatch compute shader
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

        // Create staging buffer for readback
        let staging_buffer = self.context.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Staging Buffer"),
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
        let result: Vec<f32> = bytemuck::cast_slice(&data).to_vec();
        drop(data);
        staging_buffer.unmap();

        Ok(result)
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
