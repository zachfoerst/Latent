//! GPU rendering pipeline for ACES display transform.

use std::sync::Arc;
use wgpu::util::DeviceExt;

use crate::context::{GpuContext, GpuError};
use crate::shaders;

/// Maximum buffer binding size for GPU operations (128 MB, wgpu limit).
const MAX_BUFFER_BINDING_SIZE: u64 = 128 * 1024 * 1024;

/// Maximum pixels per tile (conservative limit to stay within dispatch workgroup count).
/// 65535 workgroups * 64 threads = ~4M pixels max, but we use 2M for safety.
const MAX_PIXELS_PER_TILE: usize = 2_000_000;
// Input is 3 f32 per pixel; keep the tile inside the storage-buffer binding limit.
const _: () = assert!((MAX_PIXELS_PER_TILE as u64) * 3 * 4 <= MAX_BUFFER_BINDING_SIZE);

/// GPU-accelerated renderer for the ACES display transform.
pub struct GpuRenderer {
    context: Arc<GpuContext>,
    aces_pipeline: wgpu::ComputePipeline,
    srgb_pipeline: wgpu::ComputePipeline,
    aces_bind_group_layout: wgpu::BindGroupLayout,
    srgb_bind_group_layout: wgpu::BindGroupLayout,
}

/// Parameters for the ACES display transform.
#[repr(C)]
#[derive(Copy, Clone, Debug, bytemuck::Pod, bytemuck::Zeroable)]
struct AcesParams {
    gain: f32,
    reference_white: f32,
    _pad0: f32,
    _pad1: f32,
}

impl GpuRenderer {
    /// Create a new GPU renderer.
    pub fn new(context: Arc<GpuContext>) -> Result<Self, GpuError> {
        // Create ACES bind group layout (with params uniform)
        let aces_bind_group_layout = context.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ACES Bind Group Layout"),
            entries: &[
                // Uniform buffer for params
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

        // Create ACES RRT/ODT pipeline
        let aces_shader = context.device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("ACES RRT/ODT Shader"),
            source: wgpu::ShaderSource::Wgsl(shaders::ACES_RRT_ODT_SHADER.into()),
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
            aces_pipeline,
            srgb_pipeline,
            aces_bind_group_layout,
            srgb_bind_group_layout,
        })
    }

    /// Process an image through the ACES display transform on the GPU.
    ///
    /// # Arguments
    /// * `input` - Scene-linear AP1 f32 RGB data (3 floats per pixel)
    /// * `width` - Image width in pixels
    /// * `height` - Image height in pixels
    /// * `gain` - Exposure gain (2^exposure_stops / reference_white)
    /// * `reference_white` - Reference white for exposure normalization
    ///
    /// # Returns
    /// Display-linear AP1 f32 RGB data, clamped to [0, 1]
    pub fn process_aces_tiled(
        &self,
        input: &[f32],
        width: u32,
        height: u32,
        gain: f32,
        reference_white: f32,
    ) -> Result<Vec<f32>, GpuError> {
        let pixel_count = (width as usize) * (height as usize);
        if pixel_count == 0 {
            return Ok(Vec::new());
        }

        // Calculate tile dimensions
        let tile_pixels = MAX_PIXELS_PER_TILE.min(pixel_count);
        let tile_height = (tile_pixels / width as usize).max(1);
        let tile_width = width as usize;

        let mut output = vec![0.0f32; pixel_count * 3];

        // Process in tiles
        for y in (0..height as usize).step_by(tile_height) {
            let tile_h = tile_height.min(height as usize - y);
            let tile_pixel_count = tile_width * tile_h;

            // Extract tile from input
            let mut tile_input = Vec::with_capacity(tile_pixel_count * 3);
            for row in y..y + tile_h {
                let start = row * width as usize * 3;
                let end = start + width as usize * 3;
                tile_input.extend_from_slice(&input[start..end]);
            }

            // Process tile on GPU
            let tile_output = self.process_aces_tile(&tile_input, gain, reference_white)?;

            // Copy tile to output
            for row in y..y + tile_h {
                let src_start = (row - y) * tile_width * 3;
                let dst_start = row * width as usize * 3;
                output[dst_start..dst_start + tile_width * 3]
                    .copy_from_slice(&tile_output[src_start..src_start + tile_width * 3]);
            }
        }

        Ok(output)
    }

    /// Process a single tile through the ACES transform.
    fn process_aces_tile(
        &self,
        input: &[f32],
        gain: f32,
        reference_white: f32,
    ) -> Result<Vec<f32>, GpuError> {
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

        // Create uniform buffer for params
        let params = AcesParams {
            gain,
            reference_white,
            _pad0: 0.0,
            _pad1: 0.0,
        };
        let params_buffer = self.context.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("Params Buffer"),
            contents: bytemuck::cast_slice(&[params]),
            usage: wgpu::BufferUsages::UNIFORM,
        });

        // Create bind group
        let bind_group = self.context.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("ACES Bind Group"),
            layout: &self.aces_bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: params_buffer.as_entire_binding(),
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
        let _ = self.context.device.poll(wgpu::PollType::wait());
        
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
    /// * `reference_white` - Reference white for exposure normalization
    ///
    /// # Returns
    /// Display-linear AP1 f32 RGB data, clamped to [0, 1]
    pub fn process_aces(
        &self,
        input: &[f32],
        gain: f32,
        reference_white: f32,
    ) -> Result<Vec<f32>, GpuError> {
        // For backwards compatibility, assume square image
        let pixel_count = input.len() / 3;
        let width = (pixel_count as f64).sqrt() as u32;
        let height = pixel_count as u32 / width;
        self.process_aces_tiled(input, width, height, gain, reference_white)
    }

    /// Encode display-linear AP1 to sRGB 8-bit (tiled version).
    pub fn encode_srgb_tiled(&self, input: &[f32], width: u32, height: u32) -> Result<Vec<u8>, GpuError> {
        let pixel_count = (width as usize) * (height as usize);
        if pixel_count == 0 {
            return Ok(Vec::new());
        }

        // Calculate tile dimensions
        let tile_pixels = MAX_PIXELS_PER_TILE.min(pixel_count);
        let tile_height = (tile_pixels / width as usize).max(1);
        let tile_width = width as usize;

        let mut output = Vec::with_capacity(pixel_count * 3);

        // Process in tiles
        for y in (0..height as usize).step_by(tile_height) {
            let tile_h = tile_height.min(height as usize - y);
            let tile_pixel_count = tile_width * tile_h;

            // Extract tile from input
            let mut tile_input = Vec::with_capacity(tile_pixel_count * 3);
            for row in y..y + tile_h {
                let start = row * width as usize * 3;
                let end = start + width as usize * 3;
                tile_input.extend_from_slice(&input[start..end]);
            }

            // Process tile on GPU
            let tile_output = self.encode_srgb_tile(&tile_input)?;
            output.extend_from_slice(&tile_output);
        }

        Ok(output)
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
        let _ = self.context.device.poll(wgpu::PollType::wait());
        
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

    /// Encode display-linear AP1 to sRGB 8-bit (non-tiled version for backwards compatibility).
    pub fn encode_srgb(&self, input: &[f32]) -> Result<Vec<u8>, GpuError> {
        // For backwards compatibility, assume square image
        let pixel_count = input.len() / 3;
        let width = (pixel_count as f64).sqrt() as u32;
        let height = pixel_count as u32 / width;
        self.encode_srgb_tiled(input, width, height)
    }
}
