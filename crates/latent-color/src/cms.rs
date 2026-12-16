//! Colour-managed output through Little CMS 2.
//!
//! This module is the only place in Latent that talks to lcms2, and it does so through a
//! narrow C shim (`cpp/latent_cms_shim.c`) rather than hand-written bindings to lcms2's
//! macro-encoded pixel formats. See the shim header comment for why.
//!
//! ## What is colour managed here, and what is not
//!
//! Little CMS performs the **display transform**: display-referred linear values in the
//! working space are mapped through the display's ICC profile, and the profile's own
//! transfer function produces the encoded bytes the monitor expects. That is real
//! colour management against the actual panel.
//!
//! Little CMS does **not** perform the scene-referred -> display-referred mapping. That
//! step is a tone curve and lives in [`crate::tone`]. The specification is explicit that
//! ACEScg is not a display profile and is not a finished look, so conflating the two
//! would be wrong; they are kept as separate, separately documented stages. A full ACES
//! RRT/ODT with proper gamut mapping is a backlog item, not something phase 1 claims.

use std::ffi::c_void;
use std::ptr::NonNull;

use latent_core::error::{Error, Result};

mod ffi {
    use std::ffi::{c_char, c_void};

    extern "C" {
        pub fn latent_cms_version() -> u32;
        pub fn latent_cms_acescg_icc(
            out_len: *mut usize,
            err: *mut c_char,
            err_len: usize,
        ) -> *mut c_void;
        pub fn latent_cms_srgb_icc(
            out_len: *mut usize,
            err: *mut c_char,
            err_len: usize,
        ) -> *mut c_void;
        pub fn latent_cms_display_p3_icc_from_curve(
            curve16: *const u16,
            entries: u32,
            out_len: *mut usize,
            err: *mut c_char,
            err_len: usize,
        ) -> *mut c_void;
        pub fn latent_cms_adobe_rgb_icc(
            out_len: *mut usize,
            err: *mut c_char,
            err_len: usize,
        ) -> *mut c_void;
        pub fn latent_cms_prophoto_rgb_icc(
            out_len: *mut usize,
            err: *mut c_char,
            err_len: usize,
        ) -> *mut c_void;
        pub fn latent_cms_validate_rgb_profile(
            icc: *const c_void,
            icc_len: usize,
            err: *mut c_char,
            err_len: usize,
        ) -> i32;
        pub fn latent_cms_acescg_display_referred_icc_from_curve(
            curve16: *const u16,
            entries: u32,
            out_len: *mut usize,
            err: *mut c_char,
            err_len: usize,
        ) -> *mut c_void;
        pub fn latent_cms_profile_description(
            icc: *const c_void,
            icc_len: usize,
            buf: *mut c_char,
            buf_len: usize,
        ) -> usize;
        pub fn latent_cms_transform_new(
            src_icc: *const c_void,
            src_len: usize,
            dst_icc: *const c_void,
            dst_len: usize,
            intent: i32,
            src_pixel: i32,
            dst_pixel: i32,
            err: *mut c_char,
            err_len: usize,
        ) -> *mut c_void;
        pub fn latent_cms_transform_apply(
            xform: *mut c_void,
            input: *const c_void,
            output: *mut c_void,
            pixels: u32,
        );
        pub fn latent_cms_transform_destroy(xform: *mut c_void);
        pub fn latent_cms_free(p: *mut c_void);
    }
}

const ERR_BUF: usize = 256;

/// Render intent passed to Little CMS.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum RenderIntent {
    /// Map the source white to the destination white; the usual choice for a display.
    #[default]
    RelativeColorimetric,
    /// Compress the whole gamut to preserve relative differences between colours.
    Perceptual,
    /// Keep absolute colorimetry, including the destination white point.
    AbsoluteColorimetric,
}

impl RenderIntent {
    fn shim_code(self) -> i32 {
        match self {
            RenderIntent::RelativeColorimetric => 0,
            RenderIntent::Perceptual => 1,
            RenderIntent::AbsoluteColorimetric => 2,
        }
    }
}

/// Sample layout of a transform's input or output buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PixelFormat {
    /// 8-bit per channel, already encoded with the profile's transfer function.
    U8,
    /// 16-bit per channel, already encoded.
    U16,
    /// 32-bit float per channel, linear in the profile's own space.
    F32,
}

