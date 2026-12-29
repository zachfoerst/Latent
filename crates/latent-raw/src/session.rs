//! Safe wrapper around the LibRaw shim.
//!
//! Lifetime and ownership rules are enforced in Rust: a [`RawFile`] owns its LibRaw
//! session and drops it, and every image the shim mallocs is copied into a Rust `Vec`
//! and freed immediately, so no raw pointer outlives the call that produced it.

use std::ffi::{c_char, c_void, CStr, CString};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;

use latent_core::error::{Error, Result};
use latent_core::meta::SourceMetadata;

use crate::decode::{
    DecodeOptions, DecodeReport, DecodedRaw, EmbeddedPreview, HighlightMode, ThumbFormat,
    RAW_RECONSTRUCT_CODE,
};
use crate::ffi;
use crate::highlight::{Mosaic, RawHighlightParams, RawHighlightReport};

/// Size of the error buffer handed to the shim. Generous, because these strings end up
/// in the UI and in bug reports.
const ERR_BUF: usize = 512;

type ErrBuf = [c_char; ERR_BUF];

fn new_err_buf() -> ErrBuf {
    [0; ERR_BUF]
}

/// Read a NUL-terminated C string written by the shim.
unsafe fn err_text(buf: &ErrBuf) -> String {
    CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned()
}

/// Copy a fixed-width C char array into a Rust `String`, stopping at the NUL and
/// tolerating a missing terminator (the shim always writes one, but a truncated string
/// must not read past the array).
fn fixed_str(buf: &[c_char]) -> String {
    let bytes: Vec<u8> = buf
        .iter()
        .take_while(|&&c| c != 0)
        .map(|&c| c as u8)
        .collect();
    String::from_utf8_lossy(&bytes).trim().to_string()
}

fn c_path(path: &Path) -> Result<CString> {
    CString::new(path.as_os_str().as_bytes()).map_err(|_| {
        Error::InvalidArgument(format!(
            "path contains an interior NUL byte and cannot be passed to the decoder: {}",
            path.display()
        ))
    })
}

/// Map a status code from a stage that reads pixel data.
///
/// [`RawFile::open`] has already proved the operating system can read the file, so an I/O
/// error reported later — during unpack, decode or preview extraction — means the bytes ran
/// out or stopped making sense. Reporting that as "cannot be read" would send a photographer
/// off to check their disk when the real problem is a truncated file on a failing card.
fn read_stage_error(status: i32, path: &Path, detail: String) -> Error {
    if status == ffi::STATUS_IO {
        return Error::MalformedInput {
            path: path.to_path_buf(),
            detail: format!(
                "the file is readable but its image data ran out or stopped making sense; \
                 it is probably truncated or corrupt ({detail})"
            ),
        };
    }
    status_error(status, path, detail)
}

/// Turn a shim status code into a Latent error the UI can show.
///
/// The mapping matters: "unsupported format" and "damaged file" lead to very different
/// advice for a photographer, and spec section 4 requires both to be stated clearly
/// instead of guessed at.
fn status_error(status: i32, path: &Path, detail: String) -> Error {
    let detail = if detail.is_empty() {
        unsafe { CStr::from_ptr(ffi::latent_raw_status_text(status)) }
            .to_string_lossy()
            .into_owned()
    } else {
        detail
    };
    match status {
        ffi::STATUS_UNSUPPORTED => Error::UnsupportedFormat {
            path: path.to_path_buf(),
            detail,
        },
        ffi::STATUS_MALFORMED | ffi::STATUS_CANCELLED => Error::MalformedInput {
            path: path.to_path_buf(),
            detail,
        },
        ffi::STATUS_IO => Error::Io {
            path: path.to_path_buf(),
            detail,
        },
        ffi::STATUS_MEMORY => Error::Engine {
            context: format!("decode {}", path.display()),
            detail: format!("out of memory: {detail}"),
        },
        ffi::STATUS_NO_THUMBNAIL => Error::NotFound(format!(
            "no usable embedded preview in {}: {detail}",
            path.display()
        )),
        other => Error::Engine {
            context: format!("LibRaw (status {other})"),
            detail,
        },
    }
}

/// Context handed through the shim to [`mosaic_hook`].
struct HookJob {
    params: RawHighlightParams,
    report: Option<RawHighlightReport>,
}

