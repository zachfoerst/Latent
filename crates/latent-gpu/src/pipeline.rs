//! GPU rendering pipeline for ACES display transform.

use std::sync::Arc;
use wgpu::util::DeviceExt;

use crate::context::{GpuContext, GpuError};
use crate::shaders;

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
        self.context.device.poll(wgpu::PollType::wait());
        
        receiver.recv().map_err(|e| GpuError::ComputeDispatch(e.to_string()))?.map_err(|e| {
            GpuError::ComputeDispatch(format!("buffer mapping failed: {:?}", e))
        })?;

        let data = buffer_slice.get_mapped_range();
        let result: Vec<f32> = bytemuck::cast_slice(&data).to_vec();
        drop(data);
        staging_buffer.unmap();

        Ok(result)
    }

    /// Encode display-linear AP1 to sRGB 8-bit.
    pub fn encode_srgb(&self, input: &[f32]) -> Result<Vec<u8>, GpuError> {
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
        self.context.device.poll(wgpu::PollType::wait());
        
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
}