impl PixelFormat {
    fn shim_code(self) -> i32 {
        match self {
            PixelFormat::U8 => 0,
            PixelFormat::U16 => 1,
            PixelFormat::F32 => 2,
        }
    }

    /// Bytes per channel sample.
    pub fn bytes(self) -> usize {
        match self {
            PixelFormat::U8 => 1,
            PixelFormat::U16 => 2,
            PixelFormat::F32 => 4,
        }
    }
}

/// Where a destination profile came from. Surfaced to the user: rendering against a
/// fallback is not the same as rendering against a measured panel profile, and saying
/// so is part of the "no faking" rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfileSource {
    /// Read from the operating system for the display actually in use.
    Display,
    /// lcms2's built-in sRGB, used because no display profile could be obtained.
    SrgbFallback,
    /// Supplied by the caller, e.g. an export target profile.
    Explicit,
}

impl ProfileSource {
    /// Short label for the UI status bar.
    pub fn label(self) -> &'static str {
        match self {
            ProfileSource::Display => "display ICC profile",
            ProfileSource::SrgbFallback => "sRGB fallback (no display profile available)",
            ProfileSource::Explicit => "explicit output profile",
        }
    }
}

/// An ICC profile plus the description and provenance that should be shown with it.
#[derive(Clone, Debug)]
pub struct IccProfile {
    icc: Vec<u8>,
    description: String,
    source: ProfileSource,
}

impl IccProfile {
    /// Wrap ICC bytes. The description is read back out of the profile via lcms2, so it
    /// cannot disagree with the bytes.
    pub fn from_icc(icc: Vec<u8>, source: ProfileSource) -> Result<Self> {
        if icc.len() < 128 {
            // The ICC header alone is 128 bytes; anything shorter is not a profile.
            return Err(Error::InvalidArgument(format!(
                "ICC profile is only {} bytes, which is shorter than an ICC header",
                icc.len()
            )));
        }
        let description = describe_icc(&icc).unwrap_or_else(|| "(profile has no description)".into());
        Ok(IccProfile {
            icc,
            description,
            source,
        })
    }

    /// Verify through Little CMS that these bytes form a readable RGB ICC profile.
    pub fn validate_rgb(&self) -> Result<()> {
        let mut err = [0i8; ERR_BUF];
        let valid = unsafe {
            ffi::latent_cms_validate_rgb_profile(
                self.icc.as_ptr().cast::<c_void>(),
                self.icc.len(),
                err.as_mut_ptr(),
                ERR_BUF,
            )
        };
        if valid == 0 {
            return Err(Error::InvalidArgument(format!(
                "invalid RGB ICC profile: {}",
                c_str(&err)
            )));
        }
        Ok(())
    }

    /// The raw ICC bytes.
    pub fn icc(&self) -> &[u8] {
        &self.icc
    }

    /// Human-readable profile description, for the UI and diagnostics.
    pub fn description(&self) -> &str {
        &self.description
    }

    /// Where the profile came from.
    pub fn source(&self) -> ProfileSource {
        self.source
    }
}

/// True when an ICC profile carries AToB/BToA lookup-table tags.
///
/// This matters because Little CMS resolves every render intent to the same matrix for
/// "matrix/TRC" (shaper) profiles — there is no gamut map to compress and no white-point
/// difference left to honour once both profiles are in the D50 PCS. Only profiles with
/// lookup tables give perceptual and absolute colorimetric their own distinct behaviour.
/// Reporting an intent as "applied" when it cannot possibly change a pixel would be
/// exactly the kind of false claim the specification rules out, so the profile is inspected
/// and the answer is stated.
pub fn icc_has_lookup_tables(icc: &[u8]) -> bool {
    // Header (128 bytes) then a u32 tag count, then 12-byte tag entries whose first four
    // bytes are the tag signature.
    if icc.len() < 132 {
        return false;
    }
    let tag_count = u32::from_be_bytes([icc[128], icc[129], icc[130], icc[131]]) as usize;
    for i in 0..tag_count {
        let at = 132 + i * 12;
        if at + 4 > icc.len() {
            return false;
        }
        match &icc[at..at + 4] {
            b"A2B0" | b"A2B1" | b"A2B2" | b"B2A0" | b"B2A1" | b"B2A2" => return true,
            _ => {}
        }
    }
    false
}