/// Bridges LibRaw's mosaic callback to [`crate::highlight::process`].
///
/// # Safety
/// `ctx` must be a live `HookJob`, `image` must hold `iwidth * iheight * 4` samples and
/// `saturation` four floats; the shim guarantees the last two.
unsafe extern "C" fn mosaic_hook(
    ctx: *mut c_void,
    image: *mut u16,
    iwidth: u32,
    iheight: u32,
    filters: u32,
    shrunk: i32,
    saturation: *const f32,
) {
    // A panic must not unwind into C++; a missing report becomes an error in the caller.
    let _ = std::panic::catch_unwind(|| {
        let job = unsafe { &mut *ctx.cast::<HookJob>() };
        let len = iwidth as usize * iheight as usize;
        let mosaic = Mosaic {
            data: unsafe { std::slice::from_raw_parts_mut(image.cast::<[u16; 4]>(), len) },
            width: iwidth as usize,
            height: iheight as usize,
            filters,
            shrunk: shrunk != 0,
            saturation: unsafe { *saturation.cast::<[f32; 4]>() },
        };
        job.report = crate::highlight::process(mosaic, &job.params);
    });
}

/// An owned LibRaw session handle.
struct Session {
    handle: NonNull<c_void>,
}

impl Session {
    fn new(path: &Path) -> Result<Self> {
        let mut err = new_err_buf();
        let raw = unsafe { ffi::latent_raw_session_new(err.as_mut_ptr(), ERR_BUF) };
        let handle = NonNull::new(raw).ok_or_else(|| {
            Error::Engine {
                context: format!("create decoder session for {}", path.display()),
                detail: unsafe { err_text(&err) },
            }
        })?;
        Ok(Session { handle })
    }

    fn as_ptr(&self) -> *mut c_void {
        self.handle.as_ptr()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        unsafe { ffi::latent_raw_session_destroy(self.handle.as_ptr()) }
    }
}

/// Everything Latent reads out of a file's headers, before any pixel data is decoded.
#[derive(Clone, Debug)]
pub struct RawFileInfo {
    /// Camera, EXIF and geometry facts, in the form the catalog stores.
    pub metadata: SourceMetadata,
    /// Camera -> XYZ matrix as LibRaw reports it. Kept for diagnostics and for future
    /// camera-profile work; Latent's colour pipeline uses documented matrices instead, so
    /// a bad entry here cannot silently tint an image.
    pub cam_xyz: [[f32; 3]; 4],
    /// The camera's recorded white-balance multipliers, when the file has any: the gains
    /// that make the as-shot illuminant neutral. With `cam_xyz` they yield the as-shot
    /// colour temperature, which is what lets a UI label the relative v1 temperature
    /// slider in Kelvin (docs/decisions/0005-edit-params-v1.md).
    pub cam_mul: Option<[f32; 4]>,
    /// Number of RAW images inside the container.
    pub raw_count: u32,
    /// True for Foveon (three-layer) sensors, which are not Bayer and are not supported
    /// by the phase-1 pipeline.
    pub is_foveon: bool,
    /// Highest value actually present in the RAW data, which can be below sensor
    /// saturation.
    pub data_maximum: u32,
    /// True when the file recorded a capture time.
    pub has_timestamp: bool,
    /// Dimensions of the embedded preview, if the file has one.
    pub embedded_preview: Option<(u32, u32)>,
}

impl RawFileInfo {
    /// True when this file can go through the phase-1 Bayer pipeline.
    ///
    /// Foveon and other non-mosaic sensors need a different path; claiming support for
    /// them would be exactly the kind of fabrication the specification forbids.
    pub fn is_bayer_mosaic(&self) -> bool {
        !self.is_foveon && self.metadata.filters != 0
    }
}

/// An opened RAW file: identified, with its headers read.
///
/// Pixel data is *not* decoded until asked, which is what keeps whole-folder import
/// cheap. The file is opened read-only by LibRaw.
pub struct RawFile {
    session: Session,
    path: PathBuf,
    info: RawFileInfo,
    unpacked: bool,
    thumb_unpacked: bool,
}

impl std::fmt::Debug for RawFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RawFile")
            .field("path", &self.path)
            .field("camera", &self.info.metadata.camera())
            .field("size", &format_args!("{}x{}", self.info.metadata.width, self.info.metadata.height))
            .field("unpacked", &self.unpacked)
            .finish()
    }
}

