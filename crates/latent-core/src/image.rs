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

    /// Copy out a rectangular region, in pixels.
    pub fn crop(&self, x: u32, y: u32, width: u32, height: u32) -> Result<ImageRgb8> {
        if x + width > self.width || y + height > self.height || width == 0 || height == 0 {
            return Err(Error::Geometry(format!(
                "crop ({x}, {y}, {width}x{height}) lies outside a {}x{} image",
                self.width, self.height
            )));
        }
        let mut out = ImageRgb8::new(width, height);
        let src_stride = self.width as usize * CHANNELS;
        let dst_stride = width as usize * CHANNELS;
        for row in 0..height as usize {
            let from = (y as usize + row) * src_stride + (x as usize) * CHANNELS;
            out.data[row * dst_stride..(row + 1) * dst_stride]
                .copy_from_slice(&self.data[from..from + dst_stride]);
        }
        Ok(out)
    }

    /// Box-filter downscale to `target_width` x `target_height`.
    ///
    /// Used for cached render thumbnails, where nearest-neighbour would alias badly. Each
    /// output pixel averages the whole input box it covers, which is what keeps moire and
    /// colour speckle out of a 300-pixel tile made from a 44-megapixel frame.
    pub fn downscale_box(&self, target_width: u32, target_height: u32) -> Result<ImageRgb8> {
        if target_width == 0 || target_height == 0 {
            return Err(Error::Geometry("cannot downscale to zero".into()));
        }
        if target_width > self.width || target_height > self.height {
            return Err(Error::Geometry(format!(
                "box downscale to {target_width}x{target_height} is an upscale of {}x{}",
                self.width, self.height
            )));
        }
        let mut out = ImageRgb8::new(target_width, target_height);
        for oy in 0..target_height {
            let y0 = (oy as u64 * self.height as u64 / target_height as u64) as usize;
            let y1 = (((oy + 1) as u64) * self.height as u64 / target_height as u64) as usize;
            let y1 = y1.max(y0 + 1).min(self.height as usize);
            for ox in 0..target_width {
                let x0 = (ox as u64 * self.width as u64 / target_width as u64) as usize;
                let x1 = (((ox + 1) as u64) * self.width as u64 / target_width as u64) as usize;
                let x1 = x1.max(x0 + 1).min(self.width as usize);
                let mut acc = [0u32; 3];
                let mut count = 0u32;
                for sy in y0..y1 {
                    let row = sy * self.width as usize;
                    for sx in x0..x1 {
                        let i = (row + sx) * CHANNELS;
                        acc[0] += u32::from(self.data[i]);
                        acc[1] += u32::from(self.data[i + 1]);
                        acc[2] += u32::from(self.data[i + 2]);
                        count += 1;
                    }
                }
                let o = (oy as usize * target_width as usize + ox as usize) * CHANNELS;
                out.data[o] = (acc[0] / count) as u8;
                out.data[o + 1] = (acc[1] / count) as u8;
                out.data[o + 2] = (acc[2] / count) as u8;
            }
        }
        Ok(out)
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
    /// Copy out a rectangular region, in pixels.
    pub fn crop(&self, x: u32, y: u32, width: u32, height: u32) -> Result<ImageRgbF32> {
        if x + width > self.width || y + height > self.height || width == 0 || height == 0 {
            return Err(Error::Geometry(format!(
                "crop ({x}, {y}, {width}x{height}) lies outside a {}x{} image",
                self.width, self.height
            )));
        }
        let mut out = ImageRgbF32::new(width, height);
        let src_stride = self.width as usize * CHANNELS;
        let dst_stride = width as usize * CHANNELS;
        for row in 0..height as usize {
            let from = (y as usize + row) * src_stride + (x as usize) * CHANNELS;
            out.data[row * dst_stride..(row + 1) * dst_stride]
                .copy_from_slice(&self.data[from..from + dst_stride]);
        }
        Ok(out)
    }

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

    /// Box-filter downscale to `target_width` x `target_height`.
    ///
    /// Used for interactive scene-linear previews, where nearest-neighbour would alias
    /// highlights and colour. Each output pixel averages the whole input box it covers.
    pub fn downscale_box(&self, target_width: u32, target_height: u32) -> Result<ImageRgbF32> {
        if target_width == 0 || target_height == 0 {
            return Err(Error::Geometry("cannot downscale to zero".into()));
        }
        if target_width > self.width || target_height > self.height {
            return Err(Error::Geometry(format!(
                "box downscale to {target_width}x{target_height} is an upscale of {}x{}",
                self.width, self.height
            )));
        }
        if target_width == self.width && target_height == self.height {
            return Ok(self.clone());
        }
        let mut out = ImageRgbF32::new(target_width, target_height);
        for oy in 0..target_height {
            let y0 = (oy as u64 * self.height as u64 / target_height as u64) as usize;
            let y1 = (((oy + 1) as u64) * self.height as u64 / target_height as u64) as usize;
            let y1 = y1.max(y0 + 1).min(self.height as usize);
            for ox in 0..target_width {
                let x0 = (ox as u64 * self.width as u64 / target_width as u64) as usize;
                let x1 = (((ox + 1) as u64) * self.width as u64 / target_width as u64) as usize;
                let x1 = x1.max(x0 + 1).min(self.width as usize);
                let mut acc = [0f32; 3];
                let mut count = 0u32;
                for sy in y0..y1 {
                    let row = sy * self.width as usize;
                    for sx in x0..x1 {
                        let i = (row + sx) * CHANNELS;
                        acc[0] += self.data[i];
                        acc[1] += self.data[i + 1];
                        acc[2] += self.data[i + 2];
                        count += 1;
                    }
                }
                let o = (oy as usize * target_width as usize + ox as usize) * CHANNELS;
                let inv = 1.0 / count as f32;
                out.data[o] = acc[0] * inv;
                out.data[o + 1] = acc[1] * inv;
                out.data[o + 2] = acc[2] * inv;
            }
        }
        Ok(out)
    }

    /// Box-filter downscale so the longest edge is at most `max_edge`.
    ///
    /// An image that already fits is returned unchanged. `max_edge` of 0 is rejected.
    pub fn downscale_to_max_edge(&self, max_edge: u32) -> Result<ImageRgbF32> {
        if max_edge == 0 {
            return Err(Error::Geometry("cannot downscale to a zero max edge".into()));
        }
        let longest = self.width.max(self.height);
        if longest <= max_edge || longest == 0 {
            return Ok(self.clone());
        }
        let scale = f64::from(max_edge) / f64::from(longest);
        let out_w = ((f64::from(self.width) * scale).round() as u32).max(1);
        let out_h = ((f64::from(self.height) * scale).round() as u32).max(1);
        self.downscale_box(out_w, out_h)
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
    fn crop_extracts_the_requested_region_and_rejects_out_of_bounds() {
        let mut img = ImageRgbF32::new(4, 3);
        for (i, v) in img.data_mut().iter_mut().enumerate() {
            *v = i as f32;
        }
        let c = img.crop(1, 1, 2, 2).unwrap();
        assert_eq!((c.width(), c.height()), (2, 2));
        // Row 1 of the source starts at sample 12; the crop takes columns 1..3.
        assert_eq!(c.data()[0], 15.0);
        assert_eq!(c.data()[1], 16.0);
        assert_eq!(c.data()[2], 17.0);
        assert!(img.crop(3, 0, 2, 1).is_err(), "crop past the right edge must fail");
        assert!(img.crop(0, 0, 0, 1).is_err(), "zero-width crop must fail");

        let img8 = ImageRgb8::new(4, 3);
        assert!(img8.crop(1, 1, 3, 2).is_ok());
        assert!(img8.crop(1, 1, 4, 3).is_err());
    }

    #[test]
    fn box_downscale_averages_rather_than_samples() {
        // A 4x4 image of alternating black/white columns must downscale to mid grey, not to
        // whichever column nearest-neighbour happened to land on.
        let mut img = ImageRgb8::new(4, 4);
        for y in 0..4 {
            for x in 0..4 {
                let v = if x % 2 == 0 { 0 } else { 255 };
                let i = (y * 4 + x) * 3;
                img.data_mut()[i..i + 3].copy_from_slice(&[v, v, v]);
            }
        }
        let small = img.downscale_box(2, 2).unwrap();
        for v in small.data() {
            assert!(
                (126..=129).contains(v),
                "box filter must average the checker to mid grey, got {v}"
            );
        }
        // Identity size is a copy.
        let same = img.downscale_box(4, 4).unwrap();
        assert_eq!(same.data(), img.data());
        // Upscaling is refused: a thumbnail generator must not invent resolution.
        assert!(img.downscale_box(8, 8).is_err());
        assert!(img.downscale_box(0, 2).is_err());
    }

    #[test]
    fn float_box_downscale_averages_and_caps_the_long_edge() {
        let mut img = ImageRgbF32::new(4, 4);
        for y in 0..4 {
            for x in 0..4 {
                let v = if x % 2 == 0 { 0.0 } else { 2.0 };
                let i = (y * 4 + x) * 3;
                img.data_mut()[i..i + 3].copy_from_slice(&[v, v, v]);
            }
        }
        let small = img.downscale_box(2, 2).unwrap();
        for v in small.data() {
            assert!(
                (0.99..=1.01).contains(v),
                "box filter must average the checker, got {v}"
            );
        }
        let capped = ImageRgbF32::new(40, 20).downscale_to_max_edge(10).unwrap();
        assert_eq!((capped.width(), capped.height()), (10, 5));
        let same = img.downscale_to_max_edge(8).unwrap();
        assert_eq!((same.width(), same.height()), (4, 4));
        assert!(img.downscale_to_max_edge(0).is_err());
    }

    #[test]
    fn sample_range_reports_unclipped_scene_light() {
        let mut img = ImageRgbF32::new(2, 1);
        img.data_mut().copy_from_slice(&[-0.1, 0.5, 2.0, 0.0, 0.0, 0.0]);
        assert_eq!(img.sample_range(), (-0.1, 2.0));
        assert_eq!(ImageRgbF32::new(0, 0).sample_range(), (0.0, 0.0));
    }
}