fn describe_icc(icc: &[u8]) -> Option<String> {
    let mut buf = vec![0u8; 256];
    let n = unsafe {
        ffi::latent_cms_profile_description(
            icc.as_ptr().cast::<c_void>(),
            icc.len(),
            buf.as_mut_ptr().cast(),
            buf.len(),
        )
    };
    if n == 0 {
        return None;
    }
    buf.truncate(n);
    String::from_utf8(buf).ok()
}

/// The linear ACEScg (AP1, D60) working-space profile, built by lcms2.
///
/// Cached per call site rather than globally: it is cheap to build and holding it in a
/// `static` would make the FFI handle lifetime a global concern for no benefit.
pub fn working_space_profile() -> Result<IccProfile> {
    let mut len: usize = 0;
    let mut err = [0i8; ERR_BUF];
    let ptr = unsafe { ffi::latent_cms_acescg_icc(&mut len, err.as_mut_ptr(), ERR_BUF) };
    if ptr.is_null() {
        return Err(Error::engine("build working-space ICC profile", c_str(&err)));
    }
    let icc = unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), len) }.to_vec();
    unsafe { ffi::latent_cms_free(ptr) };
    IccProfile::from_icc(icc, ProfileSource::Explicit)
}

/// The working space expressed as a *display-referred* profile: AP1 primaries and the ACES
/// D60 white point with the sRGB transfer function.
///
/// Pairs with [`DisplayPrecision::Display8`]: Latent encodes tone-mapped values with the
/// sRGB OETF and hands them to lcms2 as 8-bit, which uses lcms2's fast precomputed path
/// instead of its per-sample floating-point curve evaluation (measured 4 ns/pixel vs
/// 70 ns/pixel). Cached because it is immutable and every render needs it.
pub fn working_space_display_referred_profile() -> Result<IccProfile> {
    use std::sync::OnceLock;
    static CACHE: OnceLock<Vec<u8>> = OnceLock::new();

    /// Samples of the sRGB EOTF (device -> linear), the exact inverse of the OETF Latent
    /// encodes with before handing pixels to lcms2.
    const TRC_ENTRIES: usize = 4096;

    fn build() -> Result<Vec<u8>> {
        let curve: Vec<u16> = (0..TRC_ENTRIES)
            .map(|i| {
                let device = i as f32 / (TRC_ENTRIES - 1) as f32;
                let linear = crate::spaces::srgb_eotf(device);
                (linear * 65535.0).round().clamp(0.0, 65535.0) as u16
            })
            .collect();
        let mut len: usize = 0;
        let mut err = [0i8; ERR_BUF];
        let ptr = unsafe {
            ffi::latent_cms_acescg_display_referred_icc_from_curve(
                curve.as_ptr(),
                TRC_ENTRIES as u32,
                &mut len,
                err.as_mut_ptr(),
                ERR_BUF,
            )
        };
        if ptr.is_null() {
            return Err(Error::engine(
                "build display-referred working-space ICC profile",
                c_str(&err),
            ));
        }
        let bytes = unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), len) }.to_vec();
        unsafe { ffi::latent_cms_free(ptr) };
        Ok(bytes)
    }

    // An empty cached value means the one-time build failed; report it every time rather
    // than handing out a bogus profile.
    let icc = CACHE.get_or_init(|| build().unwrap_or_default());
    if icc.is_empty() {
        return build().and_then(|bytes| IccProfile::from_icc(bytes, ProfileSource::Explicit));
    }
    IccProfile::from_icc(icc.clone(), ProfileSource::Explicit)
}

/// Bytes of lcms2's built-in sRGB profile, for embedding in exported files.
pub fn srgb_profile_bytes() -> Result<Vec<u8>> {
    use std::sync::OnceLock;
    static CACHE: OnceLock<Vec<u8>> = OnceLock::new();
    fn build() -> Result<Vec<u8>> {
        let mut len: usize = 0;
        let mut err = [0i8; ERR_BUF];
        let ptr = unsafe { ffi::latent_cms_srgb_icc(&mut len, err.as_mut_ptr(), ERR_BUF) };
        if ptr.is_null() {
            return Err(Error::engine("build sRGB ICC profile for export", c_str(&err)));
        }
        let bytes = unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), len) }.to_vec();
        unsafe { ffi::latent_cms_free(ptr) };
        Ok(bytes)
    }
    let icc = CACHE.get_or_init(|| build().unwrap_or_default());
    if icc.is_empty() {
        return build();
    }
    Ok(icc.clone())
}