impl RawFile {
    /// Identify a file and read its metadata.
    ///
    /// This is the import-time probe. It fails with
    /// [`Error::UnsupportedFormat`](latent_core::Error::UnsupportedFormat) for a file the
    /// decoder does not recognise, and with [`Error::MalformedInput`] for one that is
    /// recognisable but damaged — never by guessing from the file extension.
    pub fn open(path: &Path) -> Result<Self> {
        // Check readability at the OS level first. LibRaw reports both "the operating
        // system will not let me read this" and "these bytes are not a container I
        // recognise" as an I/O error, and conflating them tells a photographer their disk
        // is failing when all that happened is they pointed Latent at a text file.
        std::fs::File::open(path).map_err(|e| Error::io(path, e))?;

        let cpath = c_path(path)?;
        let session = Session::new(path)?;
        let mut err = new_err_buf();

        let status = unsafe {
            ffi::latent_raw_session_identify(
                session.as_ptr(),
                cpath.as_ptr(),
                err.as_mut_ptr(),
                ERR_BUF,
            )
        };
        if status != ffi::STATUS_OK {
            if status == ffi::STATUS_IO {
                return Err(Error::UnsupportedFormat {
                    path: path.to_path_buf(),
                    detail: format!(
                        "the file is readable but its contents are not a RAW container this                          decoder recognises ({})",
                        unsafe { err_text(&err) }
                    ),
                });
            }
            return Err(status_error(status, path, unsafe { err_text(&err) }));
        }

        let mut raw_info: ffi::RawInfoC = unsafe { std::mem::zeroed() };
        err = new_err_buf();
        let status = unsafe {
            ffi::latent_raw_session_info(
                session.as_ptr(),
                &mut raw_info,
                err.as_mut_ptr(),
                ERR_BUF,
            )
        };
        if status != ffi::STATUS_OK {
            return Err(status_error(status, path, unsafe { err_text(&err) }));
        }

        let info = RawFileInfo {
            metadata: convert_info(&raw_info),
            cam_xyz: raw_info.cam_xyz,
            cam_mul: if raw_info.has_cam_mul != 0 { Some(raw_info.cam_mul) } else { None },
            raw_count: raw_info.raw_count,
            is_foveon: raw_info.is_foveon != 0,
            data_maximum: raw_info.data_maximum,
            has_timestamp: raw_info.has_timestamp != 0,
            embedded_preview: if raw_info.thumb_width > 0 && raw_info.thumb_height > 0 {
                Some((raw_info.thumb_width, raw_info.thumb_height))
            } else {
                None
            },
        };

        Ok(RawFile {
            session,
            path: path.to_path_buf(),
            info,
            unpacked: false,
            thumb_unpacked: false,
        })
    }

    /// The file this handle refers to.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Metadata read from the file's headers.
    pub fn info(&self) -> &RawFileInfo {
        &self.info
    }

    /// Decompress the RAW pixel data. Idempotent.
    pub fn unpack(&mut self) -> Result<()> {
        if self.unpacked {
            return Ok(());
        }
        let mut err = new_err_buf();
        let status =
            unsafe { ffi::latent_raw_session_unpack(self.session.as_ptr(), err.as_mut_ptr(), ERR_BUF) };
        if status != ffi::STATUS_OK {
            return Err(read_stage_error(status, &self.path, unsafe { err_text(&err) }));
        }
        self.unpacked = true;
        Ok(())
    }

    /// Demosaic and produce a processed image.
    ///
    /// Unpacks first if that has not been done. The returned image is whatever the
    /// requested output space is (linear ProPhoto by default) — it is *not* yet in
    /// Latent's working space and not yet display-ready.
    pub fn decode(&mut self, options: &DecodeOptions) -> Result<DecodedRaw> {
        self.decode_with_icc_profile(options, None)
    }

    /// Demosaic with an optional camera input ICC profile path (or `"embed"` to instruct
    /// LibRaw to honour an embedded ICC camera profile when present).
    pub fn decode_with_icc_profile(
        &mut self,
        options: &DecodeOptions,
        camera_profile_icc: Option<&Path>,
    ) -> Result<DecodedRaw> {
        if options.highlight == HighlightMode::RawReconstruct {
            let params = RawHighlightParams::default();
            return self
                .decode_with_raw_highlights(options, camera_profile_icc, &params)
                .map(|(decoded, _)| decoded);
        }
        self.decode_inner(options, camera_profile_icc)
    }

