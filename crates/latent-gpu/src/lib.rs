//! GPU-accelerated rendering for Latent.
//!
//! EditKernel + ACES RRT/ODT run fused in one compute pass per band. The host still runs
//! Little CMS against the destination display/export profile after a counted clamp.
//!
//! ## Pipeline
//!
//! ```text
//!   scene-linear ACEScg (f32)
//!     |  fused EditKernel + ACES RRT/ODT (wgpu)
//!     v
//!   display-linear AP1 (f32)
//!     |  counted clamp + Little CMS (host)
//!     v
//!   display-referred 8-bit RGB
//! ```

#![deny(missing_docs)]
#![warn(clippy::all)]

mod context;
mod pipeline;
mod shaders;
#[cfg(test)]
mod tests;

pub use context::{GpuContext, GpuError};
pub use pipeline::{EditUniforms, GpuRenderer, RESIDENT_SCENE_PIXELS};