/// Bytes of a standard Display P3 ICC profile (D65, P3 primaries, sRGB TRC).
pub fn display_p3_profile_bytes() -> Result<Vec<u8>> {
    use std::sync::OnceLock;
    static CACHE: OnceLock<Vec<u8>> = OnceLock::new();
    const TRC_ENTRIES: usize = 4096;
    fn build() -> Result<Vec<u8>> {
        let curve: Vec<u16> = (0..TRC_ENTRIES)
            .map(|i| {
                let device = i as f32 / (TRC_ENTRIES - 1) as f32;
                let linear = crate::spaces::srgb_eotf(device);
                (linear * 65535.0).round().clamp(0.0, 65535.0) as u16
            })
            .collect();
        let mut len: usize = 0;
        let mut err = [0i8; ERR_BUF];
        let ptr = unsafe {
            ffi::latent_cms_display_p3_icc_from_curve(
                curve.as_ptr(),
                TRC_ENTRIES as u32,
                &mut len,
                err.as_mut_ptr(),
                ERR_BUF,
            )
        };
        if ptr.is_null() {
            return Err(Error::engine("build Display P3 ICC profile", c_str(&err)));
        }
        let bytes = unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), len) }.to_vec();
        unsafe { ffi::latent_cms_free(ptr) };
        Ok(bytes)
    }
    let icc = CACHE.get_or_init(|| build().unwrap_or_default());
    if icc.is_empty() {
        return build();
    }
    Ok(icc.clone())
}

/// Bytes of a standard Adobe RGB (1998) ICC profile (D65, Adobe RGB primaries, gamma 563/256).
pub fn adobe_rgb_profile_bytes() -> Result<Vec<u8>> {
    use std::sync::OnceLock;
    static CACHE: OnceLock<Vec<u8>> = OnceLock::new();
    fn build() -> Result<Vec<u8>> {
        let mut len: usize = 0;
        let mut err = [0i8; ERR_BUF];
        let ptr = unsafe { ffi::latent_cms_adobe_rgb_icc(&mut len, err.as_mut_ptr(), ERR_BUF) };
        if ptr.is_null() {
            return Err(Error::engine("build Adobe RGB ICC profile", c_str(&err)));
        }
        let bytes = unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), len) }.to_vec();
        unsafe { ffi::latent_cms_free(ptr) };
        Ok(bytes)
    }
    let icc = CACHE.get_or_init(|| build().unwrap_or_default());
    if icc.is_empty() {
        return build();
    }
    Ok(icc.clone())
}

/// Bytes of a standard ProPhoto RGB (ROMM) ICC profile (D50, ProPhoto primaries, gamma 1.8).
pub fn prophoto_rgb_profile_bytes() -> Result<Vec<u8>> {
    use std::sync::OnceLock;
    static CACHE: OnceLock<Vec<u8>> = OnceLock::new();
    fn build() -> Result<Vec<u8>> {
        let mut len: usize = 0;
        let mut err = [0i8; ERR_BUF];
        let ptr = unsafe { ffi::latent_cms_prophoto_rgb_icc(&mut len, err.as_mut_ptr(), ERR_BUF) };
        if ptr.is_null() {
            return Err(Error::engine("build ProPhoto RGB ICC profile", c_str(&err)));
        }
        let bytes = unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), len) }.to_vec();
        unsafe { ffi::latent_cms_free(ptr) };
        Ok(bytes)
    }
    let icc = CACHE.get_or_init(|| build().unwrap_or_default());
    if icc.is_empty() {
        return build();
    }
    Ok(icc.clone())
}

