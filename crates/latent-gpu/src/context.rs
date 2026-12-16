//! GPU context initialization and device management.

use std::sync::Arc;

/// Errors from GPU operations.
#[derive(Debug, thiserror::Error)]
pub enum GpuError {
    /// No suitable GPU adapter found.
    #[error("no suitable GPU adapter found: {0}")]
    NoAdapter(#[from] wgpu::RequestAdapterError),
    /// Failed to create GPU device.
    #[error("failed to create GPU device: {0}")]
    DeviceCreation(#[from] wgpu::RequestDeviceError),
    /// Shader compilation failed.
    #[error("shader compilation failed: {0}")]
    ShaderCompilation(String),
    /// Buffer allocation failed.
    #[error("buffer allocation failed: {0}")]
    BufferAllocation(String),
    /// Compute dispatch failed.
    #[error("compute dispatch failed: {0}")]
    ComputeDispatch(String),
}

/// GPU context holding the device, queue, and shared resources.
pub struct GpuContext {
    /// The wgpu device.
    pub device: Arc<wgpu::Device>,
    /// The wgpu queue for submitting commands.
    pub queue: Arc<wgpu::Queue>,
    /// The adapter used to create this context.
    pub adapter: wgpu::Adapter,
}

impl GpuContext {
    /// Create a new GPU context with default settings.
    ///
    /// Requests a discrete GPU if available, falls back to integrated. Uses downlevel
    /// limits so the same path works on iOS Metal and desktop.
    pub async fn new() -> Result<Self, GpuError> {
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: wgpu::Backends::all(),
            ..Default::default()
        });

        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: None,
                force_fallback_adapter: false,
            })
            .await?;

        let limits = wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits());
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("Latent GPU Device"),
                required_features: wgpu::Features::empty(),
                required_limits: limits,
                memory_hints: Default::default(),
                trace: Default::default(),
            })
            .await?;

        Ok(Self {
            device: Arc::new(device),
            queue: Arc::new(queue),
            adapter,
        })
    }

    /// Blocking wrapper around [`Self::new`] for sync call sites (mobile C ABI, CLI).
    pub fn new_blocking() -> Result<Self, GpuError> {
        pollster::block_on(Self::new())
    }

    /// Get adapter info for diagnostics.
    pub fn adapter_info(&self) -> wgpu::AdapterInfo {
        self.adapter.get_info()
    }
}
