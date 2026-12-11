//! Tightly packed image buffers.
//!
//! Two representations are enough for phase 1 and they map onto the two halves of the
//! pipeline (spec section 5):
//!
//! * [`ImageRgbF32`] — scene-linear working space (ACEScg / AP1). Values may be
//!   negative or above 1.0; nothing clips them until the display transform runs.
//! * [`ImageRgb8`] — display-referred, already tone mapped and encoded through the
//!   display ICC profile. This is what the UI paints and what PNG/TIFF export starts
//!   from.
//!
//! Both are row-major, tightly packed, 3 samples per pixel, no alpha and no padding.
//! Keeping the layout fixed means the C ABI can hand a pointer plus width/height to
//! Qt with no marshalling copy.

use crate::error::{Error, Result};

/// Samples per pixel for every buffer in this module.
pub const CHANNELS: usize = 3;

/// An 8-bit display-referred RGB image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageRgb8 {
    width: u32,
    height: u32,
    data: Vec<u8>,
}

impl ImageRgb8 {
    /// Allocate a zeroed image of the given geometry.
    pub fn new(width: u32, height: u32) -> Self {
        let data = vec![0u8; (width as usize) * (height as usize) * CHANNELS];
        ImageRgb8 {
            width,
            height,
            data,
        }
    }

    /// Adopt an existing buffer, checking that its length matches the geometry.
    pub fn from_raw(width: u32, height: u32, data: Vec<u8>) -> Result<Self> {
        let expected = (width as usize) * (height as usize) * CHANNELS;
        if data.len() != expected {
            return Err(Error::Geometry(format!(
                "{width}x{height}x{CHANNELS} needs {expected} bytes, got {}",
                data.len()
            )));
        }
        Ok(ImageRgb8 {
            width,
            height,
            data,
        })
    }

    /// Image width in pixels.
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Image height in pixels.
    pub fn height(&self) -> u32 {
        self.height
    }

    /// The packed RGB bytes, length `width * height * 3`.
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    /// Mutable access to the packed RGB bytes.
    pub fn data_mut(&mut self) -> &mut [u8] {
        &mut self.data
    }

    /// Consume the image and return its bytes.
    pub fn into_vec(self) -> Vec<u8> {
        self.data
    }

    /// Pointer to the first byte, for FFI.
    pub fn as_ptr(&self) -> *const u8 {
        self.data.as_ptr()
    }

    /// Total pixel count.
    pub fn pixel_count(&self) -> usize {
        (self.width as usize) * (self.height as usize)
    }

    /// Nearest-neighbour downscale to fit inside `max_edge`, preserving aspect ratio.
    ///
    /// Used only to make a full-size render small enough for a grid cell. It is an
    /// explicitly low-quality resampler: a box/area filter for preview pyramids is a
    /// phase-2 item (spec section 6).
    pub fn downscale_to_fit(&self, max_edge: u32) -> Result<ImageRgb8> {
        let longest = self.width.max(self.height);
        if longest <= max_edge || longest == 0 {
            return Ok(self.clone());
        }
        let scale = f64::from(max_edge) / f64::from(longest);
        let out_w = ((f64::from(self.width) * scale).round() as u32).max(1);
        let out_h = ((f64::from(self.height) * scale).round() as u32).max(1);
        let mut out = ImageRgb8::new(out_w, out_h);
        for y in 0..out_h {
            let sy = ((f64::from(y) * f64::from(self.height)) / f64::from(out_h))
                .floor()
                .min(f64::from(self.height - 1)) as usize;
            for x in 0..out_w {
                let sx = ((f64::from(x) * f64::from(self.width)) / f64::from(out_w))
                    .floor()
                    .min(f64::from(self.width - 1)) as usize;
                let src = (sy * self.width as usize + sx) * CHANNELS;
                let dst = (y as usize * out_w as usize + x as usize) * CHANNELS;
                out.data[dst..dst + CHANNELS].copy_from_slice(&self.data[src..src + CHANNELS]);
            }
        }
        Ok(out)
    }
}