/// Output colour profile for full-resolution export (spec §2 / P2-3).
///
/// The same ICC bytes are used for the Little CMS destination transform and embedded in the
/// written file, so the file never claims a different space than it was rendered into.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExportProfile {
    /// IEC 61966-2-1 sRGB (default).
    #[default]
    Srgb,
    /// Display P3 (D65, P3 primaries, sRGB TRC).
    DisplayP3,
    /// Adobe RGB (1998).
    AdobeRgb,
    /// ProPhoto RGB (ROMM), D50, gamma 1.8.
    ProPhotoRgb,
}

impl ExportProfile {
    /// CLI / UI token for this profile.
    pub fn as_str(self) -> &'static str {
        match self {
            ExportProfile::Srgb => "srgb",
            ExportProfile::DisplayP3 => "display-p3",
            ExportProfile::AdobeRgb => "adobe-rgb",
            ExportProfile::ProPhotoRgb => "prophoto",
        }
    }

    /// Parse a CLI / UI token. Accepts common aliases.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "srgb" | "s-rgb" => Some(ExportProfile::Srgb),
            "display-p3" | "displayp3" | "p3" => Some(ExportProfile::DisplayP3),
            "adobe-rgb" | "adobergb" | "adobe" => Some(ExportProfile::AdobeRgb),
            "prophoto" | "prophoto-rgb" | "prophotorgb" | "romm" => {
                Some(ExportProfile::ProPhotoRgb)
            }
            _ => None,
        }
    }

    /// Human-readable label for reports and menus.
    pub fn label(self) -> &'static str {
        match self {
            ExportProfile::Srgb => "sRGB",
            ExportProfile::DisplayP3 => "Display P3",
            ExportProfile::AdobeRgb => "Adobe RGB (1998)",
            ExportProfile::ProPhotoRgb => "ProPhoto RGB",
        }
    }

    /// ICC profile bytes for rendering and embedding.
    pub fn icc_bytes(self) -> Result<Vec<u8>> {
        match self {
            ExportProfile::Srgb => srgb_profile_bytes(),
            ExportProfile::DisplayP3 => display_p3_profile_bytes(),
            ExportProfile::AdobeRgb => adobe_rgb_profile_bytes(),
            ExportProfile::ProPhotoRgb => prophoto_rgb_profile_bytes(),
        }
    }

    /// A [`crate::display::DisplayProfile`] built from this export profile's ICC.
    pub fn display_profile(self) -> Result<crate::display::DisplayProfile> {
        let icc = self.icc_bytes()?;
        crate::display::DisplayProfile::from_icc(icc, ProfileSource::Explicit)
    }
}

/// Version of the Little CMS headers the shim was compiled against, e.g. `(2, 19)`.
///
/// Reported in diagnostics so a machine linked against a different lcms2 can be
/// identified from a bug report.
pub fn lcms_version() -> (u32, u32) {
    let packed = unsafe { ffi::latent_cms_version() };
    ((packed / 1000) % 100, (packed % 1000) / 10)
}

/// A reusable Little CMS transform.
///
/// **Not `Sync`.** An lcms2 transform keeps internal per-transform state and must not be
/// applied concurrently from several threads. Phase 1 renders serially; the tile-parallel
/// renderer in the backlog will need one transform per worker.
pub struct Transform {
    handle: NonNull<c_void>,
    src_format: PixelFormat,
    dst_format: PixelFormat,
    /// What the transform was built from, for diagnostics.
    description: String,
}

impl std::fmt::Debug for Transform {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Transform")
            .field("description", &self.description)
            .field("src_format", &self.src_format)
            .field("dst_format", &self.dst_format)
            .finish_non_exhaustive()
    }
}