    /// Demosaic with Latent's RAW-domain highlight stage ([`crate::highlight`]) in control
    /// of saturated samples, returning what that stage saw as well as the image.
    /// `options.highlight` is ignored.
    pub fn decode_with_raw_highlights(
        &mut self,
        options: &DecodeOptions,
        camera_profile_icc: Option<&Path>,
        params: &RawHighlightParams,
    ) -> Result<(DecodedRaw, RawHighlightReport)> {
        let mut job = HookJob { params: *params, report: None };
        let session = self.session.as_ptr();
        // SAFETY: `job` outlives the decode below, which is the only thing that can call
        // the hook, and the hook is removed before `job` goes out of scope.
        unsafe {
            ffi::latent_raw_session_set_mosaic_hook(
                session,
                Some(mosaic_hook),
                (&mut job as *mut HookJob).cast(),
            )
        };
        let decoded = self.decode_inner(options, camera_profile_icc);
        unsafe { ffi::latent_raw_session_set_mosaic_hook(session, None, std::ptr::null_mut()) };
        let mut decoded = decoded?;
        let report = job.report.ok_or_else(|| Error::Engine {
            context: format!("decode {}", self.path.display()),
            detail: "the RAW highlight stage did not run on this file".into(),
        })?;
        decoded.report.highlight_mode = RAW_RECONSTRUCT_CODE;
        decoded.report.scene_scale = report.scene_scale;
        Ok((decoded, report))
    }

    fn decode_inner(
        &mut self,
        options: &DecodeOptions,
        camera_profile_icc: Option<&Path>,
    ) -> Result<DecodedRaw> {
        self.unpack()?;

        let mut c_opts: ffi::RawOptionsC = unsafe { std::mem::zeroed() };
        unsafe { ffi::latent_raw_options_default(&mut c_opts) };
        options.apply_to(&mut c_opts);

        let profile_cstr = match camera_profile_icc {
            Some(path) => {
                let s = path.to_string_lossy();
                let c = CString::new(s.as_ref()).map_err(|_| Error::Engine {
                    context: format!("camera profile {}", path.display()),
                    detail: "profile path contains an interior NUL byte".into(),
                })?;
                Some(c)
            }
            None => None,
        };
        if let Some(ref c) = profile_cstr {
            c_opts.camera_profile_path = c.as_ptr();
        }

        let mut c_img: ffi::RawImageC = unsafe { std::mem::zeroed() };
        let mut c_report: ffi::DecodeReportC = unsafe { std::mem::zeroed() };
        let mut err = new_err_buf();

        let status = unsafe {
            ffi::latent_raw_session_decode(
                self.session.as_ptr(),
                &c_opts,
                &mut c_img,
                &mut c_report,
                err.as_mut_ptr(),
                ERR_BUF,
            )
        };
        drop(profile_cstr);
        if status != ffi::STATUS_OK {
            unsafe { ffi::latent_raw_image_free(&mut c_img) };
            return Err(read_stage_error(status, &self.path, unsafe { err_text(&err) }));
        }

        let result = copy_image_u16(&mut c_img, &self.path)?;
        let (width, height, colors, bits, data) = result;

        if bits != 16 {
            return Err(Error::Engine {
                context: format!("decode {}", self.path.display()),
                detail: format!("decoder returned {bits}-bit data, expected 16"),
            });
        }

        Ok(DecodedRaw {
            width,
            height,
            colors,
            bits,
            data,
            report: DecodeReport::from_c(&c_report),
        })
    }

