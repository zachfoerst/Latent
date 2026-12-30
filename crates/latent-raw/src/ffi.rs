//! Raw `extern "C"` declarations matching `cpp/latent_raw_shim.cpp`.
//!
//! The `#[repr(C)]` structs below must stay byte-for-byte compatible with the shim's
//! C structs. `layout_sanity` in the test module pins the sizes and offsets, so a change
//! on either side fails a test instead of silently reading the wrong fields.

#![allow(dead_code, missing_docs)]

use std::ffi::{c_char, c_int, c_void};

pub const STR_SMALL: usize = 64;
pub const STR_MED: usize = 128;

pub const STATUS_OK: i32 = 0;
pub const STATUS_UNSUPPORTED: i32 = 1;
pub const STATUS_MALFORMED: i32 = 2;
pub const STATUS_IO: i32 = 3;
pub const STATUS_MEMORY: i32 = 4;
pub const STATUS_ENGINE: i32 = 5;
pub const STATUS_STATE: i32 = 6;
pub const STATUS_NO_THUMBNAIL: i32 = 7;
pub const STATUS_CANCELLED: i32 = 8;

pub const OUTPUT_PROPHOTO_LINEAR: i32 = 4;
pub const OUTPUT_SRGB: i32 = 1;
pub const OUTPUT_ADOBE_RGB: i32 = 2;
pub const OUTPUT_WIDE_GAMUT: i32 = 3;
pub const OUTPUT_XYZ: i32 = 5;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct RawInfoC {
    pub make: [c_char; STR_SMALL],
    pub model: [c_char; STR_SMALL],
    pub normalized_make: [c_char; STR_SMALL],
    pub normalized_model: [c_char; STR_SMALL],
    pub software: [c_char; STR_SMALL],
    pub lens: [c_char; STR_MED],
    pub decoder: [c_char; STR_SMALL],
    /// LibRaw `cdesc`: reported output colour order, NOT the Bayer layout.
    pub colour_order: [c_char; 8],
    pub iso_speed: f32,
    pub shutter_seconds: f32,
    pub aperture: f32,
    pub focal_length_mm: f32,
    pub timestamp_unix: i64,
    pub has_timestamp: c_int,
    pub width: u32,
    pub height: u32,
    pub raw_width: u32,
    pub raw_height: u32,
    pub colors: u32,
    pub raw_bits: u32,
    pub black_level: u32,
    pub white_level: u32,
    pub data_maximum: u32,
    pub flip: u32,
    pub dng_version: u32,
    pub filters: u32,
    pub raw_count: u32,
    pub is_foveon: u32,
    pub cam_xyz: [[f32; 3]; 4],
    pub cam_mul: [f32; 4],
    pub has_cam_mul: i32,
    pub thumb_width: u32,
    pub thumb_height: u32,
    pub thumb_format: u32,
    pub thumb_length: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct RawOptionsC {
    pub output_space: i32,
    pub demosaic_quality: i32,
    pub half_size: i32,
    pub highlight_mode: i32,
    pub use_camera_wb: i32,
    pub no_auto_bright: i32,
    pub four_color_rgb: i32,
    pub user_flip: i32,
    pub bright: f32,
    pub dcb_iterations: i32,
    pub dcb_enhance: i32,
    pub green_matching: i32,
    pub use_camera_matrix: i32,
    pub _pad: i32,
    pub camera_profile_path: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct RawImageC {
    pub width: u32,
    pub height: u32,
    pub colors: u32,
    pub bits: u32,
    pub format: u32,
    pub reserved: u32,
    pub data_size: u64,
    pub data: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct DecodeReportC {
    pub output_space: i32,
    pub demosaic_quality: i32,
    pub half_size: i32,
    pub bits: i32,
    pub colors: i32,
    pub used_camera_matrix: i32,
    pub used_camera_wb: i32,
    pub auto_bright_disabled: i32,
    pub highlight_mode: i32,
    pub used_camera_profile: i32,
    pub gamma_exponent: f32,
    pub gamma_slope: f32,
    pub bright: f32,
    pub _pad: i32,
    pub pixels: u64,
    pub bytes: u64,
}

/// See `latent_raw_mosaic_hook` in the shim.
pub type MosaicHook = unsafe extern "C" fn(
    ctx: *mut c_void,
    image: *mut u16,
    iwidth: u32,
    iheight: u32,
    filters: u32,
    shrunk: i32,
    saturation: *const f32,
);

extern "C" {
    pub fn latent_raw_session_set_mosaic_hook(
        session: *mut c_void,
        hook: Option<MosaicHook>,
        ctx: *mut c_void,
    );
    pub fn latent_raw_libraw_version() -> *const c_char;
    pub fn latent_raw_libraw_version_number() -> i32;
    pub fn latent_raw_camera_count() -> i32;
    pub fn latent_raw_camera_list() -> *const *const c_char;
    pub fn latent_raw_options_default(out: *mut RawOptionsC);
    pub fn latent_raw_session_new(err: *mut c_char, err_len: usize) -> *mut c_void;
    pub fn latent_raw_session_destroy(session: *mut c_void);
    pub fn latent_raw_session_identify(
        session: *mut c_void,
        path: *const c_char,
        err: *mut c_char,
        err_len: usize,
    ) -> i32;
    pub fn latent_raw_session_unpack(
        session: *mut c_void,
        err: *mut c_char,
        err_len: usize,
    ) -> i32;
    pub fn latent_raw_session_unpack_thumb(
        session: *mut c_void,
        err: *mut c_char,
        err_len: usize,
    ) -> i32;
    pub fn latent_raw_session_info(
        session: *mut c_void,
        out: *mut RawInfoC,
        err: *mut c_char,
        err_len: usize,
    ) -> i32;
    pub fn latent_raw_session_decode(
        session: *mut c_void,
        opts: *const RawOptionsC,
        out: *mut RawImageC,
        report: *mut DecodeReportC,
        err: *mut c_char,
        err_len: usize,
    ) -> i32;
    pub fn latent_raw_session_thumb(
        session: *mut c_void,
        out: *mut RawImageC,
        err: *mut c_char,
        err_len: usize,
    ) -> i32;
    pub fn latent_raw_image_free(img: *mut RawImageC);
    pub fn latent_raw_status_text(code: i32) -> *const c_char;
}

#[cfg(test)]
mod layout_sanity {
    use super::*;
    use std::mem::{align_of, offset_of, size_of};

    /// These sizes are derived from the C struct definitions with the platform's natural
    /// alignment. If either side changes, this fails loudly rather than producing a
    /// subtly misread metadata struct.
    #[test]
    fn struct_sizes_and_alignment_match_the_shim() {
        assert_eq!(align_of::<RawInfoC>(), 8);
        // 520 bytes of fixed strings + 4 floats + i64 + i32 + 14 u32 + cam_xyz(48)
        // + cam_mul(16) + i32 + 4 u32, rounded up to the struct's 8-byte alignment.
        assert_eq!(size_of::<RawInfoC>(), 688);
        assert_eq!(size_of::<RawOptionsC>(), 64);
        assert_eq!(size_of::<RawImageC>(), 40);
        assert_eq!(size_of::<DecodeReportC>(), 72);
    }

    #[test]
    fn critical_offsets_are_where_the_shim_puts_them() {
        // Strings occupy the first 520 bytes.
        assert_eq!(offset_of!(RawInfoC, iso_speed), 520);
        assert_eq!(offset_of!(RawInfoC, timestamp_unix), 536);
        assert_eq!(offset_of!(RawInfoC, has_timestamp), 544);
        assert_eq!(offset_of!(RawInfoC, width), 548);
        assert_eq!(offset_of!(RawInfoC, cam_xyz), 604);
        assert_eq!(offset_of!(RawInfoC, cam_mul), 652);
        assert_eq!(offset_of!(RawInfoC, has_cam_mul), 668);
        assert_eq!(offset_of!(RawInfoC, thumb_width), 672);
        assert_eq!(offset_of!(RawImageC, data_size), 24);
        assert_eq!(offset_of!(RawImageC, data), 32);
        assert_eq!(offset_of!(RawOptionsC, bright), 32);
        assert_eq!(offset_of!(RawOptionsC, camera_profile_path), 56);
        assert_eq!(offset_of!(DecodeReportC, pixels), 56);
    }
}