impl Transform {
    /// Build a transform.
    ///
    /// `src` defaults to the linear ACEScg working space when `None`; `dst` defaults to
    /// lcms2's built-in sRGB when `None`, which callers must label as a fallback rather
    /// than present as a display-calibrated render.
    pub fn new(
        src: Option<&IccProfile>,
        dst: Option<&IccProfile>,
        intent: RenderIntent,
        src_format: PixelFormat,
        dst_format: PixelFormat,
    ) -> Result<Self> {
        let mut err = [0i8; ERR_BUF];
        let (src_ptr, src_len) = match src {
            Some(p) => (p.icc().as_ptr().cast::<c_void>(), p.icc().len()),
            None => (std::ptr::null(), 0),
        };
        let (dst_ptr, dst_len) = match dst {
            Some(p) => (p.icc().as_ptr().cast::<c_void>(), p.icc().len()),
            None => (std::ptr::null(), 0),
        };

        let raw = unsafe {
            ffi::latent_cms_transform_new(
                src_ptr,
                src_len,
                dst_ptr,
                dst_len,
                intent.shim_code(),
                src_format.shim_code(),
                dst_format.shim_code(),
                err.as_mut_ptr(),
                ERR_BUF,
            )
        };
        let handle = NonNull::new(raw)
            .ok_or_else(|| Error::engine("create colour transform", c_str(&err)))?;

        let description = format!(
            "{} -> {} [{:?}, {:?}->{:?}]",
            src.map(|p| p.description().to_string())
                .unwrap_or_else(|| WORKING_SPACE_DESC.to_string()),
            dst.map(|p| p.description().to_string())
                .unwrap_or_else(|| "sRGB (built-in fallback)".to_string()),
            intent,
            src_format,
            dst_format,
        );

        Ok(Transform {
            handle,
            src_format,
            dst_format,
            description,
        })
    }

    /// What this transform does, in words, for diagnostics.
    pub fn description(&self) -> &str {
        &self.description
    }

    /// Apply the transform to `pixels` RGB triples.
    ///
    /// `input` must hold `pixels * 3` samples of [`Transform::src_format`] and `output`
    /// the same count of [`Transform::dst_format`]. The buffers must not overlap.
    pub fn apply(&self, input: &[u8], output: &mut [u8], pixels: u32) -> Result<()> {
        let need_in = (pixels as usize) * 3 * self.src_format.bytes();
        let need_out = (pixels as usize) * 3 * self.dst_format.bytes();
        if input.len() < need_in {
            return Err(Error::Geometry(format!(
                "transform input buffer is {} bytes, needs at least {need_in} for {pixels} pixels of {:?}",
                input.len(),
                self.src_format
            )));
        }
        if output.len() < need_out {
            return Err(Error::Geometry(format!(
                "transform output buffer is {} bytes, needs at least {need_out} for {pixels} pixels of {:?}",
                output.len(),
                self.dst_format
            )));
        }
        unsafe {
            ffi::latent_cms_transform_apply(
                self.handle.as_ptr(),
                input.as_ptr().cast::<c_void>(),
                output.as_mut_ptr().cast::<c_void>(),
                pixels,
            );
        }
        Ok(())
    }

    /// Apply a 16-bit-input, 8-bit-output transform.
    ///
    /// Samples are in the **host's native byte order**: the transform is built with
    /// `TYPE_RGB_16`, which does not set lcms2's byte-swap flag. Getting this wrong does not
    /// fail loudly — it renders 18% grey as roughly 30% and looks like a broken tone curve —
    /// so the test below pins the convention against the float path, which has no byte-order
    /// ambiguity.
    pub fn apply_u16_to_rgb8(
        &self,
        input: &[u16],
        output: &mut [u8],
        pixels: u32,
    ) -> Result<()> {
        if self.src_format != PixelFormat::U16 || self.dst_format != PixelFormat::U8 {
            return Err(Error::Engine {
                context: "apply_u16_to_rgb8".into(),
                detail: format!(
                    "transform was built for {:?}->{:?}, not U16->U8",
                    self.src_format, self.dst_format
                ),
            });
        }
        let bytes =
            unsafe { std::slice::from_raw_parts(input.as_ptr().cast::<u8>(), input.len() * 2) };
        self.apply(bytes, output, pixels)
    }

    /// Apply the transform to float scene/display-linear input, producing 8-bit encoded
    /// output.
    pub fn apply_f32_to_rgb8(
        &self,
        input: &[f32],
        output: &mut [u8],
        pixels: u32,
    ) -> Result<()> {
        if self.src_format != PixelFormat::F32 || self.dst_format != PixelFormat::U8 {
            return Err(Error::Engine {
                context: "apply_f32_to_rgb8".into(),
                detail: format!(
                    "transform was built for {:?}->{:?}, not F32->U8",
                    self.src_format, self.dst_format
                ),
            });
        }
        let bytes = unsafe {
            std::slice::from_raw_parts(input.as_ptr().cast::<u8>(), input.len() * 4)
        };
        self.apply(bytes, output, pixels)
    }
}