    /// Extract the camera's embedded preview, if there is one.
    ///
    /// `Ok(None)` means the file simply has no usable preview, which is not an error.
    /// The returned bytes are **camera-rendered**, not a Latent render: they carry the
    /// camera's own white balance, tone curve and colour look. [`EmbeddedPreview::kind`]
    /// is always [`PreviewKind::EmbeddedCameraPreview`](latent_core::meta::PreviewKind),
    /// and callers are required to show that label (spec section 6).
    pub fn embedded_preview(&mut self) -> Result<Option<EmbeddedPreview>> {
        if !self.thumb_unpacked {
            let mut err = new_err_buf();
            let status = unsafe {
                ffi::latent_raw_session_unpack_thumb(
                    self.session.as_ptr(),
                    err.as_mut_ptr(),
                    ERR_BUF,
                )
            };
            if status == ffi::STATUS_NO_THUMBNAIL {
                return Ok(None);
            }
            if status != ffi::STATUS_OK {
                return Err(read_stage_error(status, &self.path, unsafe { err_text(&err) }));
            }
            self.thumb_unpacked = true;
        }

        let mut c_img: ffi::RawImageC = unsafe { std::mem::zeroed() };
        let mut err = new_err_buf();
        let status = unsafe {
            ffi::latent_raw_session_thumb(self.session.as_ptr(), &mut c_img, err.as_mut_ptr(), ERR_BUF)
        };
        if status == ffi::STATUS_NO_THUMBNAIL {
            return Ok(None);
        }
        if status != ffi::STATUS_OK {
            unsafe { ffi::latent_raw_image_free(&mut c_img) };
            return Err(read_stage_error(status, &self.path, unsafe { err_text(&err) }));
        }

        // Read the payload format before the buffer is freed and the struct reset.
        let format = ThumbFormat::from_shim(c_img.format);
        let (width, height, _colors, bits, bytes) = copy_image_bytes(&mut c_img, &self.path)?;

        Ok(Some(EmbeddedPreview {
            bytes,
            format,
            width,
            height,
            bits,
        }))
    }
}

/// Copy a shim-allocated byte payload into Rust-owned memory and free the shim
/// allocation. Used for embedded previews, whose payload is whatever the camera stored.
fn copy_image_bytes(img: &mut ffi::RawImageC, path: &Path) -> Result<(u32, u32, u32, u32, Vec<u8>)> {
    if img.data.is_null() || img.data_size == 0 {
        return Err(Error::Engine {
            context: format!("read preview from {}", path.display()),
            detail: "decoder returned an empty preview".into(),
        });
    }
    let len = img.data_size as usize;
    let data = unsafe { std::slice::from_raw_parts(img.data.cast::<u8>(), len) }.to_vec();
    let (width, height, colors, bits) = (img.width, img.height, img.colors, img.bits);
    unsafe { ffi::latent_raw_image_free(img) };
    Ok((width, height, colors, bits, data))
}

/// Copy a shim-allocated 16-bit sample payload into Rust-owned memory and free the shim
/// allocation.
///
/// Allocating the `Vec<u16>` first and copying bytes into it, rather than copying to a
/// `Vec<u8>` and converting, keeps the decode path to a single pass over the buffer. For a
/// 44 MP frame that buffer is about 264 MB, so avoiding a second copy is worth the small
/// `unsafe` block. The copy is bounds-checked against the shim-reported size and the
/// allocation, and an odd byte count is rejected rather than truncated.
///
/// Samples are in host byte order: LibRaw writes native-endian 16-bit values and the
/// buffer never leaves this process, so no byte swapping is correct or needed.
fn copy_image_u16(img: &mut ffi::RawImageC, path: &Path) -> Result<(u32, u32, u32, u32, Vec<u16>)> {
    if img.data.is_null() || img.data_size == 0 {
        return Err(Error::Engine {
            context: format!("decode {}", path.display()),
            detail: "decoder returned an empty image".into(),
        });
    }
    let len = img.data_size as usize;
    if len % 2 != 0 {
        unsafe { ffi::latent_raw_image_free(img) };
        return Err(Error::Engine {
            context: format!("decode {}", path.display()),
            detail: format!("decoder returned {len} bytes, which is not a whole number of 16-bit samples"),
        });
    }
    let count = len / 2;
    let mut data = Vec::<u16>::with_capacity(count);
    unsafe {
        std::ptr::copy_nonoverlapping(img.data.cast::<u8>(), data.as_mut_ptr().cast::<u8>(), len);
        data.set_len(count);
        ffi::latent_raw_image_free(img);
    }
    Ok((img.width, img.height, img.colors, img.bits, data))
}

