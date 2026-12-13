//! GPU-accelerated rendering for Latent.
//!
//! The host applies edits and sends scene-linear AP1 tiles to wgpu.
//! Little CMS converts the returned display-linear AP1 to the destination profile.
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
pub use pipeline::GpuRenderer;