/// A 32-bit float scene-linear RGB image in the working space.
///
/// Values are *not* clipped to [0, 1]: out-of-range scene light is preserved until the
/// display transform deliberately maps it (spec section 5).
#[derive(Clone, Debug)]
pub struct ImageRgbF32 {
    width: u32,
    height: u32,
    data: Vec<f32>,
}

impl ImageRgbF32 {
    /// Allocate a zeroed image of the given geometry.
    pub fn new(width: u32, height: u32) -> Self {
        let data = vec![0f32; (width as usize) * (height as usize) * CHANNELS];
        ImageRgbF32 {
            width,
            height,
            data,
        }
    }

    /// Adopt an existing buffer, checking that its length matches the geometry.
    pub fn from_raw(width: u32, height: u32, data: Vec<f32>) -> Result<Self> {
        let expected = (width as usize) * (height as usize) * CHANNELS;
        if data.len() != expected {
            return Err(Error::Geometry(format!(
                "{width}x{height}x{CHANNELS} needs {expected} floats, got {}",
                data.len()
            )));
        }
        Ok(ImageRgbF32 {
            width,
            height,
            data,
        })
    }

    /// Image width in pixels.
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Image height in pixels.
    pub fn height(&self) -> u32 {
        self.height
    }

    /// The packed float RGB samples.
    pub fn data(&self) -> &[f32] {
        &self.data
    }

    /// Mutable access to the packed float RGB samples.
    pub fn data_mut(&mut self) -> &mut [f32] {
        &mut self.data
    }

    /// Pointer to the first sample, for FFI.
    pub fn as_ptr(&self) -> *const f32 {
        self.data.as_ptr()
    }

    /// Total pixel count.
    pub fn pixel_count(&self) -> usize {
        (self.width as usize) * (self.height as usize)
    }

    /// The sample range actually present, for diagnostics and tests.
    ///
    /// Reporting this is how "we preserved highlights" can be *checked* rather than
    /// asserted: a decode whose max is exactly 1.0 would indicate premature clipping.
    pub fn sample_range(&self) -> (f32, f32) {
        let mut lo = f32::INFINITY;
        let mut hi = f32::NEG_INFINITY;
        for &v in &self.data {
            if v < lo {
                lo = v;
            }
            if v > hi {
                hi = v;
            }
        }
        if lo.is_infinite() {
            return (0.0, 0.0);
        }
        (lo, hi)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn geometry_is_enforced() {
        assert!(ImageRgb8::from_raw(2, 2, vec![0u8; 11]).is_err());
        assert!(ImageRgb8::from_raw(2, 2, vec![0u8; 12]).is_ok());
        assert!(ImageRgbF32::from_raw(2, 2, vec![0f32; 11]).is_err());
        assert!(ImageRgbF32::from_raw(2, 2, vec![0f32; 12]).is_ok());
    }

    #[test]
    fn downscale_preserves_aspect_and_bounds() {
        let mut src = ImageRgb8::new(400, 200);
        for (i, b) in src.data_mut().iter_mut().enumerate() {
            *b = (i % 251) as u8;
        }
        let out = src.downscale_to_fit(100).unwrap();
        assert_eq!((out.width(), out.height()), (100, 50));
        assert_eq!(out.data().len(), 100 * 50 * CHANNELS);
        // An image already smaller than the limit is passed through unchanged.
        let small = ImageRgb8::new(10, 8);
        assert_eq!(small.downscale_to_fit(100).unwrap(), small);
    }

    #[test]
    fn sample_range_reports_unclipped_scene_light() {
        let mut img = ImageRgbF32::new(2, 1);
        img.data_mut().copy_from_slice(&[-0.1, 0.5, 2.0, 0.0, 0.0, 0.0]);
        assert_eq!(img.sample_range(), (-0.1, 2.0));
        assert_eq!(ImageRgbF32::new(0, 0).sample_range(), (0.0, 0.0));
    }
}
