//! GPU-accelerated rendering for Latent.
//!
//! This crate provides wgpu-based compute shaders for the ACES display transform and
//! edit pipeline, replacing the CPU-bound per-band processing in `latent-color::display`.
//!
//! ## Architecture
//!
//! The GPU renderer processes images in tiles to bound memory usage. Each tile is uploaded
//! to a storage buffer, processed by compute shaders implementing the ACES RRT/ODT and
//! edit operations, then read back and assembled into the final image.
//!
//! ## Pipeline
//!
//! ```text
//!   scene-linear ACEScg (f32)
//!     |  EditKernel (exposure, temperature, tint, contrast, saturation, crop)
//!     v
//!   edited scene-linear (f32)
//!     |  ACES RRT (glow, red modifier, desaturation, c5 spline)
//!     v
//!   OCES (AP0, display-referred nits)
//!     |  ACES ODT front (c9 spline, cinema scaling, dim-surround, ODT desat)
//!     v
//!   display-linear AP1 (f32)
//!     |  sRGB OETF + 8-bit quantization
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
pub use pipeline::GpuRenderer;