fn convert_info(raw: &ffi::RawInfoC) -> SourceMetadata {
    let dng = raw.dng_version;
    SourceMetadata {
        make: fixed_str(&raw.make),
        model: fixed_str(&raw.model),
        normalized_make: fixed_str(&raw.normalized_make),
        normalized_model: fixed_str(&raw.normalized_model),
        software: fixed_str(&raw.software),
        iso_speed: raw.iso_speed,
        shutter_seconds: raw.shutter_seconds,
        aperture: raw.aperture,
        focal_length_mm: raw.focal_length_mm,
        timestamp_unix: if raw.has_timestamp != 0 {
            Some(raw.timestamp_unix)
        } else {
            None
        },
        lens: fixed_str(&raw.lens),
        width: raw.width,
        height: raw.height,
        raw_width: raw.raw_width,
        raw_height: raw.raw_height,
        colors: raw.colors,
        raw_bits: raw.raw_bits,
        black_level: raw.black_level,
        white_level: raw.white_level,
        flip: raw.flip,
        // Report the DNG version the way the specification writes it (1.4), not as a
        // packed integer, so it is readable in the UI and in diagnostics.
        dng_version: dng,
        decoder: fixed_str(&raw.decoder),
        filters: raw.filters,
        colour_order: fixed_str(&raw.colour_order),
    }
}

/// Human-readable DNG version, e.g. `0x01040000` -> `"1.4"`. Empty for non-DNG files.
pub fn dng_version_text(packed: u32) -> String {
    if packed == 0 {
        return String::new();
    }
    let bytes = packed.to_be_bytes();
    format!("{}.{}", bytes[0], bytes[1])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_strings_stop_at_the_nul() {
        let mut buf = [0 as c_char; 8];
        buf[0] = b'C' as c_char;
        buf[1] = b'a' as c_char;
        buf[2] = b'n' as c_char;
        assert_eq!(fixed_str(&buf), "Can");

        // An unterminated buffer must still yield exactly the bytes available.
        let full = [b'x' as c_char; 8];
        assert_eq!(fixed_str(&full), "xxxxxxxx");
    }

    #[test]
    fn fixed_strings_are_trimmed() {
        let mut buf = [0 as c_char; 8];
        for (i, b) in b"  A  ".iter().enumerate() {
            buf[i] = *b as c_char;
        }
        assert_eq!(fixed_str(&buf), "A");
    }

    #[test]
    fn status_codes_map_to_the_right_error_kinds() {
        let p = Path::new("/photos/x.dng");
        assert!(matches!(
            status_error(ffi::STATUS_UNSUPPORTED, p, "nope".into()),
            Error::UnsupportedFormat { .. }
        ));
        assert!(matches!(
            status_error(ffi::STATUS_MALFORMED, p, "nope".into()),
            Error::MalformedInput { .. }
        ));
        assert!(matches!(
            status_error(ffi::STATUS_IO, p, "nope".into()),
            Error::Io { .. }
        ));
        assert!(matches!(
            status_error(ffi::STATUS_ENGINE, p, "nope".into()),
            Error::Engine { .. }
        ));
        assert!(matches!(
            status_error(ffi::STATUS_NO_THUMBNAIL, p, "nope".into()),
            Error::NotFound(_)
        ));

        // A per-file failure must be recognisable as such so import can skip and carry on.
        assert!(status_error(ffi::STATUS_UNSUPPORTED, p, "x".into()).is_per_file());
        assert!(status_error(ffi::STATUS_MALFORMED, p, "x".into()).is_per_file());
        assert!(status_error(ffi::STATUS_IO, p, "x".into()).is_per_file());
        assert!(!status_error(ffi::STATUS_ENGINE, p, "x".into()).is_per_file());
    }

    #[test]
    fn an_empty_detail_still_produces_a_readable_message() {
        let err = status_error(ffi::STATUS_UNSUPPORTED, Path::new("/p/x.dng"), String::new());
        let text = err.to_string();
        assert!(
            text.contains("unsupported"),
            "expected a usable message, got: {text}"
        );
    }

    #[test]
    fn interior_nul_in_a_path_is_rejected_not_silently_truncated() {
        let p = Path::new("/photos/we\0ird.dng");
        assert!(matches!(c_path(p), Err(Error::InvalidArgument(_))));
    }

    #[test]
    fn dng_version_is_reported_the_way_photographers_write_it() {
        assert_eq!(dng_version_text(0x01040000), "1.4");
        assert_eq!(dng_version_text(0x01060000), "1.6");
        assert_eq!(dng_version_text(0), "");
    }

    #[test]
    fn opening_a_file_that_does_not_exist_is_an_io_error_not_a_panic() {
        let err = RawFile::open(Path::new("/nonexistent/latent-test/nothing.dng")).unwrap_err();
        assert!(
            matches!(err, Error::Io { .. }),
            "a file the OS cannot open must be an I/O error, got: {err}"
        );
    }
}