const WORKING_SPACE_DESC: &str = "ACEScg (linear AP1, D60) built-in";

impl Drop for Transform {
    fn drop(&mut self) {
        unsafe { ffi::latent_cms_transform_destroy(self.handle.as_ptr()) }
    }
}

/// Turn a NUL-terminated C string buffer written by the shim into a Rust `String`.
fn c_str(buf: &[i8]) -> String {
    let bytes: Vec<u8> = buf
        .iter()
        .take_while(|&&b| b != 0)
        .map(|&b| b as u8)
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use latent_core::image::ImageRgbF32;

    #[test]
    fn working_space_profile_is_a_real_icc_profile() {
        let p = working_space_profile().expect("lcms2 can build the ACEScg profile");
        assert!(
            p.icc().len() > 128,
            "profile is only {} bytes",
            p.icc().len()
        );
        // ICC magic: "acsp" at offset 36.
        assert_eq!(&p.icc()[36..40], b"acsp");
        // Colour space field at offset 16 must be "RGB ".
        assert_eq!(&p.icc()[16..20], b"RGB ");
    }

    #[test]
    fn lookup_table_detection_reads_the_tag_table() {
        // The built-in ACEScg and sRGB profiles are matrix/TRC profiles built by lcms2
        // itself, so neither can carry AToB tags. This is the case the render-intent note
        // depends on, and it is worth pinning: if lcms2 ever emitted CLUT profiles by
        // default, the note would become wrong.
        let working = working_space_profile().unwrap();
        assert!(
            !icc_has_lookup_tables(working.icc()),
            "the generated ACEScg profile unexpectedly carries lookup tables"
        );
        // A truncated or garbage buffer must not panic or report a false positive.
        assert!(!icc_has_lookup_tables(&[]));
        assert!(!icc_has_lookup_tables(&[0u8; 200]));
        assert!(!icc_has_lookup_tables(&[0u8; 132]));
    }

    #[test]
    fn lcms_reports_a_plausible_version() {
        let (major, minor) = lcms_version();
        assert!(
            (major, minor) >= (2, 12),
            "linked Little CMS {major}.{minor} is older than the 2.12 minimum"
        );
    }

    #[test]
    fn a_neutral_render_is_neutral_through_the_display_transform() {
        // Middle grey in the working space must come out as an R=G=B triple: if the
        // transform introduced a cast, every neutral in every photo would be tinted.
        let working = working_space_profile().unwrap();
        let xform = Transform::new(
            Some(&working),
            None,
            RenderIntent::RelativeColorimetric,
            PixelFormat::F32,
            PixelFormat::U8,
        )
        .expect("transform builds");

        let grey = 0.18f32;
        let input = [grey, grey, grey];
        let mut output = [0u8; 3];
        xform.apply_f32_to_rgb8(&input, &mut output, 1).unwrap();

        let spread = output.iter().max().unwrap() - output.iter().min().unwrap();
        assert!(
            spread <= 1,
            "neutral {grey} became {output:?}; spread {spread} indicates a colour cast"
        );
        // And it must land near sRGB-encoded 18% grey (~118).
        assert!(
            (i32::from(output[0]) - 118).abs() <= 2,
            "18% working-space grey encoded to {}, expected ~118",
            output[0]
        );
    }

    #[test]
    fn transform_is_monotonic_and_clips_at_the_ends() {
        let xform = Transform::new(
            None,
            None,
            RenderIntent::RelativeColorimetric,
            PixelFormat::F32,
            PixelFormat::U8,
        )
        .unwrap();
        let input: Vec<f32> = (0..=100)
            .flat_map(|i| {
                let v = i as f32 / 100.0;
                [v, v, v]
            })
            .collect();
        let mut output = vec![0u8; input.len() / 3 * 3];
        xform.apply_f32_to_rgb8(&input, &mut output, 101).unwrap();

        let mut prev = 0i16;
        for chunk in output.chunks(3) {
            let v = i16::from(chunk[0]);
            assert!(v >= prev, "encoding is not monotonic: {prev} then {v}");
            prev = v;
        }
        assert_eq!(output[0], 0, "black must encode to 0");
        assert_eq!(*output.last().unwrap(), 255, "1.0 must encode to 255");
    }

    #[test]
    fn sixteen_bit_input_uses_native_byte_order_and_agrees_with_the_float_path() {
        // The float path is the reference: it has no byte-order ambiguity. If the 16-bit
        // path disagrees by more than a level, the samples are being read in the wrong
        // byte order.
        let xform = Transform::new(
            None,
            None,
            RenderIntent::RelativeColorimetric,
            PixelFormat::U16,
            PixelFormat::U8,
        )
        .unwrap();

        let grey: u16 = (0.18f64 * 65535.0).round() as u16;
        let input: [u16; 3] = [grey, grey, grey];
        let mut out8 = [0u8; 3];
        xform.apply_u16_to_rgb8(&input, &mut out8, 1).unwrap();

        // Compare against the float path, which has no byte-order ambiguity.
        let xform_f = Transform::new(
            None,
            None,
            RenderIntent::RelativeColorimetric,
            PixelFormat::F32,
            PixelFormat::U8,
        )
        .unwrap();
        let inf = [0.18f32, 0.18, 0.18];
        let mut outf = [0u8; 3];
        xform_f.apply_f32_to_rgb8(&inf, &mut outf, 1).unwrap();

        for c in 0..3 {
            assert!(
                (i32::from(out8[c]) - i32::from(outf[c])).abs() <= 1,
                "16-bit path gave {} but the float path gave {} for 18% grey; the byte order \
                 is probably wrong",
                out8[c],
                outf[c]
            );
        }
        assert!(
            (i32::from(out8[0]) - 118).abs() <= 1,
            "16-bit 18% grey encoded to {}, expected ~118",
            out8[0]
        );

        // Black and white must land exactly on the ends.
        let ends: [u16; 6] = [0, 0, 0, 65535, 65535, 65535];
        let mut endout = [0u8; 6];
        xform.apply_u16_to_rgb8(&ends, &mut endout, 2).unwrap();
        assert_eq!(&endout[..3], &[0, 0, 0]);
        assert_eq!(&endout[3..], &[255, 255, 255]);
    }

    #[test]
    fn buffer_size_mismatches_are_reported_not_overrun() {
        let xform = Transform::new(
            None,
            None,
            RenderIntent::RelativeColorimetric,
            PixelFormat::F32,
            PixelFormat::U8,
        )
        .unwrap();
        let img = ImageRgbF32::new(4, 4);
        let mut out = vec![0u8; 15 * 3];
        // 16 pixels claimed, 15 pixels of output space.
        let err = xform
            .apply_f32_to_rgb8(img.data(), &mut out, 16)
            .unwrap_err();
        assert!(
            matches!(err, Error::Geometry(_)),
            "expected a geometry error, got {err}"
        );
        assert!(
            err.to_string().contains("48"),
            "error should name the required byte count, got: {err}"
        );
    }

    #[test]
    fn garbage_icc_bytes_are_labelled_and_cannot_build_a_transform() {
        // 200 zero bytes clears the length check but is not a profile. It must be
        // accepted as an opaque blob with an honest label, and then rejected by lcms2
        // with a clear message when a transform is actually requested -- never a panic
        // and never a silently "working" render.
        let p = IccProfile::from_icc(vec![0u8; 200], ProfileSource::Explicit)
            .expect("construction only checks the header length");
        assert_eq!(p.description(), "(profile has no description)");

        let err = Transform::new(
            Some(&p),
            None,
            RenderIntent::RelativeColorimetric,
            PixelFormat::F32,
            PixelFormat::U8,
        )
        .unwrap_err();
        assert!(
            matches!(err, Error::Engine { .. }),
            "expected an engine error, got {err}"
        );
        assert!(
            err.to_string().contains("source ICC profile"),
            "error should say which profile was rejected, got: {err}"
        );
    }

    #[test]
    fn too_short_icc_bytes_are_rejected() {
        let err = IccProfile::from_icc(vec![0u8; 10], ProfileSource::Explicit).unwrap_err();
        assert!(matches!(err, Error::InvalidArgument(_)), "got {err}");
        assert!(err.to_string().contains("shorter than an ICC header"));
    }
}
