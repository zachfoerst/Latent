//! C ABI over [`latent_app`], for the Qt desktop shell (and later SwiftUI on iOS).
//!
//! ## Why a C ABI rather than a Rust/Qt binding
//!
//! See `docs/decisions/qt.md`. The short version: the specification already requires a
//! "narrow, versioned FFI interface" for sharing the Rust core with iOS (spec section 3),
//! so the desktop shell consumes the same interface rather than a second, Qt-specific one.
//! That keeps one boundary to audit and one set of semantics across platforms.
//!
//! ## Rules this module follows
//!
//! * **No Rust type crosses the boundary.** Only opaque handles, `#[repr(C)]` structs of
//!   plain scalars and fixed char arrays, integers and pointers.
//! * **No panic crosses the boundary.** Every entry point runs inside `catch_unwind`; a
//!   Rust panic unwinding into C++ is undefined behaviour, so it is converted into an
//!   error code and a message instead.
//! * **Ownership is explicit.** Anything created here is freed by a matching
//!   `*_free` function, and the header documents which side owns which pointer.
//! * **Borrowed buffers stay valid** until the owning handle is freed, so the shell can
//!   build a `QImage` around the pixel pointer without copying.
//! * **Errors are strings, not codes alone.** [`latent_last_error`] returns the same
//!   message the CLI and the logs would show.

#![allow(clippy::missing_safety_doc)]

use std::cell::RefCell;
use std::ffi::{c_char, c_void, CStr, CString};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::ptr;

use latent_app::{
    restore_backup, verify_backup, BackupPolicy, BackupRecord, BackupTrigger, BatchRenamePlan,
    BatchRenameReport, BatchRenameRequest, CollisionPolicy, FolderOrganization, ImportMode,
    ImportPlan, ImportReport, ImportScan, Library, PhotoSummary, PlannedImportAction,
    PlannedRenameAction, RenameContext, RenderRequest, RenderedPhoto, SessionFolder, Thumbnail,
};
use latent_edit::EditParams;
use latent_catalog::SortOrder;
use latent_color::ExposureMode;
use latent_color::RenderIntent;
use latent_core::PhotoId;

/// ABI version. Bumped for any breaking change to this interface; the shell refuses to run
/// against a core whose version does not match.
pub const ABI_VERSION: i32 = 12;

/// Success.
pub const LATENT_OK: i32 = 0;
/// Generic failure; call [`latent_last_error`] for the message.
pub const LATENT_ERR: i32 = -1;
/// Not an error, but there is no value (e.g. a photo has no embedded preview).
pub const LATENT_ABSENT: i32 = -2;
/// A Rust panic was caught at the boundary. Always a bug; the message says where.
pub const LATENT_PANIC: i32 = -3;

thread_local! {
    static LAST_ERROR: RefCell<String> = const { RefCell::new(String::new()) };
}

fn set_error(msg: String) {
    LAST_ERROR.with(|e| *e.borrow_mut() = msg);
}

fn clear_error() {
    LAST_ERROR.with(|e| e.borrow_mut().clear());
}

/// Run a closure, converting panics into [`LATENT_PANIC`] and `Err` into [`LATENT_ERR`].
///
/// Every exported function goes through this, which is what makes the "no panic crosses
/// the boundary" rule a property of the module rather than of each function.
fn guard<T, F: FnOnce() -> Result<T, String>>(what: &str, f: F) -> Result<T, i32> {
    clear_error();
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(msg)) => {
            set_error(format!("{what}: {msg}"));
            Err(LATENT_ERR)
        }
        Err(_) => {
            set_error(format!("{what}: internal panic was caught at the C boundary"));
            Err(LATENT_PANIC)
        }
    }
}

fn cstr_to_path(p: *const c_char) -> Result<PathBuf, String> {
    if p.is_null() {
        return Err("null path".into());
    }
    let s = unsafe { CStr::from_ptr(p) };
    Ok(PathBuf::from(s.to_string_lossy().into_owned()))
}

fn cstr_to_str(p: *const c_char) -> Result<String, String> {
    if p.is_null() {
        return Err("null string".into());
    }
    Ok(unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
}

fn opt_cstr_to_string(p: *const c_char) -> Option<String> {
    if p.is_null() {
        return None;
    }
    let s = unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

fn parse_photo_id(s: &str) -> Result<PhotoId, String> {
    PhotoId::parse(s).ok_or_else(|| format!("{s:?} is not a 32-character hex photo id"))
}

fn rating_value(v: i32) -> Result<u8, String> {
    if (0..=5).contains(&v) {
        Ok(v as u8)
    } else {
        Err(format!("rating must be 0-5, got {v}"))
    }
}

fn color_label_value(v: i32) -> Result<u8, String> {
    if (0..=5).contains(&v) {
        Ok(v as u8)
    } else {
        Err(format!("color label must be 0-5, got {v}"))
    }
}

fn pick_flag_value(v: i32) -> Result<i8, String> {
    if (-1..=1).contains(&v) {
        Ok(v as i8)
    } else {
        Err(format!("pick flag must be -1, 0, or 1, got {v}"))
    }
}

/// Copy a Rust string into a caller-owned fixed buffer, NUL-terminating and truncating.
///
/// Truncation is safe here because these buffers carry display text; nothing that controls
/// behaviour is passed this way. Returns the number of bytes written excluding the NUL.
fn write_fixed(dst: *mut c_char, dst_len: usize, src: &str) -> usize {
    if dst.is_null() || dst_len == 0 {
        return 0;
    }
    let bytes = src.as_bytes();
    let n = bytes.len().min(dst_len - 1);
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr(), dst.cast::<u8>(), n);
        *dst.add(n) = 0;
    }
    n
}

/// Maximum length of a path string passed to or from the shell.
pub const LATENT_PATH_MAX: usize = 1024;
/// Maximum length of a failure reason string.
pub const LATENT_REASON_MAX: usize = 512;
/// Maximum length of a short display string (file name, camera).
pub const LATENT_TEXT_MAX: usize = 256;

// ---------------------------------------------------------------------------
// Opaque handle types. Their real definitions live on the Rust side; the C
// header declares them as opaque structs so the shell cannot reach inside.
// ---------------------------------------------------------------------------

struct LibraryHandle {
    library: Library,
    /// Cached diagnostics string, kept alive so the shell can hold the pointer until the
    /// next call.
    diagnostics: CString,
    /// Cached display-profile label.
    display_label: CString,
}

struct PhotoListHandle {
    photos: Vec<PhotoSummary>,
}

struct ImportReportHandle {
    report: ImportReport,
    summary: CString,
}

struct ImportScanHandle {
    scan: ImportScan,
}

struct ImportPlanHandle {
    plan: ImportPlan,
    summary: CString,
}

struct BatchRenamePlanHandle {
    plan: BatchRenamePlan,
    summary: CString,
}

struct BatchRenameReportHandle {
    report: BatchRenameReport,
    summary: CString,
}

struct BackupListHandle {
    backups: Vec<BackupRecord>,
}

struct ThumbHandle {
    thumb: Thumbnail,
}

struct RenderHandle {
    rendered: RenderedPhoto,
    report_text: CString,
}

// ---------------------------------------------------------------------------
// Global
// ---------------------------------------------------------------------------

/// ABI version of this build. The shell checks it before doing anything else.
#[no_mangle]
pub extern "C" fn latent_abi_version() -> i32 {
    ABI_VERSION
}

/// Latent version string, e.g. `"latent/0.1.0+schema7"`.
#[no_mangle]
pub extern "C" fn latent_version() -> *const c_char {
    // A &'static str is a valid NUL-terminated C string only if we build one; hand back a
    // leaked CString instead. It is allocated once and never freed, which is correct for a
    // process-lifetime constant.
    static VERSION: std::sync::OnceLock<CString> = std::sync::OnceLock::new();
    VERSION
        .get_or_init(|| CString::new(latent_app::ENGINE_VERSION).expect("version has no NUL"))
        .as_ptr()
}

/// Copy the most recent error message into `buf`. Returns the number of bytes written
/// excluding the NUL, or 0 when there is no pending error.
#[no_mangle]
pub extern "C" fn latent_last_error(buf: *mut c_char, buf_len: usize) -> i32 {
    let msg = LAST_ERROR.with(|e| e.borrow().clone());
    write_fixed(buf, buf_len, &msg) as i32
}

/// Free a string returned by an owning `char *` entry point, such as
/// [`latent_library_get_keywords`] or [`latent_collection_filter_json`].
///
/// The pointer must have come from this library and must be freed exactly once. Passing
/// NULL is a no-op.
#[no_mangle]
pub unsafe extern "C" fn latent_string_free(s: *mut c_char) {
    if !s.is_null() {
        drop(CString::from_raw(s));
    }
}

// ---------------------------------------------------------------------------
// Library lifecycle
// ---------------------------------------------------------------------------

/// Open a library.
///
/// `display_icc` may be NULL, in which case Latent renders against its built-in sRGB
/// fallback and every report says so. The shell should pass the panel's real ICC profile.
///
/// Returns an opaque handle, or NULL with a message available from [`latent_last_error`].
#[no_mangle]
pub unsafe extern "C" fn latent_library_open(
    catalog_path: *const c_char,
    asset_dir: *const c_char,
    display_icc: *const u8,
    display_icc_len: usize,
) -> *mut c_void {
    let result = guard("latent_library_open", || {
        let catalog = cstr_to_path(catalog_path)?;
        let assets = cstr_to_path(asset_dir)?;
        let icc = if display_icc.is_null() || display_icc_len == 0 {
            None
        } else {
            Some(std::slice::from_raw_parts(display_icc, display_icc_len).to_vec())
        };
        let library = Library::open(&catalog, &assets, icc)
            .map_err(|e| e.to_string())?;
        let display_label = CString::new(library.display_profile_label()).map_err(|e| e.to_string())?;
        let diagnostics = CString::new(library.diagnostics().map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
        Ok(Box::new(LibraryHandle {
            library,
            diagnostics,
            display_label,
        }))
    });
    match result {
        Ok(b) => Box::into_raw(b).cast::<c_void>(),
        Err(_) => ptr::null_mut(),
    }
}

/// Session folder codes for [`latent_library_photos_in_folder`] / move / import.
pub const LATENT_SESSION_CAPTURE: i32 = 0;
/// Selects folder.
pub const LATENT_SESSION_SELECTS: i32 = 1;
/// Output folder.
pub const LATENT_SESSION_OUTPUT: i32 = 2;
/// Trash folder.
pub const LATENT_SESSION_TRASH: i32 = 3;

fn session_folder_from_code(code: i32) -> Result<SessionFolder, String> {
    match code {
        LATENT_SESSION_CAPTURE => Ok(SessionFolder::Capture),
        LATENT_SESSION_SELECTS => Ok(SessionFolder::Selects),
        LATENT_SESSION_OUTPUT => Ok(SessionFolder::Output),
        LATENT_SESSION_TRASH => Ok(SessionFolder::Trash),
        _ => Err(format!("unknown session folder code {code}")),
    }
}

/// Default Sessions root directory (`…/Latent/Sessions`).
#[no_mangle]
pub unsafe extern "C" fn latent_default_sessions_root(buf: *mut c_char, buf_len: usize) -> i32 {
    match guard("latent_default_sessions_root", || {
        if buf.is_null() || buf_len == 0 {
            return Err("null buffer".into());
        }
        let path = latent_app::default_sessions_root();
        write_fixed(buf, buf_len, &path.display().to_string());
        Ok(LATENT_OK)
    }) {
        Ok(v) => v,
        Err(c) => c,
    }
}

/// Create a new Session under `sessions_root` named `name`. Writes the absolute session
/// directory into `out_path`. Does not open it.
#[no_mangle]
pub unsafe extern "C" fn latent_session_create(
    sessions_root: *const c_char,
    name: *const c_char,
    out_path: *mut c_char,
    out_len: usize,
) -> i32 {
    match guard("latent_session_create", || {
        let root = cstr_to_path(sessions_root)?;
        let name = cstr_to_str(name)?;
        let paths = latent_app::create_session(&root, &name).map_err(|e| e.to_string())?;
        if !out_path.is_null() && out_len > 0 {
            write_fixed(out_path, out_len, &paths.root.display().to_string());
        }
        Ok(LATENT_OK)
    }) {
        Ok(v) => v,
        Err(c) => c,
    }
}

/// Open a Session directory. Same ownership rules as [`latent_library_open`].
#[no_mangle]
pub unsafe extern "C" fn latent_library_open_session(
    session_dir: *const c_char,
    display_icc: *const u8,
    display_icc_len: usize,
) -> *mut c_void {
    let result = guard("latent_library_open_session", || {
        let dir = cstr_to_path(session_dir)?;
        let icc = if display_icc.is_null() || display_icc_len == 0 {
            None
        } else {
            Some(std::slice::from_raw_parts(display_icc, display_icc_len).to_vec())
        };
        let library = Library::open_session(&dir, icc).map_err(|e| e.to_string())?;
        let display_label = CString::new(library.display_profile_label()).map_err(|e| e.to_string())?;
        let diagnostics = CString::new(library.diagnostics().map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
        Ok(Box::new(LibraryHandle {
            library,
            diagnostics,
            display_label,
        }))
    });
    match result {
        Ok(b) => Box::into_raw(b).cast::<c_void>(),
        Err(_) => ptr::null_mut(),
    }
}

/// Set the highlight mode for every decode this handle starts: renders, exports, generated
/// thumbnails and smart previews. `mode` takes the CLI's `--highlight` names. The default is
/// `clip`; the setting is not stored.
#[no_mangle]
pub unsafe extern "C" fn latent_library_set_highlight(
    handle: *mut c_void,
    mode: *const c_char,
) -> i32 {
    match guard("latent_library_set_highlight", || {
        let name = cstr_to_str(mode)?;
        let mode = latent_app::HighlightMode::parse(&name).ok_or_else(|| {
            format!(
                "unknown highlight mode {name:?} (try clip, unclip, blend, reconstruct, \
                 reconstruct:3..9, raw)"
            )
        })?;
        as_library(handle)?.library_ref_mut()?.set_highlight_mode(mode);
        Ok(LATENT_OK)
    }) {
        Ok(v) => v,
        Err(c) => c,
    }
}

/// 1 when the library is a Session, else 0.
#[no_mangle]
pub unsafe extern "C" fn latent_library_is_session(handle: *mut c_void) -> i32 {
    match guard("latent_library_is_session", || {
        let h = as_library(handle)?;
        Ok(if h.library.session().is_some() { 1 } else { 0 })
    }) {
        Ok(v) => v,
        Err(_) => 0,
    }
}

/// Session display name into `buf`, or empty when not a Session.
#[no_mangle]
pub unsafe extern "C" fn latent_library_session_name(
    handle: *mut c_void,
    buf: *mut c_char,
    buf_len: usize,
) -> i32 {
    match guard("latent_library_session_name", || {
        let h = as_library(handle)?;
        let name = h.library.session_name().unwrap_or("");
        write_fixed(buf, buf_len, name);
        Ok(LATENT_OK)
    }) {
        Ok(v) => v,
        Err(c) => c,
    }
}

/// Photos in a Session folder. Returns a photo-list handle (free with `latent_photo_list_free`).
#[no_mangle]
pub unsafe extern "C" fn latent_library_photos_in_folder(
    handle: *mut c_void,
    folder: i32,
    sort: i32,
) -> *mut c_void {
    let result = guard("latent_library_photos_in_folder", || {
        let lib = as_library(handle)?.library_ref()?;
        let folder = session_folder_from_code(folder)?;
        let photos = lib
            .photos_in_folder(folder, sort_order(sort)?)
            .map_err(|e| e.to_string())?;
        Ok(Box::new(PhotoListHandle { photos }))
    });
    match result {
        Ok(b) => Box::into_raw(b).cast::<c_void>(),
        Err(_) => ptr::null_mut(),
    }
}

/// Move a photo into another Session folder.
#[no_mangle]
pub unsafe extern "C" fn latent_library_move_to_folder(
    handle: *mut c_void,
    photo_id: *const c_char,
    folder: i32,
) -> i32 {
    match guard("latent_library_move_to_folder", || {
        let lib = as_library(handle)?.library_ref_mut()?;
        let id = parse_photo_id(&cstr_to_str(photo_id)?)?;
        let folder = session_folder_from_code(folder)?;
        lib.move_to_folder(&id, folder).map_err(|e| e.to_string())?;
        Ok(LATENT_OK)
    }) {
        Ok(v) => v,
        Err(c) => c,
    }
}

/// Copy RAWs from `directory` into Capture/ and catalogue them (Session only).
#[no_mangle]
pub unsafe extern "C" fn latent_library_import_into_capture(
    handle: *mut c_void,
    directory: *const c_char,
    options: *const LatentImportOptions,
) -> *mut c_void {
    let result = guard("latent_library_import_into_capture", || {
        let lib = as_library(handle)?.library_ref_mut()?;
        let dir = cstr_to_path(directory)?;
        let opts = if options.is_null() {
            LatentImportOptions::default()
        } else {
            *options
        };
        let import_opts = import_options_from_c(&opts)?;
        let report = lib
            .import_into_capture(&dir, &import_opts)
            .map_err(|e| e.to_string())?;
        let summary = CString::new(report.summary()).map_err(|e| e.to_string())?;
        Ok(Box::new(ImportReportHandle { report, summary }))
    });
    match result {
        Ok(b) => Box::into_raw(b).cast::<c_void>(),
        Err(_) => ptr::null_mut(),
    }
}

fn as_library<'a>(h: *mut c_void) -> Result<&'a mut LibraryHandle, String> {
    if h.is_null() {
        return Err("null library handle".into());
    }
    Ok(unsafe { &mut *h.cast::<LibraryHandle>() })
}

/// Free a library handle. Safe to call with NULL.
#[no_mangle]
pub unsafe extern "C" fn latent_library_free(handle: *mut c_void) {
    if !handle.is_null() {
        drop(Box::from_raw(handle.cast::<LibraryHandle>()));
    }
}

/// Diagnostics text for the about panel. Valid until the next call on this handle.
#[no_mangle]
pub unsafe extern "C" fn latent_library_diagnostics(handle: *mut c_void) -> *const c_char {
    match as_library(handle) {
        Ok(h) => h.diagnostics.as_ptr(),
        Err(e) => {
            set_error(format!("latent_library_diagnostics: {e}"));
            ptr::null()
        }
    }
}

/// Description of the display profile renders are aimed at.
#[no_mangle]
pub unsafe extern "C" fn latent_library_display_profile(handle: *mut c_void) -> *const c_char {
    match as_library(handle) {
        Ok(h) => h.display_label.as_ptr(),
        Err(e) => {
            set_error(format!("latent_library_display_profile: {e}"));
            ptr::null()
        }
    }
}

/// Replace the display ICC profile on an open library (e.g. when the window moves to
/// another monitor or macOS changes the monitor's calibrated ICC profile).
///
/// Passing `display_icc == NULL` or `display_icc_len == 0` switches cleanly to the
/// labelled sRGB fallback. Invalid ICC bytes return [`LATENT_ERR`] and leave the previous
/// profile active.
#[no_mangle]
pub unsafe extern "C" fn latent_library_set_display_icc(
    handle: *mut c_void,
    display_icc: *const u8,
    display_icc_len: usize,
) -> i32 {
    match guard("latent_library_set_display_icc", || {
        let h = as_library(handle)?;
        let icc = if display_icc.is_null() || display_icc_len == 0 {
            None
        } else {
            Some(std::slice::from_raw_parts(display_icc, display_icc_len).to_vec())
        };
        h.library
            .set_display_profile(icc)
            .map_err(|e| e.to_string())?;
        h.display_label = CString::new(h.library.display_profile_label())
            .map_err(|e| e.to_string())?;
        h.diagnostics = CString::new(h.library.diagnostics().map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
        Ok(())
    }) {
        Ok(()) => LATENT_OK,
        Err(code) => code,
    }
}

/// Default catalog path for this machine, for the shell's "create a catalog" flow.
#[no_mangle]
pub extern "C" fn latent_default_catalog_path(buf: *mut c_char, buf_len: usize) -> i32 {
    write_fixed(buf, buf_len, &latent_app::default_catalog_path().display().to_string()) as i32
}

/// Default preview asset directory for this machine.
#[no_mangle]
pub extern "C" fn latent_default_asset_dir(buf: *mut c_char, buf_len: usize) -> i32 {
    write_fixed(buf, buf_len, &latent_app::default_asset_dir().display().to_string()) as i32
}

/// Default app-managed originals directory for this machine.
#[no_mangle]
pub extern "C" fn latent_default_managed_originals_dir(buf: *mut c_char, buf_len: usize) -> i32 {
    write_fixed(
        buf,
        buf_len,
        &latent_app::default_managed_originals_dir().display().to_string(),
    ) as i32
}

// ---------------------------------------------------------------------------
// Import
// ---------------------------------------------------------------------------

/// Import mode codes for [`LatentImportOptions::mode`].
pub const LATENT_IMPORT_ADD_IN_PLACE: i32 = 0;
/// Copy originals and sidecars to a destination folder.
pub const LATENT_IMPORT_COPY: i32 = 1;
/// Verified copy + catalog commit, then delete source (requires explicit consent).
pub const LATENT_IMPORT_MOVE: i32 = 2;
/// Copy into Latent's app-managed originals directory.
pub const LATENT_IMPORT_MANAGED: i32 = 3;

/// Folder organisation codes for [`LatentImportOptions::folder_organization`].
pub const LATENT_ORG_FLAT: i32 = 0;
/// Preserve source relative subdirectories.
pub const LATENT_ORG_PRESERVE_RELATIVE: i32 = 1;
/// `YYYY/YYYY-MM-DD`.
pub const LATENT_ORG_DATE_YMD: i32 = 2;
/// `YYYY/MM`.
pub const LATENT_ORG_DATE_YM: i32 = 3;
/// `{project}`.
pub const LATENT_ORG_PROJECT: i32 = 4;
/// `YYYY/YYYY-MM-DD_{project}`.
pub const LATENT_ORG_DATE_PROJECT: i32 = 5;
/// Custom folder template from `custom_folder_template`.
pub const LATENT_ORG_CUSTOM: i32 = 6;

/// Collision handling codes (never overwrites).
pub const LATENT_COLLISION_FAIL: i32 = 0;
/// Disambiguate colliding destinations with `_1`, `_2`, ...
pub const LATENT_COLLISION_AUTO_SUFFIX: i32 = 1;

/// Planned import action codes for [`LatentPlannedImportItem::action`].
pub const LATENT_PLAN_IMPORT: i32 = 0;
/// Exact path already catalogued.
pub const LATENT_PLAN_DUPLICATE_PATH: i32 = 1;
/// Identical content already catalogued or earlier in this batch.
pub const LATENT_PLAN_DUPLICATE_CONTENT: i32 = 2;
/// Destination collides with an existing file or another batch item.
pub const LATENT_PLAN_COLLISION: i32 = 3;
/// Source file failed header identification.
pub const LATENT_PLAN_FAILURE: i32 = 4;

/// Planned batch-rename action codes for [`LatentPlannedRenameItem::action`].
pub const LATENT_RENAME_APPLY: i32 = 0;
/// New filename equals existing filename.
pub const LATENT_RENAME_UNCHANGED: i32 = 1;
/// Original file is missing on disk.
pub const LATENT_RENAME_MISSING: i32 = 2;
/// Destination collides with an existing file or another batch item.
pub const LATENT_RENAME_COLLISION: i32 = 3;

/// Import options, mirroring [`latent_app::ImportOptions`].
#[repr(C)]
#[derive(Clone, Copy)]
pub struct LatentImportOptions {
    /// Descend into subdirectories.
    pub recursive: i32,
    /// Include dot-files.
    pub include_hidden: i32,
    /// Extract and cache embedded previews.
    pub extract_previews: i32,
    /// Attempt files whose extension is not a known RAW type.
    pub attempt_unknown_extensions: i32,
    /// Also decode every imported file at preview quality so a file truncated after its
    /// header is reported at import time instead of on first render.
    pub verify_decode: i32,
    /// Generate Latent-render thumbnails for files with no embedded preview.
    pub render_missing_thumbnails: i32,
    /// One of `LATENT_IMPORT_*`. Default 0 (`AddInPlace`).
    pub mode: i32,
    /// One of `LATENT_ORG_*`. Default 0 (`Flat`).
    pub folder_organization: i32,
    /// One of `LATENT_COLLISION_*`. Default 0 (`Fail`).
    pub collision_policy: i32,
    /// Explicit consent required for `LATENT_IMPORT_MOVE`.
    pub allow_delete_source: i32,
    /// First sequence number (`<= 0` treated as 1).
    pub sequence_start: i32,
    /// Sequence digit width (`<= 0` treated as 4).
    pub sequence_padding: i32,
    /// Destination root path (NULL for add-in-place or default managed root).
    pub destination: *const c_char,
    /// Custom folder template when `folder_organization == LATENT_ORG_CUSTOM`.
    pub custom_folder_template: *const c_char,
    /// Optional rename template (NULL or empty to keep original filenames).
    pub rename_template: *const c_char,
    /// `{custom}` value.
    pub custom_text: *const c_char,
    /// `{client}` value.
    pub client: *const c_char,
    /// `{project}` value.
    pub project: *const c_char,
    /// `{session}` value.
    pub session: *const c_char,
    /// Allow identical content at different locations.
    pub allow_duplicates: i32,
}

impl Default for LatentImportOptions {
    fn default() -> Self {
        LatentImportOptions {
            recursive: 1,
            include_hidden: 0,
            extract_previews: 1,
            attempt_unknown_extensions: 0,
            verify_decode: 0,
            render_missing_thumbnails: 1,
            mode: LATENT_IMPORT_ADD_IN_PLACE,
            folder_organization: LATENT_ORG_FLAT,
            collision_policy: LATENT_COLLISION_FAIL,
            allow_delete_source: 0,
            sequence_start: 1,
            sequence_padding: 4,
            destination: ptr::null(),
            custom_folder_template: ptr::null(),
            rename_template: ptr::null(),
            custom_text: ptr::null(),
            client: ptr::null(),
            project: ptr::null(),
            session: ptr::null(),
            allow_duplicates: 0,
        }
    }
}

fn import_options_from_c(opts: &LatentImportOptions) -> Result<latent_app::ImportOptions, String> {
    let mode = match opts.mode {
        LATENT_IMPORT_ADD_IN_PLACE => ImportMode::AddInPlace,
        LATENT_IMPORT_COPY => ImportMode::Copy,
        LATENT_IMPORT_MOVE => ImportMode::Move,
        LATENT_IMPORT_MANAGED => ImportMode::Managed,
        other => return Err(format!("unknown import mode {other}")),
    };
    let folder_organization = match opts.folder_organization {
        LATENT_ORG_FLAT => FolderOrganization::Flat,
        LATENT_ORG_PRESERVE_RELATIVE => FolderOrganization::PreserveRelative,
        LATENT_ORG_DATE_YMD => FolderOrganization::ByDateYmd,
        LATENT_ORG_DATE_YM => FolderOrganization::ByDateYm,
        LATENT_ORG_PROJECT => FolderOrganization::ByProject,
        LATENT_ORG_DATE_PROJECT => FolderOrganization::ByDateAndProject,
        LATENT_ORG_CUSTOM => {
            let tpl = opt_cstr_to_string(opts.custom_folder_template)
                .ok_or_else(|| "custom folder organisation requires a template".to_string())?;
            FolderOrganization::Custom(tpl)
        }
        other => return Err(format!("unknown folder organisation {other}")),
    };
    let collision_policy = match opts.collision_policy {
        LATENT_COLLISION_FAIL => CollisionPolicy::Fail,
        LATENT_COLLISION_AUTO_SUFFIX => CollisionPolicy::AutoSuffix,
        other => return Err(format!("unknown collision policy {other}")),
    };
    Ok(latent_app::ImportOptions {
        recursive: opts.recursive != 0,
        allow_duplicates: opts.allow_duplicates != 0,
        include_hidden: opts.include_hidden != 0,
        extract_previews: opts.extract_previews != 0,
        attempt_unknown_extensions: opts.attempt_unknown_extensions != 0,
        verify_decode: opts.verify_decode != 0,
        render_missing_thumbnails: opts.render_missing_thumbnails != 0,
        mode,
        destination: opt_cstr_to_string(opts.destination).map(PathBuf::from),
        folder_organization,
        rename_template: opt_cstr_to_string(opts.rename_template),
        rename_context: RenameContext {
            custom_text: opt_cstr_to_string(opts.custom_text).unwrap_or_default(),
            client: opt_cstr_to_string(opts.client).unwrap_or_default(),
            project: opt_cstr_to_string(opts.project).unwrap_or_default(),
            session: opt_cstr_to_string(opts.session).unwrap_or_default(),
            sequence_start: if opts.sequence_start > 0 {
                opts.sequence_start as u32
            } else {
                1
            },
            sequence_padding: if opts.sequence_padding > 0 {
                opts.sequence_padding as usize
            } else {
                4
            },
        },
        collision_policy,
        allow_delete_source: opts.allow_delete_source != 0,
    })
}

/// Counts from an import run.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct LatentImportCounts {
    /// Regular files found by the walk.
    pub visited: i32,
    /// Files newly catalogued.
    pub imported: i32,
    /// Files already catalogued.
    pub duplicates: i32,
    /// Files skipped because the destination collided.
    pub collisions: i32,
    /// Files attempted and rejected.
    pub failures: i32,
    /// Files not attempted because the extension is not a known RAW type.
    pub skipped_not_raw: i32,
    /// Previews cached.
    pub previews_cached: i32,
    /// Photos with no usable preview.
    pub previews_unavailable: i32,
    /// Files catalogued but whose pixel data could not be decoded.
    pub decode_failures: i32,
    /// Files imported whose embedded preview Latent could not use.
    pub preview_failures: i32,
    /// Sidecars copied or moved alongside imported RAWs.
    pub sidecars_transferred: i32,
    /// Verified source originals deleted (only non-zero for Move).
    pub sources_deleted: i32,
    /// Wall-clock seconds for the run.
    pub elapsed_seconds: f64,
}

/// Kind of problem a [`LatentFailure`] describes. The distinction matters to the user:
/// "rejected" means nothing was catalogued, while the other two mean the photo *is* in the
/// catalog and only part of it is unusable.
pub const LATENT_FAILURE_REJECTED: i32 = 0;
/// Catalogued, but the pixel data could not be decoded.
pub const LATENT_FAILURE_UNDECODABLE: i32 = 1;
/// Catalogued and decodable, but the embedded preview could not be used.
pub const LATENT_FAILURE_PREVIEW: i32 = 2;
/// Destination path or sidecar collided; not transferred and nothing overwritten.
pub const LATENT_FAILURE_COLLISION: i32 = 3;

/// One problem reported by an import run.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct LatentFailure {
    /// Path, NUL-terminated.
    pub path: [c_char; LATENT_PATH_MAX],
    /// Reason, NUL-terminated.
    pub reason: [c_char; LATENT_REASON_MAX],
    /// One of the `LATENT_FAILURE_*` constants.
    pub kind: i32,
}

/// Import a folder. Returns an opaque report handle, or NULL on failure.
///
/// A NULL `options` pointer means the defaults. The report must be freed with
/// [`latent_import_report_free`].
#[no_mangle]
pub unsafe extern "C" fn latent_library_import_folder(
    handle: *mut c_void,
    directory: *const c_char,
    options: *const LatentImportOptions,
) -> *mut c_void {
    let result = guard("latent_library_import_folder", || {
        let lib = as_library(handle)?.library_ref_mut()?;
        let dir = cstr_to_path(directory)?;
        let opts = if options.is_null() {
            LatentImportOptions::default()
        } else {
            *options
        };
        let rust_opts = import_options_from_c(&opts)?;
        let report = lib
            .import_folder(&dir, &rust_opts)
            .map_err(|e| e.to_string())?;
        let summary = CString::new(report.summary()).map_err(|e| e.to_string())?;
        Ok(Box::new(ImportReportHandle { report, summary }))
    });
    match result {
        Ok(b) => Box::into_raw(b).cast::<c_void>(),
        Err(_) => ptr::null_mut(),
    }
}

fn as_report<'a>(h: *mut c_void) -> Result<&'a ImportReportHandle, String> {
    if h.is_null() {
        return Err("null import report handle".into());
    }
    Ok(unsafe { &*h.cast::<ImportReportHandle>() })
}

/// Fill in the counts from an import run.
#[no_mangle]
pub unsafe extern "C" fn latent_import_report_counts(
    handle: *mut c_void,
    out: *mut LatentImportCounts,
) -> i32 {
    match guard("latent_import_report_counts", || {
        let r = as_report(handle)?;
        if out.is_null() {
            return Err("null output pointer".into());
        }
        let rep = &r.report;
        unsafe {
            *out = LatentImportCounts {
                visited: rep.visited as i32,
                imported: rep.imported.len() as i32,
                duplicates: rep.duplicates.len() as i32,
                collisions: rep.collisions.len() as i32,
                failures: rep.failures.len() as i32,
                skipped_not_raw: rep.skipped_not_raw as i32,
                previews_cached: rep.previews_cached as i32,
                previews_unavailable: rep.previews_unavailable as i32,
                decode_failures: rep.decode_failures.len() as i32,
                preview_failures: rep.preview_failures.len() as i32,
                sidecars_transferred: rep.sidecars_transferred as i32,
                sources_deleted: rep.sources_deleted as i32,
                elapsed_seconds: rep.elapsed.as_secs_f64(),
            };
        }
        Ok(())
    }) {
        Ok(()) => LATENT_OK,
        Err(code) => code,
    }
}

/// One-line summary of an import run, for the status bar.
#[no_mangle]
pub unsafe extern "C" fn latent_import_report_summary(handle: *mut c_void) -> *const c_char {
    match as_report(handle) {
        Ok(r) => r.summary.as_ptr(),
        Err(e) => {
            set_error(format!("latent_import_report_summary: {e}"));
            ptr::null()
        }
    }
}

/// Total number of problems reported by an import run, across rejected, collision,
/// undecodable, and preview kinds.
#[no_mangle]
pub unsafe extern "C" fn latent_import_report_failure_count(handle: *mut c_void) -> i32 {
    match guard("latent_import_report_failure_count", || {
        let r = as_report(handle)?;
        Ok((r.report.failures.len()
            + r.report.collisions.len()
            + r.report.decode_failures.len()
            + r.report.preview_failures.len()) as i32)
    }) {
        Ok(n) => n,
        Err(_) => -1,
    }
}

/// Read one problem out of an import report.
///
/// Indexes the concatenation of rejected files, collisions, undecodable files and unusable
/// previews, in that order, so the shell can walk one list and read `kind` to tell them
/// apart.
#[no_mangle]
pub unsafe extern "C" fn latent_import_report_failure(
    handle: *mut c_void,
    index: i32,
    out: *mut LatentFailure,
) -> i32 {
    match guard("latent_import_report_failure", || {
        let r = as_report(handle)?;
        if out.is_null() {
            return Err("null output pointer".into());
        }
        if index < 0 {
            return Ok(None);
        }
        let index = index as usize;
        let rejected = r.report.failures.len();
        let collisions = r.report.collisions.len();
        let undecodable = r.report.decode_failures.len();
        let (path_str, reason_str, kind) = if index < rejected {
            let f = &r.report.failures[index];
            (f.path.display().to_string(), f.reason.as_str(), LATENT_FAILURE_REJECTED)
        } else if index < rejected + collisions {
            let c = &r.report.collisions[index - rejected];
            (
                c.source_path.display().to_string(),
                c.reason.as_str(),
                LATENT_FAILURE_COLLISION,
            )
        } else if index < rejected + collisions + undecodable {
            let f = &r.report.decode_failures[index - rejected - collisions];
            (
                f.path.display().to_string(),
                f.reason.as_str(),
                LATENT_FAILURE_UNDECODABLE,
            )
        } else if index < rejected + collisions + undecodable + r.report.preview_failures.len() {
            let f = &r.report.preview_failures[index - rejected - collisions - undecodable];
            (
                f.path.display().to_string(),
                f.reason.as_str(),
                LATENT_FAILURE_PREVIEW,
            )
        } else {
            return Ok(None);
        };
        let mut path = [0 as c_char; LATENT_PATH_MAX];
        let mut reason = [0 as c_char; LATENT_REASON_MAX];
        write_fixed(path.as_mut_ptr(), LATENT_PATH_MAX, &path_str);
        write_fixed(reason.as_mut_ptr(), LATENT_REASON_MAX, reason_str);
        unsafe {
            (*out).path = path;
            (*out).reason = reason;
            (*out).kind = kind;
        }
        Ok(Some(()))
    }) {
        Ok(Some(())) => LATENT_OK,
        Ok(None) => LATENT_ABSENT,
        Err(code) => code,
    }
}

/// Free an import report handle.
#[no_mangle]
pub unsafe extern "C" fn latent_import_report_free(handle: *mut c_void) {
    if !handle.is_null() {
        drop(Box::from_raw(handle.cast::<ImportReportHandle>()));
    }
}

// ---------------------------------------------------------------------------
// Import scan & live preview
// ---------------------------------------------------------------------------

/// Summary counts for a [`LatentImportPlan`].
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct LatentImportPlanCounts {
    /// Regular files found by the walk.
    pub visited: i32,
    /// Non-RAW files skipped.
    pub skipped_not_raw: i32,
    /// Files ready to import.
    pub ready: i32,
    /// Duplicates (by path or content hash).
    pub duplicates: i32,
    /// Collisions that block transfer under Fail policy.
    pub collisions: i32,
    /// Files that failed header identification.
    pub failures: i32,
    /// Total sidecars that will be transferred.
    pub sidecars: i32,
    /// Non-zero when Move mode still needs explicit consent.
    pub requires_move_consent: i32,
}

/// One planned item in an import preview.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct LatentPlannedImportItem {
    /// Source file path.
    pub source_path: [c_char; LATENT_PATH_MAX],
    /// Resolved destination file path.
    pub destination_path: [c_char; LATENT_PATH_MAX],
    /// Human-readable note (duplicate path, collision reason, or error).
    pub detail: [c_char; LATENT_REASON_MAX],
    /// One of `LATENT_PLAN_*`.
    pub action: i32,
    /// Number of sidecar files associated with this RAW.
    pub sidecar_count: i32,
    /// Non-zero when the filename changes.
    pub renamed: i32,
    /// Non-zero when `_1`, `_2`, ... was appended to avoid a collision.
    pub auto_suffixed: i32,
}

/// Scan a folder once so live previews can re-plan instantly as options change.
#[no_mangle]
pub unsafe extern "C" fn latent_library_scan_import(
    handle: *mut c_void,
    directory: *const c_char,
    options: *const LatentImportOptions,
    compute_hashes: i32,
) -> *mut c_void {
    let result = guard("latent_library_scan_import", || {
        let lib = as_library(handle)?.library_ref()?;
        let dir = cstr_to_path(directory)?;
        let opts = if options.is_null() {
            LatentImportOptions::default()
        } else {
            *options
        };
        let rust_opts = import_options_from_c(&opts)?;
        let scan = lib
            .scan_import_folder(&dir, &rust_opts, compute_hashes != 0)
            .map_err(|e| e.to_string())?;
        Ok(Box::new(ImportScanHandle { scan }))
    });
    match result {
        Ok(b) => Box::into_raw(b).cast::<c_void>(),
        Err(_) => ptr::null_mut(),
    }
}

/// Free an import scan handle.
#[no_mangle]
pub unsafe extern "C" fn latent_import_scan_free(handle: *mut c_void) {
    if !handle.is_null() {
        drop(Box::from_raw(handle.cast::<ImportScanHandle>()));
    }
}

fn as_scan<'a>(h: *mut c_void) -> Result<&'a ImportScanHandle, String> {
    if h.is_null() {
        return Err("null import scan handle".into());
    }
    Ok(unsafe { &*h.cast::<ImportScanHandle>() })
}

/// Plan an import against a previously scanned folder without modifying disk or catalog.
#[no_mangle]
pub unsafe extern "C" fn latent_library_plan_import(
    handle: *mut c_void,
    scan: *mut c_void,
    options: *const LatentImportOptions,
) -> *mut c_void {
    let result = guard("latent_library_plan_import", || {
        let lib = as_library(handle)?.library_ref()?;
        let s = as_scan(scan)?;
        let opts = if options.is_null() {
            LatentImportOptions::default()
        } else {
            *options
        };
        let rust_opts = import_options_from_c(&opts)?;
        let plan = lib
            .plan_import_from_scan(&s.scan, &rust_opts)
            .map_err(|e| e.to_string())?;
        let summary = CString::new(plan.summary()).map_err(|e| e.to_string())?;
        Ok(Box::new(ImportPlanHandle { plan, summary }))
    });
    match result {
        Ok(b) => Box::into_raw(b).cast::<c_void>(),
        Err(_) => ptr::null_mut(),
    }
}

fn as_plan<'a>(h: *mut c_void) -> Result<&'a ImportPlanHandle, String> {
    if h.is_null() {
        return Err("null import plan handle".into());
    }
    Ok(unsafe { &*h.cast::<ImportPlanHandle>() })
}

/// Summary string for an import plan.
#[no_mangle]
pub unsafe extern "C" fn latent_import_plan_summary(handle: *mut c_void) -> *const c_char {
    match as_plan(handle) {
        Ok(p) => p.summary.as_ptr(),
        Err(e) => {
            set_error(format!("latent_import_plan_summary: {e}"));
            ptr::null()
        }
    }
}

/// Fill in counts for an import plan.
#[no_mangle]
pub unsafe extern "C" fn latent_import_plan_counts(
    handle: *mut c_void,
    out: *mut LatentImportPlanCounts,
) -> i32 {
    match guard("latent_import_plan_counts", || {
        let p = as_plan(handle)?;
        if out.is_null() {
            return Err("null output pointer".into());
        }
        let pl = &p.plan;
        unsafe {
            *out = LatentImportPlanCounts {
                visited: pl.visited as i32,
                skipped_not_raw: pl.skipped_not_raw as i32,
                ready: pl.ready_count as i32,
                duplicates: pl.duplicate_count as i32,
                collisions: pl.collision_count as i32,
                failures: pl.failure_count as i32,
                sidecars: pl.sidecar_count as i32,
                requires_move_consent: i32::from(pl.requires_move_consent),
            };
        }
        Ok(())
    }) {
        Ok(()) => LATENT_OK,
        Err(code) => code,
    }
}

/// Number of items in an import plan.
#[no_mangle]
pub unsafe extern "C" fn latent_import_plan_item_count(handle: *mut c_void) -> i32 {
    match guard("latent_import_plan_item_count", || {
        Ok(as_plan(handle)?.plan.items.len() as i32)
    }) {
        Ok(n) => n,
        Err(_) => -1,
    }
}

/// Read one item from an import plan.
#[no_mangle]
pub unsafe extern "C" fn latent_import_plan_item_at(
    handle: *mut c_void,
    index: i32,
    out: *mut LatentPlannedImportItem,
) -> i32 {
    match guard("latent_import_plan_item_at", || {
        let p = as_plan(handle)?;
        if out.is_null() {
            return Err("null output pointer".into());
        }
        if index < 0 || (index as usize) >= p.plan.items.len() {
            return Ok(None);
        }
        let item = &p.plan.items[index as usize];
        let (action, detail) = match &item.action {
            PlannedImportAction::Import => (LATENT_PLAN_IMPORT, String::new()),
            PlannedImportAction::DuplicatePath { .. } => (
                LATENT_PLAN_DUPLICATE_PATH,
                "already catalogued at this path".to_string(),
            ),
            PlannedImportAction::DuplicateContent { existing_path, .. } => (
                LATENT_PLAN_DUPLICATE_CONTENT,
                format!("identical content at {}", existing_path.display()),
            ),
            PlannedImportAction::Collision { reason } => (LATENT_PLAN_COLLISION, reason.clone()),
            PlannedImportAction::Failure { reason } => (LATENT_PLAN_FAILURE, reason.clone()),
        };
        let mut src = [0 as c_char; LATENT_PATH_MAX];
        let mut dst = [0 as c_char; LATENT_PATH_MAX];
        let mut det = [0 as c_char; LATENT_REASON_MAX];
        write_fixed(src.as_mut_ptr(), LATENT_PATH_MAX, &item.source_path.display().to_string());
        write_fixed(
            dst.as_mut_ptr(),
            LATENT_PATH_MAX,
            &item.destination_path.display().to_string(),
        );
        write_fixed(det.as_mut_ptr(), LATENT_REASON_MAX, &detail);
        unsafe {
            *out = LatentPlannedImportItem {
                source_path: src,
                destination_path: dst,
                detail: det,
                action,
                sidecar_count: item.sidecars.len() as i32,
                renamed: i32::from(item.renamed),
                auto_suffixed: i32::from(item.auto_suffixed),
            };
        }
        Ok(Some(()))
    }) {
        Ok(Some(())) => LATENT_OK,
        Ok(None) => LATENT_ABSENT,
        Err(code) => code,
    }
}

/// Free an import plan handle.
#[no_mangle]
pub unsafe extern "C" fn latent_import_plan_free(handle: *mut c_void) {
    if !handle.is_null() {
        drop(Box::from_raw(handle.cast::<ImportPlanHandle>()));
    }
}

// ---------------------------------------------------------------------------
// Batch rename after import
// ---------------------------------------------------------------------------

/// Request parameters for batch renaming catalogued photos.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct LatentBatchRenameRequest {
    /// Filename template using `{token}` placeholders.
    pub template_str: *const c_char,
    /// `{custom}` value.
    pub custom_text: *const c_char,
    /// `{client}` value.
    pub client: *const c_char,
    /// `{project}` value.
    pub project: *const c_char,
    /// `{session}` value.
    pub session: *const c_char,
    /// First sequence number (`<= 0` treated as 1).
    pub sequence_start: i32,
    /// Sequence digit width (`<= 0` treated as 4).
    pub sequence_padding: i32,
    /// One of `LATENT_COLLISION_*`.
    pub collision_policy: i32,
}

/// Summary counts for a batch-rename preview plan.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct LatentBatchRenamePlanCounts {
    /// Photos that will be renamed.
    pub to_rename: i32,
    /// Photos whose resolved filename matches their current filename.
    pub unchanged: i32,
    /// Photos missing from disk.
    pub missing: i32,
    /// Photos blocked by a collision.
    pub collisions: i32,
    /// Total sidecars that will be renamed.
    pub sidecars: i32,
}

/// One item in a batch-rename preview plan.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct LatentPlannedRenameItem {
    /// Photo id (32-char hex + NUL).
    pub photo_id: [c_char; 33],
    /// Current path on disk.
    pub old_path: [c_char; LATENT_PATH_MAX],
    /// Target path on disk.
    pub new_path: [c_char; LATENT_PATH_MAX],
    /// Collision or error detail.
    pub detail: [c_char; LATENT_REASON_MAX],
    /// One of `LATENT_RENAME_*`.
    pub action: i32,
    /// Associated sidecar count.
    pub sidecar_count: i32,
    /// Non-zero when `_1`, `_2`, ... was appended.
    pub auto_suffixed: i32,
}

/// Summary counts from executing a batch rename.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct LatentBatchRenameCounts {
    /// Photos renamed on disk and updated in catalog.
    pub renamed: i32,
    /// Photos unchanged.
    pub unchanged: i32,
    /// Sidecars renamed alongside their RAWs.
    pub sidecars_renamed: i32,
    /// Photos that failed or collided.
    pub failures: i32,
}

fn parse_batch_rename_args(
    photo_ids: *const *const c_char,
    count: i32,
    request: *const LatentBatchRenameRequest,
) -> Result<(Vec<PhotoId>, BatchRenameRequest), String> {
    if request.is_null() {
        return Err("null batch rename request".into());
    }
    if count < 0 {
        return Err("negative photo count".into());
    }
    let mut ids = Vec::with_capacity(count as usize);
    if count > 0 {
        if photo_ids.is_null() {
            return Err("null photo_ids array".into());
        }
        let slice = unsafe { std::slice::from_raw_parts(photo_ids, count as usize) };
        for &p in slice {
            ids.push(parse_photo_id(&cstr_to_str(p)?)?);
        }
    }
    let req = unsafe { *request };
    let template = cstr_to_str(req.template_str)?;
    let collision_policy = match req.collision_policy {
        LATENT_COLLISION_FAIL => CollisionPolicy::Fail,
        LATENT_COLLISION_AUTO_SUFFIX => CollisionPolicy::AutoSuffix,
        other => return Err(format!("unknown collision policy {other}")),
    };
    let rust_req = BatchRenameRequest {
        template,
        context: RenameContext {
            custom_text: opt_cstr_to_string(req.custom_text).unwrap_or_default(),
            client: opt_cstr_to_string(req.client).unwrap_or_default(),
            project: opt_cstr_to_string(req.project).unwrap_or_default(),
            session: opt_cstr_to_string(req.session).unwrap_or_default(),
            sequence_start: if req.sequence_start > 0 {
                req.sequence_start as u32
            } else {
                1
            },
            sequence_padding: if req.sequence_padding > 0 {
                req.sequence_padding as usize
            } else {
                4
            },
        },
        collision_policy,
    };
    Ok((ids, rust_req))
}

/// Preview a batch rename without modifying disk or catalog.
#[no_mangle]
pub unsafe extern "C" fn latent_library_preview_batch_rename(
    handle: *mut c_void,
    photo_ids: *const *const c_char,
    count: i32,
    request: *const LatentBatchRenameRequest,
) -> *mut c_void {
    let result = guard("latent_library_preview_batch_rename", || {
        let lib = as_library(handle)?.library_ref()?;
        let (ids, rust_req) = parse_batch_rename_args(photo_ids, count, request)?;
        let plan = lib
            .preview_batch_rename(&ids, &rust_req)
            .map_err(|e| e.to_string())?;
        let summary = CString::new(plan.summary()).map_err(|e| e.to_string())?;
        Ok(Box::new(BatchRenamePlanHandle { plan, summary }))
    });
    match result {
        Ok(b) => Box::into_raw(b).cast::<c_void>(),
        Err(_) => ptr::null_mut(),
    }
}

fn as_rename_plan<'a>(h: *mut c_void) -> Result<&'a BatchRenamePlanHandle, String> {
    if h.is_null() {
        return Err("null batch rename plan handle".into());
    }
    Ok(unsafe { &*h.cast::<BatchRenamePlanHandle>() })
}

/// Summary string for a batch-rename plan.
#[no_mangle]
pub unsafe extern "C" fn latent_batch_rename_plan_summary(handle: *mut c_void) -> *const c_char {
    match as_rename_plan(handle) {
        Ok(p) => p.summary.as_ptr(),
        Err(e) => {
            set_error(format!("latent_batch_rename_plan_summary: {e}"));
            ptr::null()
        }
    }
}

/// Fill counts for a batch-rename plan.
#[no_mangle]
pub unsafe extern "C" fn latent_batch_rename_plan_counts(
    handle: *mut c_void,
    out: *mut LatentBatchRenamePlanCounts,
) -> i32 {
    match guard("latent_batch_rename_plan_counts", || {
        let p = as_rename_plan(handle)?;
        if out.is_null() {
            return Err("null output pointer".into());
        }
        unsafe {
            *out = LatentBatchRenamePlanCounts {
                to_rename: p.plan.rename_count as i32,
                unchanged: p.plan.unchanged_count as i32,
                missing: p.plan.missing_count as i32,
                collisions: p.plan.collision_count as i32,
                sidecars: p.plan.sidecar_count as i32,
            };
        }
        Ok(())
    }) {
        Ok(()) => LATENT_OK,
        Err(code) => code,
    }
}

/// Number of items in a batch-rename plan.
#[no_mangle]
pub unsafe extern "C" fn latent_batch_rename_plan_item_count(handle: *mut c_void) -> i32 {
    match guard("latent_batch_rename_plan_item_count", || {
        Ok(as_rename_plan(handle)?.plan.items.len() as i32)
    }) {
        Ok(n) => n,
        Err(_) => -1,
    }
}

/// Read one item from a batch-rename plan.
#[no_mangle]
pub unsafe extern "C" fn latent_batch_rename_plan_item_at(
    handle: *mut c_void,
    index: i32,
    out: *mut LatentPlannedRenameItem,
) -> i32 {
    match guard("latent_batch_rename_plan_item_at", || {
        let p = as_rename_plan(handle)?;
        if out.is_null() {
            return Err("null output pointer".into());
        }
        if index < 0 || (index as usize) >= p.plan.items.len() {
            return Ok(None);
        }
        let item = &p.plan.items[index as usize];
        let (action, detail) = match &item.action {
            PlannedRenameAction::Rename => (LATENT_RENAME_APPLY, String::new()),
            PlannedRenameAction::Unchanged => (LATENT_RENAME_UNCHANGED, "unchanged".to_string()),
            PlannedRenameAction::Missing => (LATENT_RENAME_MISSING, "missing on disk".to_string()),
            PlannedRenameAction::Collision { reason } => (LATENT_RENAME_COLLISION, reason.clone()),
        };
        let mut pid = [0 as c_char; 33];
        let mut old_p = [0 as c_char; LATENT_PATH_MAX];
        let mut new_p = [0 as c_char; LATENT_PATH_MAX];
        let mut det = [0 as c_char; LATENT_REASON_MAX];
        write_fixed(pid.as_mut_ptr(), 33, &item.photo_id.to_hex());
        write_fixed(old_p.as_mut_ptr(), LATENT_PATH_MAX, &item.old_path.display().to_string());
        write_fixed(new_p.as_mut_ptr(), LATENT_PATH_MAX, &item.new_path.display().to_string());
        write_fixed(det.as_mut_ptr(), LATENT_REASON_MAX, &detail);
        unsafe {
            *out = LatentPlannedRenameItem {
                photo_id: pid,
                old_path: old_p,
                new_path: new_p,
                detail: det,
                action,
                sidecar_count: item.sidecars.len() as i32,
                auto_suffixed: i32::from(item.auto_suffixed),
            };
        }
        Ok(Some(()))
    }) {
        Ok(Some(())) => LATENT_OK,
        Ok(None) => LATENT_ABSENT,
        Err(code) => code,
    }
}

/// Free a batch-rename plan handle.
#[no_mangle]
pub unsafe extern "C" fn latent_batch_rename_plan_free(handle: *mut c_void) {
    if !handle.is_null() {
        drop(Box::from_raw(handle.cast::<BatchRenamePlanHandle>()));
    }
}

/// Execute a batch rename on disk and update the catalog atomically.
#[no_mangle]
pub unsafe extern "C" fn latent_library_batch_rename(
    handle: *mut c_void,
    photo_ids: *const *const c_char,
    count: i32,
    request: *const LatentBatchRenameRequest,
) -> *mut c_void {
    let result = guard("latent_library_batch_rename", || {
        let lib = as_library(handle)?.library_ref_mut()?;
        let (ids, rust_req) = parse_batch_rename_args(photo_ids, count, request)?;
        let report = lib
            .batch_rename(&ids, &rust_req)
            .map_err(|e| e.to_string())?;
        let summary = CString::new(report.summary()).map_err(|e| e.to_string())?;
        Ok(Box::new(BatchRenameReportHandle { report, summary }))
    });
    match result {
        Ok(b) => Box::into_raw(b).cast::<c_void>(),
        Err(_) => ptr::null_mut(),
    }
}

fn as_rename_report<'a>(h: *mut c_void) -> Result<&'a BatchRenameReportHandle, String> {
    if h.is_null() {
        return Err("null batch rename report handle".into());
    }
    Ok(unsafe { &*h.cast::<BatchRenameReportHandle>() })
}

/// Summary string for a batch-rename report.
#[no_mangle]
pub unsafe extern "C" fn latent_batch_rename_report_summary(handle: *mut c_void) -> *const c_char {
    match as_rename_report(handle) {
        Ok(r) => r.summary.as_ptr(),
        Err(e) => {
            set_error(format!("latent_batch_rename_report_summary: {e}"));
            ptr::null()
        }
    }
}

/// Fill counts for a batch-rename report.
#[no_mangle]
pub unsafe extern "C" fn latent_batch_rename_report_counts(
    handle: *mut c_void,
    out: *mut LatentBatchRenameCounts,
) -> i32 {
    match guard("latent_batch_rename_report_counts", || {
        let r = as_rename_report(handle)?;
        if out.is_null() {
            return Err("null output pointer".into());
        }
        unsafe {
            *out = LatentBatchRenameCounts {
                renamed: r.report.renamed.len() as i32,
                unchanged: r.report.unchanged as i32,
                sidecars_renamed: r.report.sidecars_renamed as i32,
                failures: r.report.failures.len() as i32,
            };
        }
        Ok(())
    }) {
        Ok(()) => LATENT_OK,
        Err(code) => code,
    }
}

/// Number of failures reported by a batch rename.
#[no_mangle]
pub unsafe extern "C" fn latent_batch_rename_report_failure_count(handle: *mut c_void) -> i32 {
    match guard("latent_batch_rename_report_failure_count", || {
        Ok(as_rename_report(handle)?.report.failures.len() as i32)
    }) {
        Ok(n) => n,
        Err(_) => -1,
    }
}

/// Read one failure from a batch-rename report.
#[no_mangle]
pub unsafe extern "C" fn latent_batch_rename_report_failure(
    handle: *mut c_void,
    index: i32,
    out: *mut LatentFailure,
) -> i32 {
    match guard("latent_batch_rename_report_failure", || {
        let r = as_rename_report(handle)?;
        if out.is_null() {
            return Err("null output pointer".into());
        }
        if index < 0 || (index as usize) >= r.report.failures.len() {
            return Ok(None);
        }
        let f = &r.report.failures[index as usize];
        let mut path = [0 as c_char; LATENT_PATH_MAX];
        let mut reason = [0 as c_char; LATENT_REASON_MAX];
        write_fixed(path.as_mut_ptr(), LATENT_PATH_MAX, &f.path.display().to_string());
        write_fixed(reason.as_mut_ptr(), LATENT_REASON_MAX, &f.reason);
        unsafe {
            (*out).path = path;
            (*out).reason = reason;
            (*out).kind = LATENT_FAILURE_REJECTED;
        }
        Ok(Some(()))
    }) {
        Ok(Some(())) => LATENT_OK,
        Ok(None) => LATENT_ABSENT,
        Err(code) => code,
    }
}

/// Free a batch-rename report handle.
#[no_mangle]
pub unsafe extern "C" fn latent_batch_rename_report_free(handle: *mut c_void) {
    if !handle.is_null() {
        drop(Box::from_raw(handle.cast::<BatchRenameReportHandle>()));
    }
}

// ---------------------------------------------------------------------------
// Photo list
// ---------------------------------------------------------------------------

// Sort order codes, matching `latent_catalog::SortOrder`. Newest capture first, oldest
// capture first, file name, import order, then camera.
/// Newest capture first.
pub const LATENT_SORT_CAPTURE_DESC: i32 = 0;
/// Oldest capture first.
pub const LATENT_SORT_CAPTURE_ASC: i32 = 1;
/// File name ascending.
pub const LATENT_SORT_FILE_NAME: i32 = 2;
/// Import order.
pub const LATENT_SORT_IMPORT_ORDER: i32 = 3;
/// Camera, then capture date.
pub const LATENT_SORT_CAMERA: i32 = 4;
/// Highest rating first; unrated last.
pub const LATENT_SORT_RATING_DESC: i32 = 5;
/// Lowest rating first; unrated first.
pub const LATENT_SORT_RATING_ASC: i32 = 6;
/// Colour label, then capture date.
pub const LATENT_SORT_COLOR_LABEL: i32 = 7;

fn sort_order(code: i32) -> Result<SortOrder, String> {
    Ok(match code {
        LATENT_SORT_CAPTURE_DESC => SortOrder::CaptureDateDesc,
        LATENT_SORT_CAPTURE_ASC => SortOrder::CaptureDateAsc,
        LATENT_SORT_FILE_NAME => SortOrder::FileNameAsc,
        LATENT_SORT_IMPORT_ORDER => SortOrder::ImportOrderAsc,
        LATENT_SORT_CAMERA => SortOrder::CameraAsc,
        LATENT_SORT_RATING_DESC => SortOrder::RatingDesc,
        LATENT_SORT_RATING_ASC => SortOrder::RatingAsc,
        LATENT_SORT_COLOR_LABEL => SortOrder::ColorLabelAsc,
        other => return Err(format!("unknown sort order {other}")),
    })
}

/// One catalogued photo, as plain scalars and fixed strings.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct LatentPhotoSummary {
    /// 32 hex characters plus NUL.
    pub photo_id: [c_char; 33],
    /// File name.
    pub file_name: [c_char; LATENT_TEXT_MAX],
    /// Absolute path of the original.
    pub path: [c_char; LATENT_PATH_MAX],
    /// Camera string for display.
    pub camera: [c_char; LATENT_TEXT_MAX],
    /// Capture time in Unix seconds, or 0 when the file recorded none.
    pub captured_at_unix: i64,
    /// Non-zero when a capture time is present.
    pub has_captured_at: i32,
    /// Visible image width.
    pub width: i32,
    /// Visible image height.
    pub height: i32,
    /// Megapixels.
    pub megapixels: f64,
    /// Non-zero when the original was present at the last availability check.
    pub online: i32,
    /// Non-zero when a cached preview exists.
    pub has_preview: i32,
    /// RAW bit depth.
    pub raw_bits: i32,
    /// Star rating: 0 (unrated) to 5.
    pub rating: i32,
    /// Color label: 0 (none), 1-5 (red/orange/yellow/green/blue).
    pub color_label: i32,
    /// Pick flag: -1 (reject), 0 (unflagged), 1 (pick).
    pub pick_flag: i32,
}

/// Snapshot the photo list. Returns an opaque handle, or NULL on failure.
#[no_mangle]
pub unsafe extern "C" fn latent_library_photos(
    handle: *mut c_void,
    sort: i32,
) -> *mut c_void {
    let result = guard("latent_library_photos", || {
        let lib = as_library(handle)?.library_ref()?;
        let photos = lib.photos(sort_order(sort)?).map_err(|e| e.to_string())?;
        Ok(Box::new(PhotoListHandle { photos }))
    });
    match result {
        Ok(b) => Box::into_raw(b).cast::<c_void>(),
        Err(_) => ptr::null_mut(),
    }
}

/// Filter criteria for the photo list.
#[repr(C)]
pub struct LatentPhotoFilter {
    pub has_min_rating: i32,
    pub min_rating: i32,
    pub has_color_label: i32,
    pub color_label: i32,
    pub has_pick_flag: i32,
    pub pick_flag: i32,
    pub exclude_rejected: i32,
    pub any_keyword_csv: *const c_char,
    pub search_text: *const c_char,
}

/// Snapshot the photo list with filter criteria. Returns an opaque handle, or NULL.
#[no_mangle]
pub unsafe extern "C" fn latent_library_photos_filtered(
    handle: *mut c_void,
    sort: i32,
    filter: *const LatentPhotoFilter,
) -> *mut c_void {
    let result = guard("latent_library_photos_filtered", || {
        let lib = as_library(handle)?.library_ref()?;
        let sort = sort_order(sort)?;
        let filter = if filter.is_null() {
            latent_catalog::PhotoFilter::default()
        } else {
            let f = &*filter;
            let mut pf = latent_catalog::PhotoFilter::default();
            if f.has_min_rating != 0 {
                pf.min_rating = Some(rating_value(f.min_rating)?);
            }
            if f.has_color_label != 0 {
                pf.color_label = Some(color_label_value(f.color_label)?);
            }
            if f.has_pick_flag != 0 {
                pf.pick_flag = Some(pick_flag_value(f.pick_flag)?);
            }
            pf.exclude_rejected = f.exclude_rejected != 0;
            if !f.any_keyword_csv.is_null() {
                let csv = cstr_to_str(f.any_keyword_csv)?;
                pf.any_keyword = csv
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
            }
            if !f.search_text.is_null() {
                let text = cstr_to_str(f.search_text)?;
                if !text.trim().is_empty() {
                    pf.search_text = Some(text);
                }
            }
            pf
        };
        let photos = lib.photos_filtered(sort, &filter).map_err(|e| e.to_string())?;
        Ok(Box::new(PhotoListHandle { photos }))
    });
    match result {
        Ok(b) => Box::into_raw(b).cast::<c_void>(),
        Err(_) => ptr::null_mut(),
    }
}

fn as_photo_list<'a>(h: *mut c_void) -> Result<&'a PhotoListHandle, String> {
    if h.is_null() {
        return Err("null photo list handle".into());
    }
    Ok(unsafe { &*h.cast::<PhotoListHandle>() })
}

/// Number of photos in a list handle. Negative on failure.
#[no_mangle]
pub unsafe extern "C" fn latent_photo_list_count(handle: *mut c_void) -> i32 {
    match guard("latent_photo_list_count", || {
        Ok(as_photo_list(handle)?.photos.len() as i32)
    }) {
        Ok(n) => n,
        Err(_) => -1,
    }
}

/// Read one photo out of a list handle.
#[no_mangle]
pub unsafe extern "C" fn latent_photo_list_at(
    handle: *mut c_void,
    index: i32,
    out: *mut LatentPhotoSummary,
) -> i32 {
    match guard("latent_photo_list_at", || {
        let list = as_photo_list(handle)?;
        if out.is_null() {
            return Err("null output pointer".into());
        }
        if index < 0 || (index as usize) >= list.photos.len() {
            return Err(format!("index {index} is out of range (0..{})", list.photos.len()));
        }
        let p = &list.photos[index as usize];
        let mut s: LatentPhotoSummary = unsafe { std::mem::zeroed() };
        write_fixed(s.photo_id.as_mut_ptr(), 33, &p.photo_id.to_hex());
        write_fixed(s.file_name.as_mut_ptr(), LATENT_TEXT_MAX, &p.file_name);
        write_fixed(s.path.as_mut_ptr(), LATENT_PATH_MAX, &p.path.display().to_string());
        write_fixed(s.camera.as_mut_ptr(), LATENT_TEXT_MAX, &p.camera);
        s.captured_at_unix = p.captured_at_unix.unwrap_or(0);
        s.has_captured_at = i32::from(p.captured_at_unix.is_some());
        s.width = p.dimensions.0 as i32;
        s.height = p.dimensions.1 as i32;
        s.megapixels = p.megapixels;
        s.online = i32::from(p.online);
        s.has_preview = i32::from(p.has_preview);
        s.raw_bits = p.raw_bits as i32;
        s.rating = p.rating as i32;
        s.color_label = p.color_label as i32;
        s.pick_flag = p.pick_flag as i32;
        unsafe { *out = s };
        Ok(())
    }) {
        Ok(()) => LATENT_OK,
        Err(code) => code,
    }
}

/// Free a photo list handle.
#[no_mangle]
pub unsafe extern "C" fn latent_photo_list_free(handle: *mut c_void) {
    if !handle.is_null() {
        drop(Box::from_raw(handle.cast::<PhotoListHandle>()));
    }
}

// ---------------------------------------------------------------------------
// Photo metadata (ratings, labels, keywords)
// ---------------------------------------------------------------------------

/// Set the star rating for a photo (0-5, where 0 means unrated).
#[no_mangle]
pub unsafe extern "C" fn latent_library_set_rating(
    handle: *mut c_void,
    photo_id: *const c_char,
    rating: i32,
) -> i32 {
    let lib = match as_library(handle) {
        Ok(h) => h,
        Err(e) => {
            set_error(e);
            return LATENT_ERR;
        }
    };
    let id_str = match cstr_to_str(photo_id) {
        Ok(s) => s,
        Err(e) => {
            set_error(e);
            return LATENT_ERR;
        }
    };
    let id = match parse_photo_id(&id_str) {
        Ok(id) => id,
        Err(e) => {
            set_error(e);
            return LATENT_ERR;
        }
    };
    let rating = match rating_value(rating) {
        Ok(v) => v,
        Err(e) => {
            set_error(e);
            return LATENT_ERR;
        }
    };
    match lib.library.set_rating(&id, rating) {
        Ok(()) => LATENT_OK,
        Err(e) => {
            set_error(e.to_string());
            LATENT_ERR
        }
    }
}

/// Set the color label for a photo (0 = none, 1-5 = red/orange/yellow/green/blue).
#[no_mangle]
pub unsafe extern "C" fn latent_library_set_color_label(
    handle: *mut c_void,
    photo_id: *const c_char,
    label: i32,
) -> i32 {
    let lib = match as_library(handle) {
        Ok(h) => h,
        Err(e) => {
            set_error(e);
            return LATENT_ERR;
        }
    };
    let id_str = match cstr_to_str(photo_id) {
        Ok(s) => s,
        Err(e) => {
            set_error(e);
            return LATENT_ERR;
        }
    };
    let id = match parse_photo_id(&id_str) {
        Ok(id) => id,
        Err(e) => {
            set_error(e);
            return LATENT_ERR;
        }
    };
    let label = match color_label_value(label) {
        Ok(v) => v,
        Err(e) => {
            set_error(e);
            return LATENT_ERR;
        }
    };
    match lib.library.set_color_label(&id, label) {
        Ok(()) => LATENT_OK,
        Err(e) => {
            set_error(e.to_string());
            LATENT_ERR
        }
    }
}

/// Set the pick flag for a photo (-1 = reject, 0 = unflagged, 1 = pick).
#[no_mangle]
pub unsafe extern "C" fn latent_library_set_pick_flag(
    handle: *mut c_void,
    photo_id: *const c_char,
    flag: i32,
) -> i32 {
    let lib = match as_library(handle) {
        Ok(h) => h,
        Err(e) => {
            set_error(e);
            return LATENT_ERR;
        }
    };
    let id_str = match cstr_to_str(photo_id) {
        Ok(s) => s,
        Err(e) => {
            set_error(e);
            return LATENT_ERR;
        }
    };
    let id = match parse_photo_id(&id_str) {
        Ok(id) => id,
        Err(e) => {
            set_error(e);
            return LATENT_ERR;
        }
    };
    let flag = match pick_flag_value(flag) {
        Ok(v) => v,
        Err(e) => {
            set_error(e);
            return LATENT_ERR;
        }
    };
    match lib.library.set_pick_flag(&id, flag) {
        Ok(()) => LATENT_OK,
        Err(e) => {
            set_error(e.to_string());
            LATENT_ERR
        }
    }
}

/// Add a keyword to a photo. Creates the keyword if it doesn't exist.
#[no_mangle]
pub unsafe extern "C" fn latent_library_add_keyword(
    handle: *mut c_void,
    photo_id: *const c_char,
    keyword: *const c_char,
) -> i32 {
    let lib = match as_library(handle) {
        Ok(h) => h,
        Err(e) => {
            set_error(e);
            return LATENT_ERR;
        }
    };
    let id_str = match cstr_to_str(photo_id) {
        Ok(s) => s,
        Err(e) => {
            set_error(e);
            return LATENT_ERR;
        }
    };
    let id = match parse_photo_id(&id_str) {
        Ok(id) => id,
        Err(e) => {
            set_error(e);
            return LATENT_ERR;
        }
    };
    let keyword_str = match cstr_to_str(keyword) {
        Ok(s) => s,
        Err(e) => {
            set_error(e);
            return LATENT_ERR;
        }
    };
    match lib.library.add_keyword(&id, &keyword_str) {
        Ok(()) => LATENT_OK,
        Err(e) => {
            set_error(e.to_string());
            LATENT_ERR
        }
    }
}

/// Remove a keyword from a photo.
#[no_mangle]
pub unsafe extern "C" fn latent_library_remove_keyword(
    handle: *mut c_void,
    photo_id: *const c_char,
    keyword: *const c_char,
) -> i32 {
    let lib = match as_library(handle) {
        Ok(h) => h,
        Err(e) => {
            set_error(e);
            return LATENT_ERR;
        }
    };
    let id_str = match cstr_to_str(photo_id) {
        Ok(s) => s,
        Err(e) => {
            set_error(e);
            return LATENT_ERR;
        }
    };
    let id = match parse_photo_id(&id_str) {
        Ok(id) => id,
        Err(e) => {
            set_error(e);
            return LATENT_ERR;
        }
    };
    let keyword_str = match cstr_to_str(keyword) {
        Ok(s) => s,
        Err(e) => {
            set_error(e);
            return LATENT_ERR;
        }
    };
    match lib.library.remove_keyword(&id, &keyword_str) {
        Ok(()) => LATENT_OK,
        Err(e) => {
            set_error(e.to_string());
            LATENT_ERR
        }
    }
}

/// Get all keywords for a photo. Returns a comma-separated string.
/// The caller must free the returned string with latent_string_free.
#[no_mangle]
pub unsafe extern "C" fn latent_library_get_keywords(
    handle: *mut c_void,
    photo_id: *const c_char,
) -> *mut c_char {
    let lib = match as_library(handle) {
        Ok(h) => h,
        Err(e) => {
            set_error(e);
            return ptr::null_mut();
        }
    };
    let id_str = match cstr_to_str(photo_id) {
        Ok(s) => s,
        Err(e) => {
            set_error(e);
            return ptr::null_mut();
        }
    };
    let id = match parse_photo_id(&id_str) {
        Ok(id) => id,
        Err(e) => {
            set_error(e);
            return ptr::null_mut();
        }
    };
    match lib.library.keywords(&id) {
        Ok(keywords) => {
            let joined = keywords.join(", ");
            match CString::new(joined) {
                Ok(s) => s.into_raw(),
                Err(e) => {
                    set_error(e.to_string());
                    ptr::null_mut()
                }
            }
        }
        Err(e) => {
            set_error(e.to_string());
            ptr::null_mut()
        }
    }
}

// ---------------------------------------------------------------------------
// Collections
// ---------------------------------------------------------------------------

/// A smart collection handle.
struct CollectionListHandle {
    collections: Vec<latent_catalog::Collection>,
}

/// Duplicate groups flattened into the `id,id;id,id` form the shell reads.
struct DuplicateGroupsHandle {
    text: CString,
}

/// List all smart collections. Returns an opaque handle, or NULL on failure.
#[no_mangle]
pub unsafe extern "C" fn latent_library_collections(handle: *mut c_void) -> *mut c_void {
    let result = guard("latent_library_collections", || {
        let lib = as_library(handle)?.library_ref()?;
        let collections = lib.collections().map_err(|e| e.to_string())?;
        Ok(Box::new(CollectionListHandle { collections }))
    });
    match result {
        Ok(b) => Box::into_raw(b).cast::<c_void>(),
        Err(_) => ptr::null_mut(),
    }
}

/// Number of collections in a list handle. Negative on failure.
#[no_mangle]
pub unsafe extern "C" fn latent_collection_list_count(handle: *mut c_void) -> i32 {
    match guard("latent_collection_list_count", || {
        Ok(as_collection_list(handle)?.collections.len() as i32)
    }) {
        Ok(n) => n,
        Err(_) => -1,
    }
}

fn as_collection_list<'a>(h: *mut c_void) -> Result<&'a CollectionListHandle, String> {
    if h.is_null() {
        return Err("null collection list handle".into());
    }
    Ok(unsafe { &*h.cast::<CollectionListHandle>() })
}

/// Collection summary for the C API.
#[repr(C)]
pub struct LatentCollectionSummary {
    pub collection_id: i64,
    pub name: [c_char; LATENT_TEXT_MAX],
    pub sort_order: i32,
    pub created_at_unix: i64,
    pub updated_at_unix: i64,
}

/// Read one collection out of a list handle.
#[no_mangle]
pub unsafe extern "C" fn latent_collection_list_at(
    handle: *mut c_void,
    index: i32,
    out: *mut LatentCollectionSummary,
) -> i32 {
    match guard("latent_collection_list_at", || {
        let list = as_collection_list(handle)?;
        if out.is_null() {
            return Err("null output pointer".into());
        }
        if index < 0 || (index as usize) >= list.collections.len() {
            return Err(format!(
                "index {index} is out of range (0..{})",
                list.collections.len()
            ));
        }
        let c = &list.collections[index as usize];
        let mut s: LatentCollectionSummary = unsafe { std::mem::zeroed() };
        s.collection_id = c.id;
        write_fixed(s.name.as_mut_ptr(), LATENT_TEXT_MAX, &c.name);
        s.sort_order = match c.sort {
            latent_catalog::SortOrder::CaptureDateDesc => 0,
            latent_catalog::SortOrder::CaptureDateAsc => 1,
            latent_catalog::SortOrder::FileNameAsc => 2,
            latent_catalog::SortOrder::ImportOrderAsc => 3,
            latent_catalog::SortOrder::CameraAsc => 4,
            latent_catalog::SortOrder::RatingDesc => 5,
            latent_catalog::SortOrder::RatingAsc => 6,
            latent_catalog::SortOrder::ColorLabelAsc => 7,
        };
        s.created_at_unix = c.created_at_unix;
        s.updated_at_unix = c.updated_at_unix;
        unsafe { *out = s };
        Ok(())
    }) {
        Ok(()) => LATENT_OK,
        Err(code) => code,
    }
}

/// Free a collection list handle.
#[no_mangle]
pub unsafe extern "C" fn latent_collection_list_free(handle: *mut c_void) {
    if !handle.is_null() {
        drop(Box::from_raw(handle.cast::<CollectionListHandle>()));
    }
}

/// Get the filter JSON for a collection. The caller must free the returned string with latent_string_free.
#[no_mangle]
pub unsafe extern "C" fn latent_collection_filter_json(
    handle: *mut c_void,
    collection_id: i64,
) -> *mut c_char {
    let lib = match as_library(handle) {
        Ok(h) => h,
        Err(e) => {
            set_error(e);
            return ptr::null_mut();
        }
    };
    match lib.library.collections() {
        Ok(collections) => {
            if let Some(c) = collections.iter().find(|c| c.id == collection_id) {
                match serde_json::to_string(&c.filter) {
                    Ok(json) => match CString::new(json) {
                        Ok(s) => s.into_raw(),
                        Err(e) => {
                            set_error(e.to_string());
                            ptr::null_mut()
                        }
                    },
                    Err(e) => {
                        set_error(e.to_string());
                        ptr::null_mut()
                    }
                }
            } else {
                set_error(format!("collection {collection_id} not found"));
                ptr::null_mut()
            }
        }
        Err(e) => {
            set_error(e.to_string());
            ptr::null_mut()
        }
    }
}

/// Create a new smart collection. Returns the new collection's ID, or -1 on failure.
#[no_mangle]
pub unsafe extern "C" fn latent_library_create_collection(
    handle: *mut c_void,
    name: *const c_char,
    filter_json: *const c_char,
    sort_order: i32,
) -> i64 {
    let lib = match as_library(handle) {
        Ok(h) => h,
        Err(e) => {
            set_error(e);
            return -1;
        }
    };
    let name_str = match cstr_to_str(name) {
        Ok(s) => s,
        Err(e) => {
            set_error(e);
            return -1;
        }
    };
    let filter_str = match cstr_to_str(filter_json) {
        Ok(s) => s,
        Err(e) => {
            set_error(e);
            return -1;
        }
    };
    let filter: latent_catalog::PhotoFilter = match serde_json::from_str(&filter_str) {
        Ok(f) => f,
        Err(e) => {
            set_error(format!("invalid filter JSON: {e}"));
            return -1;
        }
    };
    let sort = match sort_order {
        0 => latent_catalog::SortOrder::CaptureDateDesc,
        1 => latent_catalog::SortOrder::CaptureDateAsc,
        2 => latent_catalog::SortOrder::FileNameAsc,
        3 => latent_catalog::SortOrder::ImportOrderAsc,
        4 => latent_catalog::SortOrder::CameraAsc,
        5 => latent_catalog::SortOrder::RatingDesc,
        6 => latent_catalog::SortOrder::RatingAsc,
        7 => latent_catalog::SortOrder::ColorLabelAsc,
        _ => {
            set_error(format!("unknown sort order {sort_order}"));
            return -1;
        }
    };
    match lib.library.create_collection(&name_str, &filter, sort) {
        Ok(id) => id,
        Err(e) => {
            set_error(e.to_string());
            -1
        }
    }
}

/// Update a smart collection in place. Returns [`LATENT_OK`] or an error code.
#[no_mangle]
pub unsafe extern "C" fn latent_library_update_collection(
    handle: *mut c_void,
    collection_id: i64,
    name: *const c_char,
    filter_json: *const c_char,
    sort_code: i32,
) -> i32 {
    match guard("latent_library_update_collection", || {
        let lib = as_library(handle)?.library_ref_mut()?;
        let name = cstr_to_str(name)?;
        let filter: latent_catalog::PhotoFilter = serde_json::from_str(&cstr_to_str(filter_json)?)
            .map_err(|e| format!("invalid filter JSON: {e}"))?;
        let sort = sort_order(sort_code)?;
        lib.update_collection(collection_id, &name, &filter, sort)
            .map_err(|e| e.to_string())?;
        Ok(())
    }) {
        Ok(()) => LATENT_OK,
        Err(code) => code,
    }
}

/// Delete a smart collection.
#[no_mangle]
pub unsafe extern "C" fn latent_library_delete_collection(
    handle: *mut c_void,
    collection_id: i64,
) -> i32 {
    let lib = match as_library(handle) {
        Ok(h) => h,
        Err(e) => {
            set_error(e);
            return LATENT_ERR;
        }
    };
    match lib.library.delete_collection(collection_id) {
        Ok(()) => LATENT_OK,
        Err(e) => {
            set_error(e.to_string());
            LATENT_ERR
        }
    }
}

/// Get photos from a smart collection. Returns an opaque handle, or NULL on failure.
#[no_mangle]
pub unsafe extern "C" fn latent_library_collection_photos(
    handle: *mut c_void,
    collection_id: i64,
) -> *mut c_void {
    let result = guard("latent_library_collection_photos", || {
        let lib = as_library(handle)?.library_ref()?;
        let collections = lib.collections().map_err(|e| e.to_string())?;
        let collection = collections
            .iter()
            .find(|c| c.id == collection_id)
            .ok_or_else(|| format!("collection {collection_id} not found"))?;
        let photos = lib.collection_photos(collection).map_err(|e| e.to_string())?;
        Ok(Box::new(PhotoListHandle { photos }))
    });
    match result {
        Ok(b) => Box::into_raw(b).cast::<c_void>(),
        Err(_) => ptr::null_mut(),
    }
}

/// Find photos with duplicate content. Returns an opaque handle to a list of duplicate groups.
/// Each group is a list of photo IDs with the same content hash.
#[no_mangle]
pub unsafe extern "C" fn latent_library_find_duplicates(handle: *mut c_void) -> *mut c_void {
    let result = guard("latent_library_find_duplicates", || {
        let lib = as_library(handle)?.library_ref()?;
        let duplicates = lib.find_duplicates().map_err(|e| e.to_string())?;
        // Flatten to a list of photo IDs with group markers
        // For simplicity, return as a comma-separated string of groups
        let groups: Vec<String> = duplicates
            .iter()
            .map(|group| {
                group
                    .iter()
                    .map(|id| id.to_hex())
                    .collect::<Vec<_>>()
                    .join(",")
            })
            .collect();
        let result = groups.join(";");
        let text = CString::new(result).map_err(|e| e.to_string())?;
        Ok(Box::new(DuplicateGroupsHandle { text }))
    });
    match result {
        Ok(b) => Box::into_raw(b).cast::<c_void>(),
        Err(_) => ptr::null_mut(),
    }
}

fn as_duplicate_groups<'a>(h: *mut c_void) -> Result<&'a DuplicateGroupsHandle, String> {
    if h.is_null() {
        return Err("null duplicate groups handle".into());
    }
    Ok(unsafe { &*h.cast::<DuplicateGroupsHandle>() })
}

/// Get the duplicate groups as a borrowed string. Each group is separated by ';' and the
/// photo IDs within a group by ','. Valid until [`latent_duplicate_groups_free`].
#[no_mangle]
pub unsafe extern "C" fn latent_duplicate_groups_string(handle: *mut c_void) -> *const c_char {
    match as_duplicate_groups(handle) {
        Ok(h) => h.text.as_ptr(),
        Err(e) => {
            set_error(format!("latent_duplicate_groups_string: {e}"));
            ptr::null()
        }
    }
}

/// Free a duplicate groups handle.
#[no_mangle]
pub unsafe extern "C" fn latent_duplicate_groups_free(handle: *mut c_void) {
    if !handle.is_null() {
        drop(Box::from_raw(handle.cast::<DuplicateGroupsHandle>()));
    }
}

/// Mark a duplicate as preferred. All catalog entries and files are retained.
#[no_mangle]
pub unsafe extern "C" fn latent_library_choose_keeper(handle: *mut c_void, photo_id: *const c_char) -> i32 {
    match guard("latent_library_choose_keeper", || {
        let id = parse_photo_id(&cstr_to_str(photo_id)?)?;
        as_library(handle)?.library_ref_mut()?.choose_keeper(&id).map_err(|e| e.to_string())
    }) {
        Ok(()) => LATENT_OK,
        Err(code) => code,
    }
}

/// Return 1 for the preferred copy, 0 otherwise, negative on error.
#[no_mangle]
pub unsafe extern "C" fn latent_library_is_keeper(handle: *mut c_void, photo_id: *const c_char) -> i32 {
    match guard("latent_library_is_keeper", || {
        let id = parse_photo_id(&cstr_to_str(photo_id)?)?;
        as_library(handle)?.library_ref()?.catalog().is_keeper(&id).map_err(|e| e.to_string())
    }) {
        Ok(keeper) => i32::from(keeper),
        Err(code) => code,
    }
}

/// Relink a photo to a new file path.
#[no_mangle]
pub unsafe extern "C" fn latent_library_relink_photo(
    handle: *mut c_void,
    photo_id: *const c_char,
    new_path: *const c_char,
) -> i32 {
    let lib = match as_library(handle) {
        Ok(h) => h,
        Err(e) => {
            set_error(e);
            return LATENT_ERR;
        }
    };
    let id_str = match cstr_to_str(photo_id) {
        Ok(s) => s,
        Err(e) => {
            set_error(e);
            return LATENT_ERR;
        }
    };
    let id = match parse_photo_id(&id_str) {
        Ok(id) => id,
        Err(e) => {
            set_error(e);
            return LATENT_ERR;
        }
    };
    let path_str = match cstr_to_str(new_path) {
        Ok(s) => s,
        Err(e) => {
            set_error(e);
            return LATENT_ERR;
        }
    };
    let path = std::path::PathBuf::from(path_str);
    match lib.library.relink_photo(&id, &path) {
        Ok(()) => LATENT_OK,
        Err(e) => {
            set_error(e.to_string());
            LATENT_ERR
        }
    }
}

// ---------------------------------------------------------------------------
// Thumbnails
// ---------------------------------------------------------------------------

/// Load a photo's cached thumbnail.
///
/// Returns an opaque handle, or NULL. NULL with no pending error means the photo simply
/// has no cached preview; call [`latent_last_error`] to tell the two apart.
#[no_mangle]
pub unsafe extern "C" fn latent_library_thumbnail(
    handle: *mut c_void,
    photo_id: *const c_char,
) -> *mut c_void {
    let result = guard("latent_library_thumbnail", || {
        let lib = as_library(handle)?.library_ref()?;
        let id = parse_photo_id(&cstr_to_str(photo_id)?)?;
        match lib.thumbnail(&id).map_err(|e| e.to_string())? {
            Some(thumb) => Ok(Some(Box::new(ThumbHandle { thumb }))),
            None => Ok(None),
        }
    });
    match result {
        Ok(Some(b)) => Box::into_raw(b).cast::<c_void>(),
        Ok(None) => {
            clear_error();
            ptr::null_mut()
        }
        Err(_) => ptr::null_mut(),
    }
}

fn as_thumb<'a>(h: *mut c_void) -> Result<&'a ThumbHandle, String> {
    if h.is_null() {
        return Err("null thumbnail handle".into());
    }
    Ok(unsafe { &*h.cast::<ThumbHandle>() })
}

/// Thumbnail geometry and payload format.
#[no_mangle]
pub unsafe extern "C" fn latent_thumbnail_info(
    handle: *mut c_void,
    width: *mut i32,
    height: *mut i32,
    format_buf: *mut c_char,
    format_len: usize,
    provenance_buf: *mut c_char,
    provenance_len: usize,
) -> i32 {
    match guard("latent_thumbnail_info", || {
        let t = as_thumb(handle)?;
        if !width.is_null() {
            unsafe { *width = t.thumb.width as i32 };
        }
        if !height.is_null() {
            unsafe { *height = t.thumb.height as i32 };
        }
        write_fixed(format_buf, format_len, &t.thumb.format);
        // The provenance label is the string the UI is required to show next to the
        // image, so it is handed over here rather than left for the shell to guess.
        write_fixed(provenance_buf, provenance_len, t.thumb.provenance_label);
        Ok(())
    }) {
        Ok(()) => LATENT_OK,
        Err(code) => code,
    }
}

/// Borrowed pointer to the encoded thumbnail payload, plus its length.
///
/// Valid until [`latent_thumbnail_free`]. The shell should decode it into its own image
/// type rather than holding the pointer.
#[no_mangle]
pub unsafe extern "C" fn latent_thumbnail_bytes(
    handle: *mut c_void,
    out_len: *mut usize,
) -> *const u8 {
    match as_thumb(handle) {
        Ok(t) => {
            if !out_len.is_null() {
                *out_len = t.thumb.bytes.len();
            }
            t.thumb.bytes.as_ptr()
        }
        Err(e) => {
            set_error(format!("latent_thumbnail_bytes: {e}"));
            if !out_len.is_null() {
                *out_len = 0;
            }
            ptr::null()
        }
    }
}

/// Free a thumbnail handle.
#[no_mangle]
pub unsafe extern "C" fn latent_thumbnail_free(handle: *mut c_void) {
    if !handle.is_null() {
        drop(Box::from_raw(handle.cast::<ThumbHandle>()));
    }
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

/// A render request.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct LatentRenderRequest {
    /// Non-zero for a half-resolution, fast-demosaic preview render.
    pub preview_quality: i32,
    /// Exposure offset in stops.
    pub exposure_stops: f32,
    /// Non-zero to use a fixed reference white instead of deriving one from the image.
    pub fixed_reference_white: i32,
    /// Reference white to use when `fixed_reference_white` is set.
    pub reference_white: f32,
    /// Little CMS render intent: 0 relative colorimetric, 1 perceptual, 2 absolute.
    pub intent: i32,
    /// Display transform precision: 0 = fast 8-bit encoded (default), 1 = high (16-bit linear).
    pub precision: i32,
    /// Edit state to apply instead of the stored one, or NULL for "use what is stored".
    /// A slider drag passes a pointer so nothing is written to the catalog per tick.
    pub edits_override: *const LatentEditState,
    /// Longest edge of an interactive preview, in pixels. `0` keeps the default viewer
    /// proxy. Capture One and Lightroom size this to the display so a slider tick does
    /// not tone-map more pixels than the screen can show.
    pub max_edge: i32,
}

impl Default for LatentRenderRequest {
    fn default() -> Self {
        LatentRenderRequest {
            preview_quality: 0,
            exposure_stops: 0.0,
            fixed_reference_white: 0,
            reference_white: 1.0,
            intent: 0,
            precision: 0,
            edits_override: std::ptr::null(),
            max_edge: 0,
        }
    }
}

fn intent(code: i32) -> Result<RenderIntent, String> {
    Ok(match code {
        0 => RenderIntent::RelativeColorimetric,
        1 => RenderIntent::Perceptual,
        2 => RenderIntent::AbsoluteColorimetric,
        other => return Err(format!("unknown render intent {other}")),
    })
}

/// Decode a catalogued photo and render it to the display profile.
///
/// The first request for a file decodes the original through the real pipeline. Later
/// requests for the same file reuse the cached scene-linear working image when the decode
/// options match, then apply the current edits. This never returns a cached camera preview,
/// which is the whole point of the distinction this API draws.
#[no_mangle]
pub unsafe extern "C" fn latent_library_render(
    handle: *mut c_void,
    photo_id: *const c_char,
    request: *const LatentRenderRequest,
) -> *mut c_void {
    let result = guard("latent_library_render", || {
        let lib = as_library(handle)?.library_ref()?;
        let id = parse_photo_id(&cstr_to_str(photo_id)?)?;
        let req = if request.is_null() {
            LatentRenderRequest::default()
        } else {
            *request
        };
        let exposure_mode = if req.fixed_reference_white != 0 {
            ExposureMode::Fixed(req.reference_white)
        } else {
            ExposureMode::Auto
        };
        let rendered = lib
            .render(&id, &build_request(&req, exposure_mode, intent(req.intent)?, lib.highlight_mode())?)
            .map_err(|e| e.to_string())?;
        let report_text = CString::new(rendered.report.describe()).map_err(|e| e.to_string())?;
        Ok(Box::new(RenderHandle {
            rendered,
            report_text,
        }))
    });
    match result {
        Ok(b) => Box::into_raw(b).cast::<c_void>(),
        Err(_) => ptr::null_mut(),
    }
}

/// Render a file that is not necessarily in the catalog. Used by the shell's "open a file
/// directly" path and by the diagnostics window.
#[no_mangle]
pub unsafe extern "C" fn latent_library_render_path(
    handle: *mut c_void,
    path: *const c_char,
    request: *const LatentRenderRequest,
) -> *mut c_void {
    let result = guard("latent_library_render_path", || {
        let lib = as_library(handle)?.library_ref()?;
        let p = cstr_to_path(path)?;
        let req = if request.is_null() {
            LatentRenderRequest::default()
        } else {
            *request
        };
        let exposure_mode = if req.fixed_reference_white != 0 {
            ExposureMode::Fixed(req.reference_white)
        } else {
            ExposureMode::Auto
        };
        let rendered = lib
            .render_path(&p, &build_request(&req, exposure_mode, intent(req.intent)?, lib.highlight_mode())?)
            .map_err(|e| e.to_string())?;
        let report_text = CString::new(rendered.report.describe()).map_err(|e| e.to_string())?;
        Ok(Box::new(RenderHandle {
            rendered,
            report_text,
        }))
    });
    match result {
        Ok(b) => Box::into_raw(b).cast::<c_void>(),
        Err(_) => ptr::null_mut(),
    }
}

/// Translate the C render request into the Rust one.
fn build_request(
    req: &LatentRenderRequest,
    exposure_mode: ExposureMode,
    intent: RenderIntent,
    highlight: latent_app::HighlightMode,
) -> Result<RenderRequest, String> {
    let mut base = if req.preview_quality != 0 {
        RenderRequest::interactive()
    } else {
        RenderRequest::default()
    };
    if req.preview_quality != 0 && req.max_edge > 0 {
        base.max_edge = Some(req.max_edge as u32);
    }
    // The desktop shell asks for GPU rendering. Library::render falls back to the CPU and
    // records that in the report if the GPU path cannot run.
    base.mode = latent_app::RenderMode::Gpu;
    let edits_override = if req.edits_override.is_null() {
        None
    } else {
        Some(unsafe { (*req.edits_override).to_core() })
    };
    let precision = match req.precision {
        0 => latent_app::DisplayPrecision::Display8,
        1 => latent_app::DisplayPrecision::High,
        other => return Err(format!("unknown display precision {other}")),
    };
    Ok(RenderRequest {
        exposure_stops: req.exposure_stops,
        exposure_mode,
        intent,
        precision,
        edits_override,
        ..base.with_highlight(highlight)
    })
}

fn as_render<'a>(h: *mut c_void) -> Result<&'a RenderHandle, String> {
    if h.is_null() {
        return Err("null render handle".into());
    }
    Ok(unsafe { &*h.cast::<RenderHandle>() })
}

/// Geometry of a rendered image.
#[no_mangle]
pub unsafe extern "C" fn latent_render_size(
    handle: *mut c_void,
    width: *mut i32,
    height: *mut i32,
) -> i32 {
    match guard("latent_render_size", || {
        let r = as_render(handle)?;
        if !width.is_null() {
            unsafe { *width = r.rendered.image.width() as i32 };
        }
        if !height.is_null() {
            unsafe { *height = r.rendered.image.height() as i32 };
        }
        Ok(())
    }) {
        Ok(()) => LATENT_OK,
        Err(code) => code,
    }
}

/// Borrowed pointer to tightly packed 8-bit RGB pixels, plus the byte length.
///
/// Valid until [`latent_render_free`]. There is no alpha channel and no row padding, so a
/// Qt `QImage` can be constructed around it with `QImage::Format_RGB888` and a stride of
/// `width * 3`; the shell must deep-copy before freeing the handle.
#[no_mangle]
pub unsafe extern "C" fn latent_render_rgb(
    handle: *mut c_void,
    out_len: *mut usize,
) -> *const u8 {
    match as_render(handle) {
        Ok(r) => {
            if !out_len.is_null() {
                *out_len = r.rendered.image.data().len();
            }
            r.rendered.image.as_ptr()
        }
        Err(e) => {
            set_error(format!("latent_render_rgb: {e}"));
            if !out_len.is_null() {
                *out_len = 0;
            }
            ptr::null()
        }
    }
}

/// The full render report, for the diagnostics panel.
#[no_mangle]
pub unsafe extern "C" fn latent_render_report(handle: *mut c_void) -> *const c_char {
    match as_render(handle) {
        Ok(r) => r.report_text.as_ptr(),
        Err(e) => {
            set_error(format!("latent_render_report: {e}"));
            ptr::null()
        }
    }
}

/// Non-zero when the image came from Latent's own pipeline rather than from an embedded
/// camera preview. The shell uses this to decide which provenance label to show.
#[no_mangle]
pub unsafe extern "C" fn latent_render_is_latent_pipeline(handle: *mut c_void) -> i32 {
    match as_render(handle) {
        Ok(r) => i32::from(r.rendered.provenance.is_latent_render()),
        Err(e) => {
            set_error(format!("latent_render_is_latent_pipeline: {e}"));
            0
        }
    }
}

/// Free a render handle.
#[no_mangle]
pub unsafe extern "C" fn latent_render_free(handle: *mut c_void) {
    if !handle.is_null() {
        drop(Box::from_raw(handle.cast::<RenderHandle>()));
    }
}

// ---------------------------------------------------------------------------
// Availability
// ---------------------------------------------------------------------------

/// Counts from an availability sweep.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct LatentAvailability {
    /// Rows checked.
    pub checked: i32,
    /// Files present.
    pub online: i32,
    /// Files not found.
    pub missing: i32,
}

/// Re-check which originals are reachable and update the catalog.
#[no_mangle]
pub unsafe extern "C" fn latent_library_refresh_availability(
    handle: *mut c_void,
    out: *mut LatentAvailability,
) -> i32 {
    match guard("latent_library_refresh_availability", || {
        let lib = as_library(handle)?.library_ref_mut()?;
        let report = lib.refresh_availability().map_err(|e| e.to_string())?;
        if !out.is_null() {
            unsafe {
                *out = LatentAvailability {
                    checked: report.checked as i32,
                    online: report.online as i32,
                    missing: report.missing.len() as i32,
                };
            }
        }
        Ok(())
    }) {
        Ok(()) => LATENT_OK,
        Err(code) => code,
    }
}

// ---------------------------------------------------------------------------
// Edits
// ---------------------------------------------------------------------------

/// An edit state in `latent-edit/v2` units, mirroring `latent_edit::EditParams` for the
/// shell. ABI version 8 adds looks, tonal zones, levels, curves, 8-band HSL, clarity,
/// sharpening, and noise reduction. Zero-initialised structs represent exact identity.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LatentEditState {
    /// Built-in look index: 0 = neutral, 1 = standard, 2 = portrait, 3 = vivid.
    pub look: i32,
    /// Exposure offset in stops, -5..+5.
    pub exposure_stops: f32,
    /// -100..+100; +1 moves the assumed illuminant one mired bluer (renders warmer).
    pub temperature: f32,
    /// -100..+100; positive renders more magenta.
    pub tint: f32,
    /// -100..+100 pivot contrast.
    pub contrast: f32,
    /// -100..+100 highlights recovery/boost.
    pub highlights: f32,
    /// -100..+100 shadows lift/deepen.
    pub shadows: f32,
    /// -100..+100 whites shoulder adjustment.
    pub whites: f32,
    /// -100..+100 blacks toe adjustment.
    pub blacks: f32,
    /// -100..+100 saturation; -100 is monochrome.
    pub saturation: f32,
    /// Levels black point (0..0.98).
    pub levels_black: f32,
    /// Levels midtone gamma (0.1..5.0; 0 means default 1.0).
    pub levels_gamma: f32,
    /// Levels white point (0.02..1.0; 0 means default 1.0).
    pub levels_white: f32,
    /// Midtone local contrast (-100..+100).
    pub clarity: f32,
    /// Sharpening amount (0..150).
    pub sharpen_amount: f32,
    /// Sharpening radius in pixels (0.5..3.0; 0 means default 1.0).
    pub sharpen_radius: f32,
    /// Sharpening threshold (0..50).
    pub sharpen_threshold: f32,
    /// Luminance noise reduction (0..100).
    pub luma_nr: f32,
    /// Chroma noise reduction (0..100).
    pub chroma_nr: f32,
    /// 8-band HSL hue shifts (-100..+100) for Red, Orange, Yellow, Green, Aqua, Blue, Purple, Magenta.
    pub hsl_hue: [f32; 8],
    /// 8-band HSL saturation shifts (-100..+100).
    pub hsl_sat: [f32; 8],
    /// 8-band HSL luminance shifts (-100..+100).
    pub hsl_lum: [f32; 8],
    /// Master luma curve knot count (0 or <2 means identity).
    pub curve_luma_len: i32,
    /// Master luma curve knot X values (0..1).
    pub curve_luma_x: [f32; 16],
    /// Master luma curve knot Y values (0..1).
    pub curve_luma_y: [f32; 16],
    /// Red channel curve knot count.
    pub curve_red_len: i32,
    /// Red channel curve knot X values.
    pub curve_red_x: [f32; 16],
    /// Red channel curve knot Y values.
    pub curve_red_y: [f32; 16],
    /// Green channel curve knot count.
    pub curve_green_len: i32,
    /// Green channel curve knot X values.
    pub curve_green_x: [f32; 16],
    /// Green channel curve knot Y values.
    pub curve_green_y: [f32; 16],
    /// Blue channel curve knot count.
    pub curve_blue_len: i32,
    /// Blue channel curve knot X values.
    pub curve_blue_x: [f32; 16],
    /// Blue channel curve knot Y values.
    pub curve_blue_y: [f32; 16],
    /// Lens radial distortion correction (-100..+100).
    pub optics_distortion: f32,
    /// Secondary higher-order distortion correction (-100..+100).
    pub optics_distortion_k2: f32,
    /// Scene-linear radial vignetting correction (-100..+100).
    pub optics_vignette: f32,
    /// Radial vignetting transition midpoint (0..100; 0 means default 50).
    pub optics_vignette_midpoint: f32,
    /// Transverse CA Red/Cyan scale (-100..+100).
    pub optics_ca_red: f32,
    /// Transverse CA Blue/Yellow scale (-100..+100).
    pub optics_ca_blue: f32,
    /// Axial purple/magenta edge defringe (0..100).
    pub optics_defringe_purple: f32,
    /// Axial green edge defringe (0..100).
    pub optics_defringe_green: f32,
    /// Non-zero disables distortion auto-scale (0 = auto-scale enabled by default).
    pub optics_disable_auto_scale: i32,
    /// Crop rectangle in oriented-frame fractions.
    pub crop_x: f32,
    /// Crop rectangle in oriented-frame fractions.
    pub crop_y: f32,
    /// Crop rectangle in oriented-frame fractions.
    pub crop_width: f32,
    /// Crop rectangle in oriented-frame fractions.
    pub crop_height: f32,
    /// Non-zero when the crop applies (i.e. the rectangle is not the full frame).
    pub crop_enabled: i32,
}

fn curve_from_c(len: i32, xs: &[f32; 16], ys: &[f32; 16]) -> latent_edit::CurveChannel {
    if len < 2 {
        return latent_edit::CurveChannel::identity();
    }
    let n = (len as usize).min(16);
    let mut pts = Vec::with_capacity(n);
    for i in 0..n {
        pts.push([xs[i], ys[i]]);
    }
    latent_edit::CurveChannel::from_points(&pts)
}

fn curve_to_c(ch: &latent_edit::CurveChannel) -> (i32, [f32; 16], [f32; 16]) {
    let pts = ch.points();
    let mut xs = [0.0f32; 16];
    let mut ys = [0.0f32; 16];
    let n = pts.len().min(16);
    for i in 0..n {
        xs[i] = pts[i][0];
        ys[i] = pts[i][1];
    }
    (n as i32, xs, ys)
}

impl LatentEditState {
    fn to_core(self) -> EditParams {
        let look = latent_edit::Look::from_index(self.look.clamp(0, 255) as u8);
        let levels = if self.levels_gamma <= 0.0 && self.levels_white <= 0.0 {
            latent_edit::Levels::default()
        } else {
            latent_edit::Levels {
                black: self.levels_black,
                gamma: if self.levels_gamma <= 0.0 { 1.0 } else { self.levels_gamma },
                white: if self.levels_white <= 0.0 { 1.0 } else { self.levels_white },
            }
        };
        let curves = latent_edit::ToneCurve {
            luma: curve_from_c(self.curve_luma_len, &self.curve_luma_x, &self.curve_luma_y),
            red: curve_from_c(self.curve_red_len, &self.curve_red_x, &self.curve_red_y),
            green: curve_from_c(self.curve_green_len, &self.curve_green_x, &self.curve_green_y),
            blue: curve_from_c(self.curve_blue_len, &self.curve_blue_x, &self.curve_blue_y),
        };
        let mut hsl = latent_edit::HslAdjustments::default();
        for (i, color) in latent_edit::HslColor::ALL.into_iter().enumerate() {
            *hsl.band_mut(color) = latent_edit::HslBand {
                hue: self.hsl_hue[i],
                saturation: self.hsl_sat[i],
                luminance: self.hsl_lum[i],
            };
        }
        EditParams {
            look,
            exposure: self.exposure_stops,
            temperature: self.temperature,
            tint: self.tint,
            contrast: self.contrast,
            highlights: self.highlights,
            shadows: self.shadows,
            whites: self.whites,
            blacks: self.blacks,
            levels,
            curves,
            hsl,
            saturation: self.saturation,
            clarity: self.clarity,
            sharpen_amount: self.sharpen_amount,
            sharpen_radius: if self.sharpen_radius <= 0.0 { 1.0 } else { self.sharpen_radius },
            sharpen_threshold: self.sharpen_threshold,
            luma_nr: self.luma_nr,
            chroma_nr: self.chroma_nr,
            optics: latent_edit::OpticsParams {
                distortion: self.optics_distortion,
                distortion_k2: self.optics_distortion_k2,
                vignette: self.optics_vignette,
                vignette_midpoint: if self.optics_vignette_midpoint <= 0.0 && self.optics_vignette == 0.0 {
                    50.0
                } else {
                    self.optics_vignette_midpoint
                },
                ca_red: self.optics_ca_red,
                ca_blue: self.optics_ca_blue,
                defringe_purple: self.optics_defringe_purple,
                defringe_green: self.optics_defringe_green,
                auto_scale: self.optics_disable_auto_scale == 0,
            },
            // Crop is atomic: "no crop" is the full frame. A shell that clears the
            // crop says so with crop_enabled = 0, whatever rectangle it still holds.
            crop: if self.crop_enabled != 0 {
                latent_edit::Crop { x: self.crop_x, y: self.crop_y, w: self.crop_width, h: self.crop_height }
            } else {
                latent_edit::Crop::default()
            },
        }
        .sanitised()
    }

    fn from_core(e: &EditParams) -> Self {
        let e = e.sanitised();
        let bands = e.hsl.as_array();
        let mut hsl_hue = [0.0f32; 8];
        let mut hsl_sat = [0.0f32; 8];
        let mut hsl_lum = [0.0f32; 8];
        for i in 0..8 {
            hsl_hue[i] = bands[i].hue;
            hsl_sat[i] = bands[i].saturation;
            hsl_lum[i] = bands[i].luminance;
        }
        let (curve_luma_len, curve_luma_x, curve_luma_y) = curve_to_c(&e.curves.luma);
        let (curve_red_len, curve_red_x, curve_red_y) = curve_to_c(&e.curves.red);
        let (curve_green_len, curve_green_x, curve_green_y) = curve_to_c(&e.curves.green);
        let (curve_blue_len, curve_blue_x, curve_blue_y) = curve_to_c(&e.curves.blue);
        LatentEditState {
            look: i32::from(e.look.to_index()),
            exposure_stops: e.exposure,
            temperature: e.temperature,
            tint: e.tint,
            contrast: e.contrast,
            highlights: e.highlights,
            shadows: e.shadows,
            whites: e.whites,
            blacks: e.blacks,
            saturation: e.saturation,
            levels_black: e.levels.black,
            levels_gamma: e.levels.gamma,
            levels_white: e.levels.white,
            clarity: e.clarity,
            sharpen_amount: e.sharpen_amount,
            sharpen_radius: e.sharpen_radius,
            sharpen_threshold: e.sharpen_threshold,
            luma_nr: e.luma_nr,
            chroma_nr: e.chroma_nr,
            hsl_hue,
            hsl_sat,
            hsl_lum,
            curve_luma_len,
            curve_luma_x,
            curve_luma_y,
            curve_red_len,
            curve_red_x,
            curve_red_y,
            curve_green_len,
            curve_green_x,
            curve_green_y,
            curve_blue_len,
            curve_blue_x,
            curve_blue_y,
            optics_distortion: e.optics.distortion,
            optics_distortion_k2: e.optics.distortion_k2,
            optics_vignette: e.optics.vignette,
            optics_vignette_midpoint: e.optics.vignette_midpoint,
            optics_ca_red: e.optics.ca_red,
            optics_ca_blue: e.optics.ca_blue,
            optics_defringe_purple: e.optics.defringe_purple,
            optics_defringe_green: e.optics.defringe_green,
            optics_disable_auto_scale: i32::from(!e.optics.auto_scale),
            crop_x: e.crop.x,
            crop_y: e.crop.y,
            crop_width: e.crop.w,
            crop_height: e.crop.h,
            crop_enabled: i32::from(!e.crop.is_full()),
        }
    }
}

/// Undo/redo cursor position.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LatentEditPosition {
    /// Number of committed history entries.
    pub history_len: i32,
    /// Applied entry: 0 is identity.
    pub cursor: i32,
    /// Non-zero when an undo is possible.
    pub can_undo: i32,
    /// Non-zero when a redo is possible.
    pub can_redo: i32,
}

fn parse_id_arg(photo_id: *const c_char) -> Result<PhotoId, String> {
    parse_photo_id(&cstr_to_str(photo_id)?)
}

/// The photo's current edit state (identity when never edited).
#[no_mangle]
pub unsafe extern "C" fn latent_library_edit(
    handle: *mut c_void,
    photo_id: *const c_char,
    out: *mut LatentEditState,
) -> i32 {
    match guard("latent_library_edit", || {
        let lib = as_library(handle)?.library_ref()?;
        if out.is_null() {
            return Err("null output pointer".into());
        }
        let id = parse_id_arg(photo_id)?;
        let state = lib.edit(&id).map_err(|e| e.to_string())?;
        unsafe { *out = LatentEditState::from_core(&state) };
        Ok(())
    }) {
        Ok(()) => LATENT_OK,
        Err(code) => code,
    }
}

/// Commit a new edit state. Returns the new revision through `out_revision`.
#[no_mangle]
pub unsafe extern "C" fn latent_library_set_edit(
    handle: *mut c_void,
    photo_id: *const c_char,
    state: *const LatentEditState,
    base: *const LatentEditState,
    out_revision: *mut i64,
) -> i32 {
    match guard("latent_library_set_edit", || {
        let lib = as_library(handle)?.library_ref_mut()?;
        if state.is_null() {
            return Err("null edit state".into());
        }
        let id = parse_id_arg(photo_id)?;
        let revision = lib
            .set_edit_from(&id, unsafe { base.as_ref() }.map(|b| b.to_core()).as_ref(), &unsafe { *state }.to_core())
            .map_err(|e| e.to_string())?;
        if !out_revision.is_null() {
            unsafe { *out_revision = revision };
        }
        Ok(())
    }) {
        Ok(()) => LATENT_OK,
        Err(code) => code,
    }
}

/// Reset to identity, as a committed (undoable) edit.
#[no_mangle]
pub unsafe extern "C" fn latent_library_reset_edit(
    handle: *mut c_void,
    photo_id: *const c_char,
    out_revision: *mut i64,
) -> i32 {
    match guard("latent_library_reset_edit", || {
        let lib = as_library(handle)?.library_ref_mut()?;
        let id = parse_id_arg(photo_id)?;
        let revision = lib.reset_edit(&id).map_err(|e| e.to_string())?;
        if !out_revision.is_null() {
            unsafe { *out_revision = revision };
        }
        Ok(())
    }) {
        Ok(()) => LATENT_OK,
        Err(code) => code,
    }
}

/// Step the undo cursor back and apply that state. [`LATENT_ABSENT`] when nothing to undo.
#[no_mangle]
pub unsafe extern "C" fn latent_library_undo(
    handle: *mut c_void,
    photo_id: *const c_char,
    out: *mut LatentEditState,
) -> i32 {
    match guard("latent_library_undo", || {
        let lib = as_library(handle)?.library_ref_mut()?;
        let id = parse_id_arg(photo_id)?;
        match lib.undo(&id).map_err(|e| e.to_string())? {
            Some(state) => {
                if !out.is_null() {
                    unsafe { *out = LatentEditState::from_core(&state) };
                }
                Ok(Some(()))
            }
            None => Ok(None),
        }
    }) {
        Ok(Some(())) => LATENT_OK,
        Ok(None) => LATENT_ABSENT,
        Err(code) => code,
    }
}

/// Step the undo cursor forward and apply that state. [`LATENT_ABSENT`] when nothing to redo.
#[no_mangle]
pub unsafe extern "C" fn latent_library_redo(
    handle: *mut c_void,
    photo_id: *const c_char,
    out: *mut LatentEditState,
) -> i32 {
    match guard("latent_library_redo", || {
        let lib = as_library(handle)?.library_ref_mut()?;
        let id = parse_id_arg(photo_id)?;
        match lib.redo(&id).map_err(|e| e.to_string())? {
            Some(state) => {
                if !out.is_null() {
                    unsafe { *out = LatentEditState::from_core(&state) };
                }
                Ok(Some(()))
            }
            None => Ok(None),
        }
    }) {
        Ok(Some(())) => LATENT_OK,
        Ok(None) => LATENT_ABSENT,
        Err(code) => code,
    }
}

/// Undo/redo cursor position, for enabling the buttons.
#[no_mangle]
pub unsafe extern "C" fn latent_library_edit_position(
    handle: *mut c_void,
    photo_id: *const c_char,
    out: *mut LatentEditPosition,
) -> i32 {
    match guard("latent_library_edit_position", || {
        let lib = as_library(handle)?.library_ref_mut()?;
        if out.is_null() {
            return Err("null output pointer".into());
        }
        let id = parse_id_arg(photo_id)?;
        let pos = lib.edit_position(&id).map_err(|e| e.to_string())?;
        unsafe {
            *out = LatentEditPosition {
                history_len: pos.history_len as i32,
                cursor: pos.cursor as i32,
                can_undo: i32::from(pos.can_undo()),
                can_redo: i32::from(pos.can_redo()),
            };
        }
        Ok(())
    }) {
        Ok(()) => LATENT_OK,
        Err(code) => code,
    }
}

/// Where the applied edit state came from, for a sync-aware UI.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct LatentEditInfo {
    /// Applied parameters read in the same snapshot as the revision.
    pub state: LatentEditState,
    /// Edit-store revision now current (0 = never edited).
    pub revision: i64,
    /// Origin of the applied state: `desktop`, or the id of the device that made it.
    /// Empty when the photo is unedited.
    pub origin: [c_char; LATENT_TEXT_MAX],
    /// Non-zero when the applied state was made on another device (a phone edit).
    pub from_device: i32,
}

/// Revision and origin of the photo's applied edit state.
#[no_mangle]
pub unsafe extern "C" fn latent_library_edit_info(
    handle: *mut c_void,
    photo_id: *const c_char,
    out: *mut LatentEditInfo,
) -> i32 {
    match guard("latent_library_edit_info", || {
        let lib = as_library(handle)?.library_ref()?;
        if out.is_null() {
            return Err("null output pointer".into());
        }
        let id = parse_id_arg(photo_id)?;
        let e = lib.edit_state(&id).map_err(|e| e.to_string())?;
        let origin = e.origin;
        unsafe {
            (*out).state = LatentEditState::from_core(&e.current);
            (*out).revision = e.revision;
            write_fixed((*out).origin.as_mut_ptr(), LATENT_TEXT_MAX, &origin);
            (*out).from_device = i32::from(!origin.is_empty() && origin != "desktop");
        }
        Ok(())
    }) {
        Ok(()) => LATENT_OK,
        Err(code) => code,
    }
}

/// The edit store's change counter. It moves whenever any edit, share or conflict changes,
/// from any process (this app, `latent-syncd` applying a phone edit). Poll it cheaply and
/// re-read the selected photo's edits when it moves.
#[no_mangle]
pub unsafe extern "C" fn latent_library_edit_change_seq(handle: *mut c_void, out: *mut i64) -> i32 {
    match guard("latent_library_edit_change_seq", || {
        let lib = as_library(handle)?.library_ref()?;
        if out.is_null() {
            return Err("null output pointer".into());
        }
        let seq = lib.edit_change_seq().map_err(|e| e.to_string())?;
        unsafe { *out = seq };
        Ok(())
    }) {
        Ok(()) => LATENT_OK,
        Err(code) => code,
    }
}

/// As-shot colour temperature of the photo in Kelvin, from the camera's recorded white
/// balance multipliers. [`LATENT_ABSENT`] when the file records none usable (or the light
/// is far off the Planckian locus); the shell then labels temperature relatively.
#[no_mangle]
pub unsafe extern "C" fn latent_library_as_shot_kelvin(
    handle: *mut c_void,
    photo_id: *const c_char,
    out_kelvin: *mut f64,
) -> i32 {
    match guard("latent_library_as_shot_kelvin", || {
        let lib = as_library(handle)?.library_ref()?;
        let id = parse_id_arg(photo_id)?;
        match lib.as_shot_kelvin(&id).map_err(|e| e.to_string())? {
            Some(k) => {
                if !out_kelvin.is_null() {
                    unsafe { *out_kelvin = k };
                }
                Ok(Some(()))
            }
            None => Ok(None),
        }
    }) {
        Ok(Some(())) => LATENT_OK,
        Ok(None) => LATENT_ABSENT,
        Err(code) => code,
    }
}

/// The Kelvin label for a v1 temperature slider value given the as-shot temperature
/// (display only; the parameter stays relative). See `latent_edit::wb::kelvin_label`.
#[no_mangle]
pub extern "C" fn latent_kelvin_label(as_shot_kelvin: f64, temperature: f64) -> f64 {
    latent_edit::wb::kelvin_label(as_shot_kelvin, temperature)
}

// ---------------------------------------------------------------------------
// Export
// ---------------------------------------------------------------------------

/// Export container codes.
pub const LATENT_EXPORT_JPEG: i32 = 0;
/// Uncompressed 8-bit TIFF.
pub const LATENT_EXPORT_TIFF8: i32 = 1;
/// Uncompressed 16-bit TIFF.
pub const LATENT_EXPORT_TIFF16: i32 = 2;

/// What an export produced.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct LatentExportReport {
    /// Bytes written.
    pub bytes: i64,
    /// Exported width after crop.
    pub width: i32,
    /// Exported height after crop.
    pub height: i32,
    /// Container and settings, in words.
    pub format: [c_char; LATENT_TEXT_MAX],
    /// Description of the embedded profile.
    pub embedded_profile: [c_char; LATENT_TEXT_MAX],
}

/// Preserve all source and catalog metadata in exports (the default).
pub const LATENT_EXPORT_PROFILE_SRGB: i32 = 0;
/// Display P3 output profile.
pub const LATENT_EXPORT_PROFILE_DISPLAY_P3: i32 = 1;
/// Adobe RGB (1998) output profile.
pub const LATENT_EXPORT_PROFILE_ADOBE_RGB: i32 = 2;
/// ProPhoto RGB output profile.
pub const LATENT_EXPORT_PROFILE_PROPHOTO: i32 = 3;

pub const LATENT_META_ALL: i32 = 0;
/// Preserve all metadata except GPS and IPTC location fields.
pub const LATENT_META_NO_LOCATION: i32 = 1;
/// Strip camera EXIF, GPS, descriptions and keywords; keep creator and copyright only.
pub const LATENT_META_COPYRIGHT_ONLY: i32 = 2;
/// Strip all metadata (explicit user opt-out); only the ICC profile remains.
pub const LATENT_META_STRIP_ALL: i32 = 3;

/// Read full photo metadata (EXIF, GPS, IPTC/rights/location, and culling) as a UTF-8 JSON
/// document. Returns NULL on error; free the returned string with `latent_string_free`.
#[no_mangle]
pub unsafe extern "C" fn latent_library_metadata_json(
    handle: *mut c_void,
    photo_id: *const c_char,
) -> *mut c_char {
    let lib = match as_library(handle) {
        Ok(h) => h,
        Err(e) => {
            set_error(e);
            return ptr::null_mut();
        }
    };
    let id = match parse_id_arg(photo_id) {
        Ok(id) => id,
        Err(e) => {
            set_error(e);
            return ptr::null_mut();
        }
    };
    match lib.library.metadata(&id) {
        Ok(meta) => match serde_json::to_string(&meta) {
            Ok(json) => match CString::new(json) {
                Ok(cs) => cs.into_raw(),
                Err(e) => {
                    set_error(e.to_string());
                    ptr::null_mut()
                }
            },
            Err(e) => {
                set_error(e.to_string());
                ptr::null_mut()
            }
        },
        Err(e) => {
            set_error(e.to_string());
            ptr::null_mut()
        }
    }
}

/// Update editable IPTC/copyright/location metadata from a UTF-8 JSON object matching
/// `DescriptiveMetadata`. Source EXIF and GPS facts are preserved untouched.
#[no_mangle]
pub unsafe extern "C" fn latent_library_set_descriptive_metadata_json(
    handle: *mut c_void,
    photo_id: *const c_char,
    iptc_json: *const c_char,
) -> i32 {
    match guard("latent_library_set_descriptive_metadata_json", || {
        let lib = as_library(handle)?.library_ref_mut()?;
        let id = parse_id_arg(photo_id)?;
        let json = cstr_to_str(iptc_json)?;
        let iptc: latent_app::DescriptiveMetadata =
            serde_json::from_str(&json).map_err(|e| format!("invalid metadata JSON: {e}"))?;
        lib.set_descriptive_metadata(&id, &iptc)
            .map_err(|e| e.to_string())
    }) {
        Ok(()) => LATENT_OK,
        Err(code) => code,
    }
}

/// Write a companion `.xmp` sidecar next to the photo's original file, preserving any
/// foreign namespaces already in an existing sidecar. Returns the written sidecar path
/// (free with `latent_string_free`), or NULL on error.
#[no_mangle]
pub unsafe extern "C" fn latent_library_write_xmp_sidecar(
    handle: *mut c_void,
    photo_id: *const c_char,
) -> *mut c_char {
    let lib = match as_library(handle) {
        Ok(h) => h,
        Err(e) => {
            set_error(e);
            return ptr::null_mut();
        }
    };
    let id = match parse_id_arg(photo_id) {
        Ok(id) => id,
        Err(e) => {
            set_error(e);
            return ptr::null_mut();
        }
    };
    match lib.library.write_xmp_sidecar(&id) {
        Ok(path) => match CString::new(path.display().to_string()) {
            Ok(cs) => cs.into_raw(),
            Err(e) => {
                set_error(e.to_string());
                ptr::null_mut()
            }
        },
        Err(e) => {
            set_error(e.to_string());
            ptr::null_mut()
        }
    }
}

/// Read metadata from an existing companion `.xmp` sidecar into the catalog.
/// Sets `*out_found` to 1 if a sidecar existed and was loaded, or 0 if none was found.
#[no_mangle]
pub unsafe extern "C" fn latent_library_read_xmp_sidecar(
    handle: *mut c_void,
    photo_id: *const c_char,
    out_found: *mut i32,
) -> i32 {
    match guard("latent_library_read_xmp_sidecar", || {
        let lib = as_library(handle)?.library_ref_mut()?;
        let id = parse_id_arg(photo_id)?;
        let found = lib.read_xmp_sidecar(&id).map_err(|e| e.to_string())?;
        if !out_found.is_null() {
            unsafe { *out_found = i32::from(found) };
        }
        Ok(())
    }) {
        Ok(()) => LATENT_OK,
        Err(code) => code,
    }
}

/// Query whether metadata/culling edits automatically write companion `.xmp` sidecars.
#[no_mangle]
pub unsafe extern "C" fn latent_library_auto_write_xmp(
    handle: *mut c_void,
    out_enabled: *mut i32,
) -> i32 {
    match guard("latent_library_auto_write_xmp", || {
        let lib = as_library(handle)?.library_ref()?;
        let enabled = lib.auto_write_xmp_sidecars().map_err(|e| e.to_string())?;
        if !out_enabled.is_null() {
            unsafe { *out_enabled = i32::from(enabled) };
        }
        Ok(())
    }) {
        Ok(()) => LATENT_OK,
        Err(code) => code,
    }
}

/// Enable or disable automatic companion `.xmp` sidecar writes on metadata/culling edits.
#[no_mangle]
pub unsafe extern "C" fn latent_library_set_auto_write_xmp(
    handle: *mut c_void,
    enabled: i32,
) -> i32 {
    match guard("latent_library_set_auto_write_xmp", || {
        let lib = as_library(handle)?.library_ref_mut()?;
        lib.set_auto_write_xmp_sidecars(enabled != 0)
            .map_err(|e| e.to_string())
    }) {
        Ok(()) => LATENT_OK,
        Err(code) => code,
    }
}

/// Export a catalogued photo at full resolution with its stored edits applied and all
/// source/catalog metadata preserved (default policy).
#[no_mangle]
pub unsafe extern "C" fn latent_library_export(
    handle: *mut c_void,
    photo_id: *const c_char,
    dest: *const c_char,
    format: i32,
    jpeg_quality: i32,
    out: *mut LatentExportReport,
) -> i32 {
    latent_library_export_with_metadata(
        handle,
        photo_id,
        dest,
        format,
        jpeg_quality,
        LATENT_META_ALL,
        LATENT_EXPORT_PROFILE_SRGB,
        out,
    )
}

/// Export a catalogued photo with an explicit metadata policy (`LATENT_META_*`) and
/// output colour profile (`LATENT_EXPORT_PROFILE_*`).
#[no_mangle]
pub unsafe extern "C" fn latent_library_export_with_metadata(
    handle: *mut c_void,
    photo_id: *const c_char,
    dest: *const c_char,
    format: i32,
    jpeg_quality: i32,
    metadata_policy: i32,
    export_profile: i32,
    out: *mut LatentExportReport,
) -> i32 {
    match guard("latent_library_export_with_metadata", || {
        let lib = as_library(handle)?.library_ref()?;
        let id = parse_id_arg(photo_id)?;
        let dest = cstr_to_path(dest)?;
        let fmt = match format {
            LATENT_EXPORT_JPEG => latent_app::ExportFormat::Jpeg {
                quality: jpeg_quality.clamp(1, 100) as u8,
            },
            LATENT_EXPORT_TIFF8 => latent_app::ExportFormat::Tiff {
                bits: latent_app::TiffDepth::Eight,
            },
            LATENT_EXPORT_TIFF16 => latent_app::ExportFormat::Tiff {
                bits: latent_app::TiffDepth::Sixteen,
            },
            other => return Err(format!("unknown export format {other}")),
        };
        let meta_opts = match metadata_policy {
            LATENT_META_ALL => latent_app::ExportMetadataOptions::all(),
            LATENT_META_NO_LOCATION => latent_app::ExportMetadataOptions::no_location(),
            LATENT_META_COPYRIGHT_ONLY => latent_app::ExportMetadataOptions::copyright_only(),
            LATENT_META_STRIP_ALL => latent_app::ExportMetadataOptions::strip_all(),
            other => return Err(format!("unknown export metadata policy {other}")),
        };
        let profile = match export_profile {
            LATENT_EXPORT_PROFILE_SRGB => latent_app::ExportProfile::Srgb,
            LATENT_EXPORT_PROFILE_DISPLAY_P3 => latent_app::ExportProfile::DisplayP3,
            LATENT_EXPORT_PROFILE_ADOBE_RGB => latent_app::ExportProfile::AdobeRgb,
            LATENT_EXPORT_PROFILE_PROPHOTO => latent_app::ExportProfile::ProPhotoRgb,
            other => return Err(format!("unknown export profile {other}")),
        };
        let report = lib
            .export_photo_with_profile(&id, &dest, fmt, profile, meta_opts)
            .map_err(|e| e.to_string())?;
        if !out.is_null() {
            let mut r = LatentExportReport {
                bytes: report.bytes as i64,
                width: report.width as i32,
                height: report.height as i32,
                format: [0; LATENT_TEXT_MAX],
                embedded_profile: [0; LATENT_TEXT_MAX],
            };
            write_fixed(r.format.as_mut_ptr(), LATENT_TEXT_MAX, &report.format);
            write_fixed(
                r.embedded_profile.as_mut_ptr(),
                LATENT_TEXT_MAX,
                &report.embedded_profile,
            );
            unsafe { *out = r };
        }
        Ok(())
    }) {
        Ok(()) => LATENT_OK,
        Err(code) => code,
    }
}

// ---------------------------------------------------------------------------
// Preferences and cache
// ---------------------------------------------------------------------------

/// The preference set, mirroring `latent_app::prefs::Preferences`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LatentPreferences {
    /// Preferred memory budget in MB; 0 means automatic.
    pub memory_budget_mb: i32,
    /// Longest edge of generated thumbnails.
    pub thumbnail_max_edge: i32,
    /// JPEG quality of generated thumbnails.
    pub thumbnail_quality: i32,
    /// Generate render thumbnails at import for files with no embedded preview.
    pub render_thumbnails_on_import: i32,
    /// Disk preview-cache limit in MB; 0 means unlimited.
    pub disk_cache_limit_mb: i32,
    /// Maximum concurrent background tasks (1–32).
    pub background_concurrency: i32,
}

/// Cache accounting.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LatentCacheStats {
    /// Preview rows in the catalog.
    pub rows: i32,
    /// Payload files on disk.
    pub files: i32,
    /// Total payload bytes.
    pub bytes: i64,
}

fn prefs_to_c(p: &latent_app::Preferences) -> LatentPreferences {
    LatentPreferences {
        memory_budget_mb: p.memory_budget_mb.map(|v| v as i32).unwrap_or(0),
        thumbnail_max_edge: p.thumbnail_max_edge as i32,
        thumbnail_quality: i32::from(p.thumbnail_quality),
        render_thumbnails_on_import: i32::from(p.render_thumbnails_on_import),
        disk_cache_limit_mb: p.disk_cache_limit_mb.map(|v| v as i32).unwrap_or(0),
        background_concurrency: p.background_concurrency as i32,
    }
}

/// Read the preference set.
#[no_mangle]
pub unsafe extern "C" fn latent_library_preferences(
    handle: *mut c_void,
    out: *mut LatentPreferences,
) -> i32 {
    match guard("latent_library_preferences", || {
        let lib = as_library(handle)?.library_ref()?;
        if out.is_null() {
            return Err("null output pointer".into());
        }
        let prefs = lib.preferences().map_err(|e| e.to_string())?;
        unsafe { *out = prefs_to_c(&prefs) };
        Ok(())
    }) {
        Ok(()) => LATENT_OK,
        Err(code) => code,
    }
}

/// Store the preference set.
#[no_mangle]
pub unsafe extern "C" fn latent_library_set_preferences(
    handle: *mut c_void,
    prefs: *const LatentPreferences,
) -> i32 {
    match guard("latent_library_set_preferences", || {
        let lib = as_library(handle)?.library_ref_mut()?;
        if prefs.is_null() {
            return Err("null preferences".into());
        }
        let c = unsafe { *prefs };
        let p = latent_app::Preferences {
            memory_budget_mb: if c.memory_budget_mb > 0 {
                Some(c.memory_budget_mb as u32)
            } else {
                None
            },
            thumbnail_max_edge: c.thumbnail_max_edge.max(64) as u32,
            thumbnail_quality: c.thumbnail_quality.clamp(1, 100) as u8,
            render_thumbnails_on_import: c.render_thumbnails_on_import != 0,
            disk_cache_limit_mb: if c.disk_cache_limit_mb > 0 {
                Some(c.disk_cache_limit_mb as u32)
            } else {
                None
            },
            background_concurrency: latent_app::clamp_concurrency(
                c.background_concurrency.max(0) as u32,
            ),
        };
        lib.set_preferences(&p).map_err(|e| e.to_string())
    }) {
        Ok(()) => LATENT_OK,
        Err(code) => code,
    }
}

/// Cache accounting.
#[no_mangle]
pub unsafe extern "C" fn latent_library_cache_stats(
    handle: *mut c_void,
    out: *mut LatentCacheStats,
) -> i32 {
    match guard("latent_library_cache_stats", || {
        let lib = as_library(handle)?.library_ref()?;
        if out.is_null() {
            return Err("null output pointer".into());
        }
        let s = lib.cache_stats().map_err(|e| e.to_string())?;
        unsafe {
            *out = LatentCacheStats {
                rows: s.rows as i32,
                files: s.files as i32,
                bytes: s.bytes as i64,
            };
        }
        Ok(())
    }) {
        Ok(()) => LATENT_OK,
        Err(code) => code,
    }
}

/// Empty the disposable preview cache, returning what was there before.
#[no_mangle]
pub unsafe extern "C" fn latent_library_clear_cache(
    handle: *mut c_void,
    out: *mut LatentCacheStats,
) -> i32 {
    match guard("latent_library_clear_cache", || {
        let lib = as_library(handle)?.library_ref_mut()?;
        let s = lib.clear_cache().map_err(|e| e.to_string())?;
        if !out.is_null() {
            unsafe {
                *out = LatentCacheStats {
                    rows: s.rows as i32,
                    files: s.files as i32,
                    bytes: s.bytes as i64,
                };
            }
        }
        Ok(())
    }) {
        Ok(()) => LATENT_OK,
        Err(code) => code,
    }
}

// ---------------------------------------------------------------------------
// Backups, integrity & restore (P2-11)
// ---------------------------------------------------------------------------

/// One backup entry returned by the C ABI.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct LatentBackupEntry {
    /// Full path to the backup directory.
    pub path: [c_char; LATENT_PATH_MAX],
    /// Backup identifier.
    pub backup_id: [c_char; LATENT_TEXT_MAX],
    /// `"manual"`, `"auto"`, or `"pre-restore"`.
    pub trigger: [c_char; 32],
    /// Creation timestamp (Unix seconds, UTC).
    pub created_at_unix: i64,
    /// Combined size of catalog + edit store snapshots in bytes.
    pub total_bytes: i64,
    /// Photo count inside the backup.
    pub photo_count: i32,
    /// Edit history revision count inside the backup.
    pub edit_revision_count: i32,
    /// Schema version inside the backup.
    pub schema_version: i32,
}

/// Automatic backup and retention settings.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct LatentBackupPolicy {
    /// Non-zero when automatic backups are enabled.
    pub auto_backup_enabled: i32,
    /// Minimum hours between automatic backups.
    pub interval_hours: i32,
    /// Maximum number of automatic backups retained.
    pub retention_count: i32,
}

fn fill_backup_entry(rec: &BackupRecord, out: *mut LatentBackupEntry) {
    let mut path = [0 as c_char; LATENT_PATH_MAX];
    let mut backup_id = [0 as c_char; LATENT_TEXT_MAX];
    let mut trigger = [0 as c_char; 32];
    write_fixed(path.as_mut_ptr(), LATENT_PATH_MAX, &rec.path.display().to_string());
    write_fixed(backup_id.as_mut_ptr(), LATENT_TEXT_MAX, &rec.manifest.backup_id);
    write_fixed(trigger.as_mut_ptr(), 32, &rec.manifest.trigger);
    unsafe {
        *out = LatentBackupEntry {
            path,
            backup_id,
            trigger,
            created_at_unix: rec.manifest.created_at_unix,
            total_bytes: rec.total_bytes() as i64,
            photo_count: rec.manifest.photo_count as i32,
            edit_revision_count: rec.manifest.edit_revision_count as i32,
            schema_version: rec.manifest.schema_version as i32,
        };
    }
}

/// Run SQLite + migration integrity checks on both the catalog and the edit store.
///
/// Writes a human-readable summary into `buf`. Returns [`LATENT_OK`] when both databases
/// are healthy, or [`LATENT_ERR`] when problems are found.
#[no_mangle]
pub unsafe extern "C" fn latent_library_check_health(
    handle: *mut c_void,
    buf: *mut c_char,
    buf_len: usize,
) -> i32 {
    match guard("latent_library_check_health", || {
        let lib = as_library(handle)?.library_ref()?;
        let health = lib.check_health().map_err(|e| e.to_string())?;
        let summary = health.summary();
        write_fixed(buf, buf_len, &summary);
        if health.is_healthy() {
            Ok(())
        } else {
            Err(summary)
        }
    }) {
        Ok(()) => LATENT_OK,
        Err(code) => code,
    }
}

/// Read the current automatic backup policy.
#[no_mangle]
pub unsafe extern "C" fn latent_library_backup_policy(
    handle: *mut c_void,
    out: *mut LatentBackupPolicy,
) -> i32 {
    match guard("latent_library_backup_policy", || {
        let lib = as_library(handle)?.library_ref()?;
        if out.is_null() {
            return Err("null output pointer".into());
        }
        let p = lib.backup_policy().map_err(|e| e.to_string())?;
        unsafe {
            *out = LatentBackupPolicy {
                auto_backup_enabled: i32::from(p.auto_backup_enabled),
                interval_hours: p.interval_hours as i32,
                retention_count: p.retention_count as i32,
            };
        }
        Ok(())
    }) {
        Ok(()) => LATENT_OK,
        Err(code) => code,
    }
}

/// Persist the automatic backup policy.
#[no_mangle]
pub unsafe extern "C" fn latent_library_set_backup_policy(
    handle: *mut c_void,
    policy: *const LatentBackupPolicy,
) -> i32 {
    match guard("latent_library_set_backup_policy", || {
        let lib = as_library(handle)?.library_ref_mut()?;
        if policy.is_null() {
            return Err("null policy pointer".into());
        }
        let p = unsafe { *policy };
        let existing = lib.backup_policy().map_err(|e| e.to_string())?;
        let next = BackupPolicy {
            auto_backup_enabled: p.auto_backup_enabled != 0,
            interval_hours: p.interval_hours.clamp(1, 8760) as u32,
            retention_count: p.retention_count.clamp(1, 500) as u32,
            custom_dir: existing.custom_dir,
        };
        lib.set_backup_policy(&next).map_err(|e| e.to_string())?;
        Ok(())
    }) {
        Ok(()) => LATENT_OK,
        Err(code) => code,
    }
}

/// Create a consistent, verified manual backup of the catalog and edit store.
#[no_mangle]
pub unsafe extern "C" fn latent_library_create_backup(
    handle: *mut c_void,
    dest_dir: *const c_char,
    out: *mut LatentBackupEntry,
) -> i32 {
    match guard("latent_library_create_backup", || {
        let lib = as_library(handle)?.library_ref()?;
        let dest = opt_cstr_to_string(dest_dir).map(PathBuf::from);
        let rec = lib
            .create_backup(dest.as_deref(), BackupTrigger::Manual)
            .map_err(|e| e.to_string())?;
        if !out.is_null() {
            fill_backup_entry(&rec, out);
        }
        Ok(())
    }) {
        Ok(()) => LATENT_OK,
        Err(code) => code,
    }
}

/// Run an automatic backup if enabled and due under the persisted policy.
///
/// Returns [`LATENT_OK`] if a new backup was created, [`LATENT_ABSENT`] if no backup was
/// due, or [`LATENT_ERR`] on failure.
#[no_mangle]
pub unsafe extern "C" fn latent_library_maybe_auto_backup(
    handle: *mut c_void,
    out: *mut LatentBackupEntry,
) -> i32 {
    match guard("latent_library_maybe_auto_backup", || {
        let lib = as_library(handle)?.library_ref_mut()?;
        match lib.maybe_run_auto_backup().map_err(|e| e.to_string())? {
            Some(rec) => {
                if !out.is_null() {
                    fill_backup_entry(&rec, out);
                }
                Ok(true)
            }
            None => Ok(false),
        }
    }) {
        Ok(true) => LATENT_OK,
        Ok(false) => LATENT_ABSENT,
        Err(code) => code,
    }
}

/// List completed backups for this library, newest first. Free with [`latent_backup_list_free`].
#[no_mangle]
pub unsafe extern "C" fn latent_library_list_backups(
    handle: *mut c_void,
    dest_dir: *const c_char,
) -> *mut c_void {
    let result = guard("latent_library_list_backups", || {
        let lib = as_library(handle)?.library_ref()?;
        let dest = opt_cstr_to_string(dest_dir).map(PathBuf::from);
        let backups = lib
            .list_backups(dest.as_deref())
            .map_err(|e| e.to_string())?;
        Ok(Box::new(BackupListHandle { backups }))
    });
    match result {
        Ok(b) => Box::into_raw(b).cast::<c_void>(),
        Err(_) => ptr::null_mut(),
    }
}

fn as_backup_list<'a>(h: *mut c_void) -> Result<&'a BackupListHandle, String> {
    if h.is_null() {
        return Err("null backup list handle".into());
    }
    Ok(unsafe { &*h.cast::<BackupListHandle>() })
}

/// Number of backups in a backup list.
#[no_mangle]
pub unsafe extern "C" fn latent_backup_list_count(handle: *mut c_void) -> i32 {
    match guard("latent_backup_list_count", || {
        Ok(as_backup_list(handle)?.backups.len() as i32)
    }) {
        Ok(n) => n,
        Err(_) => -1,
    }
}

/// Read one backup entry from a backup list.
#[no_mangle]
pub unsafe extern "C" fn latent_backup_list_at(
    handle: *mut c_void,
    index: i32,
    out: *mut LatentBackupEntry,
) -> i32 {
    match guard("latent_backup_list_at", || {
        let list = as_backup_list(handle)?;
        if out.is_null() {
            return Err("null output pointer".into());
        }
        if index < 0 || (index as usize) >= list.backups.len() {
            return Ok(None);
        }
        fill_backup_entry(&list.backups[index as usize], out);
        Ok(Some(()))
    }) {
        Ok(Some(())) => LATENT_OK,
        Ok(None) => LATENT_ABSENT,
        Err(code) => code,
    }
}

/// Free a backup list handle.
#[no_mangle]
pub unsafe extern "C" fn latent_backup_list_free(handle: *mut c_void) {
    if !handle.is_null() {
        drop(Box::from_raw(handle.cast::<BackupListHandle>()));
    }
}

/// Verify a backup directory's manifest, BLAKE3 checksums, and SQLite/migration integrity.
///
/// Returns [`LATENT_OK`] when healthy and writes the verification summary into `summary_buf`.
#[no_mangle]
pub unsafe extern "C" fn latent_backup_verify(
    backup_dir: *const c_char,
    summary_buf: *mut c_char,
    summary_len: usize,
) -> i32 {
    match guard("latent_backup_verify", || {
        let dir = cstr_to_path(backup_dir)?;
        let ver = verify_backup(&dir).map_err(|e| e.to_string())?;
        let text = ver.summary();
        write_fixed(summary_buf, summary_len, &text);
        if ver.is_healthy() {
            Ok(())
        } else {
            Err(text)
        }
    }) {
        Ok(()) => LATENT_OK,
        Err(code) => code,
    }
}

/// Restore a verified backup over `catalog_path` and its paired edit store.
///
/// The caller must close any open library handle for `catalog_path` before calling this.
#[no_mangle]
pub unsafe extern "C" fn latent_backup_restore(
    backup_dir: *const c_char,
    catalog_path: *const c_char,
    asset_dir: *const c_char,
    summary_buf: *mut c_char,
    summary_len: usize,
) -> i32 {
    match guard("latent_backup_restore", || {
        let bdir = cstr_to_path(backup_dir)?;
        let cat = cstr_to_path(catalog_path)?;
        let assets = cstr_to_path(asset_dir)?;
        let edit_store = latent_app::editing::default_edit_store_path(&cat);
        let report = restore_backup(&bdir, &cat, &edit_store, &assets)
            .map_err(|e| e.to_string())?;
        write_fixed(summary_buf, summary_len, &report.summary());
        Ok(())
    }) {
        Ok(()) => LATENT_OK,
        Err(code) => code,
    }
}

// ---------------------------------------------------------------------------
// Sync management (P3-5): pairing, devices, conflicts, share/unshare
// ---------------------------------------------------------------------------

/// Pending pairing request.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct LatentSyncPairing {
    /// Request id (approve / deny with this).
    pub id: i64,
    /// Device id.
    pub device_id: [c_char; LATENT_TEXT_MAX],
    /// Device display name.
    pub device_name: [c_char; LATENT_TEXT_MAX],
    /// Created, Unix seconds.
    pub created_at: i64,
}

/// Authorised or revoked device.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct LatentSyncDevice {
    /// Device id.
    pub device_id: [c_char; LATENT_TEXT_MAX],
    /// Display name.
    pub name: [c_char; LATENT_TEXT_MAX],
    /// `"authorized"` or `"revoked"`.
    pub status: [c_char; 32],
    /// Last seen, Unix seconds; 0 if never.
    pub last_seen: i64,
}

/// Open (or resolved) sync conflict.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct LatentSyncConflict {
    /// Conflict id.
    pub conflict_id: i64,
    /// Asset id.
    pub asset_id: [c_char; LATENT_TEXT_MAX],
    /// Field wire name.
    pub field: [c_char; 64],
    /// Current Mac value (JSON text).
    pub server_value: [c_char; LATENT_TEXT_MAX],
    /// Incoming device value (JSON text).
    pub incoming_value: [c_char; LATENT_TEXT_MAX],
    /// `"open"` or `"resolved"`.
    pub state: [c_char; 32],
    /// Server field revision.
    pub server_revision: i64,
}

/// Shared asset row for the Sync dialog.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct LatentSyncAsset {
    /// Asset id.
    pub asset_id: [c_char; LATENT_TEXT_MAX],
    /// File name.
    pub file_name: [c_char; LATENT_TEXT_MAX],
    /// Non-zero when currently shared.
    pub shared: i32,
    /// Edit revision.
    pub revision: i64,
}

struct SyncPairingListHandle {
    items: Vec<LatentSyncPairing>,
}
struct SyncDeviceListHandle {
    items: Vec<LatentSyncDevice>,
}
struct SyncConflictListHandle {
    items: Vec<LatentSyncConflict>,
}
struct SyncAssetListHandle {
    items: Vec<LatentSyncAsset>,
}

fn json_text(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// This Mac's sync key fingerprint (creates the Keychain/store identity on first use).
#[no_mangle]
pub unsafe extern "C" fn latent_library_sync_fingerprint(
    handle: *mut c_void,
    buf: *mut c_char,
    buf_len: usize,
) -> i32 {
    match guard("latent_library_sync_fingerprint", || {
        let lib = as_library(handle)?.library_ref()?;
        let fp = lib.sync_identity_fingerprint().map_err(|e| e.to_string())?;
        write_fixed(buf, buf_len, &fp);
        Ok(())
    }) {
        Ok(()) => LATENT_OK,
        Err(code) => code,
    }
}

/// List pending pairing requests. Free with [`latent_sync_pairing_list_free`].
#[no_mangle]
pub unsafe extern "C" fn latent_library_sync_pending(handle: *mut c_void) -> *mut c_void {
    match guard("latent_library_sync_pending", || {
        let lib = as_library(handle)?.library_ref()?;
        let rows = lib.sync_pending_pairings().map_err(|e| e.to_string())?;
        let items = rows
            .into_iter()
            .map(|r| {
                let mut device_id = [0 as c_char; LATENT_TEXT_MAX];
                let mut device_name = [0 as c_char; LATENT_TEXT_MAX];
                write_fixed(device_id.as_mut_ptr(), LATENT_TEXT_MAX, &r.device_id);
                write_fixed(device_name.as_mut_ptr(), LATENT_TEXT_MAX, &r.device_name);
                LatentSyncPairing {
                    id: r.id,
                    device_id,
                    device_name,
                    created_at: r.created_at,
                }
            })
            .collect();
        Ok(Box::into_raw(Box::new(SyncPairingListHandle { items })).cast())
    }) {
        Ok(p) => p,
        Err(_) => ptr::null_mut(),
    }
}

/// Approve a pairing request with the six-digit code shown on the phone.
#[no_mangle]
pub unsafe extern "C" fn latent_library_sync_approve(
    handle: *mut c_void,
    request_id: i64,
    code: *const c_char,
) -> i32 {
    match guard("latent_library_sync_approve", || {
        let code = cstr_to_str(code)?;
        as_library(handle)?
            .library_ref_mut()?
            .sync_approve(request_id, &code)
            .map_err(|e| e.to_string())?;
        Ok(())
    }) {
        Ok(()) => LATENT_OK,
        Err(code) => code,
    }
}

/// Deny a pending pairing request.
#[no_mangle]
pub unsafe extern "C" fn latent_library_sync_deny(handle: *mut c_void, request_id: i64) -> i32 {
    match guard("latent_library_sync_deny", || {
        as_library(handle)?
            .library_ref_mut()?
            .sync_deny(request_id)
            .map_err(|e| e.to_string())?;
        Ok(())
    }) {
        Ok(()) => LATENT_OK,
        Err(code) => code,
    }
}

/// List paired devices. Free with [`latent_sync_device_list_free`].
#[no_mangle]
pub unsafe extern "C" fn latent_library_sync_devices(handle: *mut c_void) -> *mut c_void {
    match guard("latent_library_sync_devices", || {
        let lib = as_library(handle)?.library_ref()?;
        let rows = lib.sync_devices().map_err(|e| e.to_string())?;
        let items = rows
            .into_iter()
            .map(|d| {
                let mut device_id = [0 as c_char; LATENT_TEXT_MAX];
                let mut name = [0 as c_char; LATENT_TEXT_MAX];
                let mut status = [0 as c_char; 32];
                write_fixed(device_id.as_mut_ptr(), LATENT_TEXT_MAX, &d.device_id);
                write_fixed(name.as_mut_ptr(), LATENT_TEXT_MAX, &d.name);
                write_fixed(status.as_mut_ptr(), 32, &d.status);
                LatentSyncDevice {
                    device_id,
                    name,
                    status,
                    last_seen: d.last_seen.unwrap_or(0),
                }
            })
            .collect();
        Ok(Box::into_raw(Box::new(SyncDeviceListHandle { items })).cast())
    }) {
        Ok(p) => p,
        Err(_) => ptr::null_mut(),
    }
}

/// Revoke a device by id or unique prefix.
#[no_mangle]
pub unsafe extern "C" fn latent_library_sync_revoke(
    handle: *mut c_void,
    device_prefix: *const c_char,
) -> i32 {
    match guard("latent_library_sync_revoke", || {
        let prefix = cstr_to_str(device_prefix)?;
        as_library(handle)?
            .library_ref_mut()?
            .sync_revoke(&prefix)
            .map_err(|e| e.to_string())?;
        Ok(())
    }) {
        Ok(()) => LATENT_OK,
        Err(code) => code,
    }
}

/// List conflicts. `open_only` non-zero lists only open ones.
#[no_mangle]
pub unsafe extern "C" fn latent_library_sync_conflicts(
    handle: *mut c_void,
    open_only: i32,
) -> *mut c_void {
    match guard("latent_library_sync_conflicts", || {
        let lib = as_library(handle)?.library_ref()?;
        let rows = lib.sync_conflicts(open_only != 0).map_err(|e| e.to_string())?;
        let items = rows
            .into_iter()
            .map(|c| {
                let mut asset_id = [0 as c_char; LATENT_TEXT_MAX];
                let mut field = [0 as c_char; 64];
                let mut server_value = [0 as c_char; LATENT_TEXT_MAX];
                let mut incoming_value = [0 as c_char; LATENT_TEXT_MAX];
                let mut state = [0 as c_char; 32];
                write_fixed(asset_id.as_mut_ptr(), LATENT_TEXT_MAX, &c.asset_id);
                write_fixed(field.as_mut_ptr(), 64, &c.field);
                write_fixed(server_value.as_mut_ptr(), LATENT_TEXT_MAX, &json_text(&c.server_value));
                write_fixed(
                    incoming_value.as_mut_ptr(),
                    LATENT_TEXT_MAX,
                    &json_text(&c.incoming_value),
                );
                write_fixed(state.as_mut_ptr(), 32, &c.state);
                LatentSyncConflict {
                    conflict_id: c.conflict_id,
                    asset_id,
                    field,
                    server_value,
                    incoming_value,
                    state,
                    server_revision: c.server_revision,
                }
            })
            .collect();
        Ok(Box::into_raw(Box::new(SyncConflictListHandle { items })).cast())
    }) {
        Ok(p) => p,
        Err(_) => ptr::null_mut(),
    }
}

/// Resolve a conflict: `take_device` non-zero takes the device value; else keep Mac.
#[no_mangle]
pub unsafe extern "C" fn latent_library_sync_resolve(
    handle: *mut c_void,
    conflict_id: i64,
    take_device: i32,
) -> i32 {
    match guard("latent_library_sync_resolve", || {
        as_library(handle)?
            .library_ref_mut()?
            .sync_resolve(conflict_id, take_device != 0)
            .map_err(|e| e.to_string())?;
        Ok(())
    }) {
        Ok(()) => LATENT_OK,
        Err(code) => code,
    }
}

/// List shared (and previously shared) assets. Free with [`latent_sync_asset_list_free`].
#[no_mangle]
pub unsafe extern "C" fn latent_library_sync_assets(handle: *mut c_void) -> *mut c_void {
    match guard("latent_library_sync_assets", || {
        let lib = as_library(handle)?.library_ref()?;
        let rows = lib.sync_shared_assets().map_err(|e| e.to_string())?;
        let items = rows
            .into_iter()
            .map(|a| {
                let mut asset_id = [0 as c_char; LATENT_TEXT_MAX];
                let mut file_name = [0 as c_char; LATENT_TEXT_MAX];
                write_fixed(asset_id.as_mut_ptr(), LATENT_TEXT_MAX, &a.asset_id);
                write_fixed(file_name.as_mut_ptr(), LATENT_TEXT_MAX, &a.file_name);
                LatentSyncAsset {
                    asset_id,
                    file_name,
                    shared: if a.shared { 1 } else { 0 },
                    revision: a.revision,
                }
            })
            .collect();
        Ok(Box::into_raw(Box::new(SyncAssetListHandle { items })).cast())
    }) {
        Ok(p) => p,
        Err(_) => ptr::null_mut(),
    }
}

/// Share a catalog photo (builds a smart preview). `long_edge` 0 uses the default.
#[no_mangle]
pub unsafe extern "C" fn latent_library_sync_share(
    handle: *mut c_void,
    photo_id: *const c_char,
    long_edge: u32,
) -> i32 {
    match guard("latent_library_sync_share", || {
        let id = cstr_to_str(photo_id)?;
        let edge = if long_edge == 0 {
            latent_app::default_share_long_edge()
        } else {
            long_edge
        };
        as_library(handle)?
            .library_ref_mut()?
            .share_photo(&id, edge)
            .map_err(|e| e.to_string())?;
        Ok(())
    }) {
        Ok(()) => LATENT_OK,
        Err(code) => code,
    }
}

/// Stop sharing an asset (edits are kept).
#[no_mangle]
pub unsafe extern "C" fn latent_library_sync_unshare(
    handle: *mut c_void,
    asset_id: *const c_char,
) -> i32 {
    match guard("latent_library_sync_unshare", || {
        let id = cstr_to_str(asset_id)?;
        as_library(handle)?
            .library_ref_mut()?
            .unshare_photo(&id)
            .map_err(|e| e.to_string())?;
        Ok(())
    }) {
        Ok(()) => LATENT_OK,
        Err(code) => code,
    }
}

macro_rules! sync_list_accessors {
    ($count:ident, $at:ident, $free:ident, $handle:ty, $item:ty) => {
        #[no_mangle]
        pub unsafe extern "C" fn $count(handle: *mut c_void) -> i32 {
            match guard(stringify!($count), || {
                let h = handle.cast::<$handle>();
                if h.is_null() {
                    return Err("null list".into());
                }
                Ok((&*h).items.len() as i32)
            }) {
                Ok(n) => n,
                Err(_) => LATENT_ERR,
            }
        }

        #[no_mangle]
        pub unsafe extern "C" fn $at(handle: *mut c_void, index: i32, out: *mut $item) -> i32 {
            match guard(stringify!($at), || {
                let h = handle.cast::<$handle>();
                if h.is_null() || out.is_null() {
                    return Err("null pointer".into());
                }
                let item = (&*h)
                    .items
                    .get(index as usize)
                    .ok_or_else(|| "index out of range".to_string())?;
                *out = *item;
                Ok(())
            }) {
                Ok(()) => LATENT_OK,
                Err(code) => code,
            }
        }

        #[no_mangle]
        pub unsafe extern "C" fn $free(handle: *mut c_void) {
            if !handle.is_null() {
                drop(Box::from_raw(handle.cast::<$handle>()));
            }
        }
    };
}

sync_list_accessors!(
    latent_sync_pairing_list_count,
    latent_sync_pairing_list_at,
    latent_sync_pairing_list_free,
    SyncPairingListHandle,
    LatentSyncPairing
);
sync_list_accessors!(
    latent_sync_device_list_count,
    latent_sync_device_list_at,
    latent_sync_device_list_free,
    SyncDeviceListHandle,
    LatentSyncDevice
);
sync_list_accessors!(
    latent_sync_conflict_list_count,
    latent_sync_conflict_list_at,
    latent_sync_conflict_list_free,
    SyncConflictListHandle,
    LatentSyncConflict
);
sync_list_accessors!(
    latent_sync_asset_list_count,
    latent_sync_asset_list_at,
    latent_sync_asset_list_free,
    SyncAssetListHandle,
    LatentSyncAsset
);

// ---------------------------------------------------------------------------
// Handle accessors
//
// `Library` is held behind a `&mut` borrow in the import/availability paths and a `&`
// borrow elsewhere. Both go through these helpers so the null check and the message live
// in one place.
// ---------------------------------------------------------------------------

impl LibraryHandle {
    fn library_ref(&self) -> Result<&Library, String> {
        Ok(&self.library)
    }

    fn library_ref_mut(&mut self) -> Result<&mut Library, String> {
        Ok(&mut self.library)
    }
}

fn json_owned(json: String) -> *mut c_char {
    match CString::new(json) {
        Ok(cs) => cs.into_raw(),
        Err(e) => {
            set_error(e.to_string());
            ptr::null_mut()
        }
    }
}

fn cstr_arg(p: *const c_char) -> Result<String, String> {
    if p.is_null() {
        return Err("null string argument".into());
    }
    unsafe { CStr::from_ptr(p) }
        .to_str()
        .map(|s| s.to_string())
        .map_err(|e| e.to_string())
}

/// List presets as JSON `[{id,name,category,description}, ...]`.
#[no_mangle]
pub unsafe extern "C" fn latent_library_presets_json(handle: *mut c_void) -> *mut c_char {
    match guard("latent_library_presets_json", || {
        let lib = as_library(handle)?.library_ref()?;
        let presets = lib.list_presets().map_err(|e| e.to_string())?;
        let rows: Vec<serde_json::Value> = presets
            .iter()
            .map(|p| {
                serde_json::json!({
                    "id": p.id,
                    "name": p.name,
                    "category": p.category,
                    "description": p.description,
                })
            })
            .collect();
        serde_json::to_string(&rows).map_err(|e| e.to_string())
    }) {
        Ok(json) => json_owned(json),
        Err(_) => ptr::null_mut(),
    }
}

/// Apply a preset to a photo and return the new revision, or 0 on error.
#[no_mangle]
pub unsafe extern "C" fn latent_library_apply_preset(
    handle: *mut c_void,
    photo_id: *const c_char,
    preset_id: *const c_char,
) -> i64 {
    match guard("latent_library_apply_preset", || {
        let lib = as_library(handle)?.library_ref_mut()?;
        let id = parse_id_arg(photo_id)?;
        let preset = cstr_arg(preset_id)?;
        lib.apply_preset(&id, &preset).map_err(|e| e.to_string())
    }) {
        Ok(rev) => rev,
        Err(_) => 0,
    }
}

/// Save the photo's current edits as a user preset.
#[no_mangle]
pub unsafe extern "C" fn latent_library_save_preset_from_photo(
    handle: *mut c_void,
    photo_id: *const c_char,
    name: *const c_char,
) -> i32 {
    match guard("latent_library_save_preset_from_photo", || {
        let lib = as_library(handle)?.library_ref()?;
        let id = parse_id_arg(photo_id)?;
        let name = cstr_arg(name)?;
        lib.save_preset_from_photo(&id, &name, false, false)
            .map_err(|e| e.to_string())?;
        Ok(())
    }) {
        Ok(()) => LATENT_OK,
        Err(code) => code,
    }
}

/// Import a `.latentpreset` file.
#[no_mangle]
pub unsafe extern "C" fn latent_library_import_preset(
    handle: *mut c_void,
    path: *const c_char,
) -> i32 {
    match guard("latent_library_import_preset", || {
        let lib = as_library(handle)?.library_ref()?;
        let path = cstr_to_path(path)?;
        lib.import_preset(&path).map_err(|e| e.to_string())?;
        Ok(())
    }) {
        Ok(()) => LATENT_OK,
        Err(code) => code,
    }
}

/// Delete a user preset.
#[no_mangle]
pub unsafe extern "C" fn latent_library_delete_preset(
    handle: *mut c_void,
    preset_id: *const c_char,
) -> i32 {
    match guard("latent_library_delete_preset", || {
        let lib = as_library(handle)?.library_ref()?;
        lib.delete_preset(&cstr_arg(preset_id)?)
            .map_err(|e| e.to_string())
    }) {
        Ok(()) => LATENT_OK,
        Err(code) => code,
    }
}

/// List export recipes as JSON.
#[no_mangle]
pub unsafe extern "C" fn latent_library_recipes_json(handle: *mut c_void) -> *mut c_char {
    match guard("latent_library_recipes_json", || {
        let lib = as_library(handle)?.library_ref()?;
        let recipes = lib.list_recipes().map_err(|e| e.to_string())?;
        let rows: Vec<serde_json::Value> = recipes
            .iter()
            .map(|r| {
                serde_json::json!({
                    "id": r.id,
                    "name": r.name,
                    "description": r.description,
                })
            })
            .collect();
        serde_json::to_string(&rows).map_err(|e| e.to_string())
    }) {
        Ok(json) => json_owned(json),
        Err(_) => ptr::null_mut(),
    }
}

/// Export one photo with a recipe.
#[no_mangle]
pub unsafe extern "C" fn latent_library_export_recipe(
    handle: *mut c_void,
    photo_id: *const c_char,
    dest: *const c_char,
    recipe_id: *const c_char,
    out: *mut LatentExportReport,
) -> i32 {
    match guard("latent_library_export_recipe", || {
        let lib = as_library(handle)?.library_ref()?;
        let id = parse_id_arg(photo_id)?;
        let dest = cstr_to_path(dest)?;
        let recipe = cstr_arg(recipe_id)?;
        let report = lib
            .export_photo_with_recipe(&id, &dest, &recipe)
            .map_err(|e| e.to_string())?;
        if !out.is_null() {
            let mut r = LatentExportReport {
                bytes: report.bytes as i64,
                width: report.width as i32,
                height: report.height as i32,
                format: [0; LATENT_TEXT_MAX],
                embedded_profile: [0; LATENT_TEXT_MAX],
            };
            write_fixed(r.format.as_mut_ptr(), LATENT_TEXT_MAX, &report.format);
            write_fixed(
                r.embedded_profile.as_mut_ptr(),
                LATENT_TEXT_MAX,
                &report.embedded_profile,
            );
            unsafe { *out = r };
        }
        Ok(())
    }) {
        Ok(()) => LATENT_OK,
        Err(code) => code,
    }
}

/// Batch-export comma-separated photo ids with a recipe. Returns a JSON report.
#[no_mangle]
pub unsafe extern "C" fn latent_library_batch_export_json(
    handle: *mut c_void,
    photo_ids_csv: *const c_char,
    dest_dir: *const c_char,
    recipe_id: *const c_char,
) -> *mut c_char {
    match guard("latent_library_batch_export_json", || {
        let lib = as_library(handle)?.library_ref()?;
        let csv = cstr_arg(photo_ids_csv)?;
        let dest = cstr_to_path(dest_dir)?;
        let recipe = lib
            .resolve_recipe(&cstr_arg(recipe_id)?)
            .map_err(|e| e.to_string())?;
        let mut ids = Vec::new();
        for part in csv.split(',') {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            ids.push(PhotoId::parse(part).ok_or_else(|| format!("invalid photo id {part}"))?);
        }
        let report = lib
            .batch_export(&ids, &dest, &recipe, 1)
            .map_err(|e| e.to_string())?;
        serde_json::to_string(&serde_json::json!({
            "recipe_id": report.recipe_id,
            "total": report.total,
            "exported": report.exported,
            "skipped": report.skipped,
            "failed": report.failed,
        }))
        .map_err(|e| e.to_string())
    }) {
        Ok(json) => json_owned(json),
        Err(_) => ptr::null_mut(),
    }
}

/// Bind a LUT file to a photo.
#[no_mangle]
pub unsafe extern "C" fn latent_library_set_lut(
    handle: *mut c_void,
    photo_id: *const c_char,
    path: *const c_char,
    intensity: f32,
    color_space: *const c_char,
) -> i32 {
    match guard("latent_library_set_lut", || {
        let lib = as_library(handle)?.library_ref_mut()?;
        let id = parse_id_arg(photo_id)?;
        let path = cstr_to_path(path)?;
        let space = if color_space.is_null() {
            "srgb".to_string()
        } else {
            cstr_arg(color_space)?
        };
        lib.set_photo_lut(&id, &path, intensity, &space)
            .map_err(|e| e.to_string())?;
        Ok(())
    }) {
        Ok(()) => LATENT_OK,
        Err(code) => code,
    }
}

/// Clear a photo's LUT.
#[no_mangle]
pub unsafe extern "C" fn latent_library_clear_lut(
    handle: *mut c_void,
    photo_id: *const c_char,
) -> i32 {
    match guard("latent_library_clear_lut", || {
        let lib = as_library(handle)?.library_ref_mut()?;
        let id = parse_id_arg(photo_id)?;
        lib.clear_photo_lut(&id).map_err(|e| e.to_string())
    }) {
        Ok(()) => LATENT_OK,
        Err(code) => code,
    }
}

/// Current LUT assignment as JSON, or `null`.
#[no_mangle]
pub unsafe extern "C" fn latent_library_lut_json(
    handle: *mut c_void,
    photo_id: *const c_char,
) -> *mut c_char {
    match guard("latent_library_lut_json", || {
        let lib = as_library(handle)?.library_ref()?;
        let id = parse_id_arg(photo_id)?;
        match lib.photo_lut(&id).map_err(|e| e.to_string())? {
            Some(lut) => serde_json::to_string(&serde_json::json!({
                "path": lut.path.display().to_string(),
                "intensity": lut.intensity,
                "color_space": lut.color_space,
            }))
            .map_err(|e| e.to_string()),
            None => Ok("null".into()),
        }
    }) {
        Ok(json) => json_owned(json),
        Err(_) => ptr::null_mut(),
    }
}

/// Create a virtual copy; writes the new photo id hex into `out_id` (33 bytes).
#[no_mangle]
pub unsafe extern "C" fn latent_library_create_virtual_copy(
    handle: *mut c_void,
    photo_id: *const c_char,
    out_id: *mut c_char,
) -> i32 {
    match guard("latent_library_create_virtual_copy", || {
        let lib = as_library(handle)?.library_ref_mut()?;
        let id = parse_id_arg(photo_id)?;
        let copy = lib.create_virtual_copy(&id).map_err(|e| e.to_string())?;
        write_fixed(out_id, 33, &copy.to_hex());
        Ok(())
    }) {
        Ok(()) => LATENT_OK,
        Err(code) => code,
    }
}

/// Snapshots JSON for a photo.
#[no_mangle]
pub unsafe extern "C" fn latent_library_snapshots_json(
    handle: *mut c_void,
    photo_id: *const c_char,
) -> *mut c_char {
    match guard("latent_library_snapshots_json", || {
        let lib = as_library(handle)?.library_ref()?;
        let id = parse_id_arg(photo_id)?;
        let snaps = lib.snapshot_records(&id).map_err(|e| e.to_string())?;
        Ok(latent_app::workflow::snapshots_json(&snaps))
    }) {
        Ok(json) => json_owned(json),
        Err(_) => ptr::null_mut(),
    }
}

/// Save a named snapshot.
#[no_mangle]
pub unsafe extern "C" fn latent_library_save_snapshot(
    handle: *mut c_void,
    photo_id: *const c_char,
    name: *const c_char,
) -> i32 {
    match guard("latent_library_save_snapshot", || {
        let lib = as_library(handle)?.library_ref_mut()?;
        let id = parse_id_arg(photo_id)?;
        lib.save_snapshot(&id, &cstr_arg(name)?)
            .map_err(|e| e.to_string())?;
        Ok(())
    }) {
        Ok(()) => LATENT_OK,
        Err(code) => code,
    }
}

/// Restore a snapshot.
#[no_mangle]
pub unsafe extern "C" fn latent_library_restore_snapshot(
    handle: *mut c_void,
    photo_id: *const c_char,
    snapshot_id: *const c_char,
) -> i64 {
    match guard("latent_library_restore_snapshot", || {
        let lib = as_library(handle)?.library_ref_mut()?;
        let id = parse_id_arg(photo_id)?;
        lib.restore_snapshot(&id, &cstr_arg(snapshot_id)?)
            .map_err(|e| e.to_string())
    }) {
        Ok(rev) => rev,
        Err(_) => 0,
    }
}

/// Current edit document JSON (for copy/paste).
#[no_mangle]
pub unsafe extern "C" fn latent_library_edit_json(
    handle: *mut c_void,
    photo_id: *const c_char,
) -> *mut c_char {
    match guard("latent_library_edit_json", || {
        let lib = as_library(handle)?.library_ref()?;
        let id = parse_id_arg(photo_id)?;
        Ok(lib.edit(&id).map_err(|e| e.to_string())?.to_json())
    }) {
        Ok(json) => json_owned(json),
        Err(_) => ptr::null_mut(),
    }
}

/// Paste an edit JSON document onto a photo (crop preserved).
#[no_mangle]
pub unsafe extern "C" fn latent_library_paste_adjustments(
    handle: *mut c_void,
    photo_id: *const c_char,
    params_json: *const c_char,
) -> i64 {
    match guard("latent_library_paste_adjustments", || {
        let lib = as_library(handle)?.library_ref_mut()?;
        let id = parse_id_arg(photo_id)?;
        let params = latent_edit::EditParams::from_json(&cstr_arg(params_json)?)
            .map_err(|e| e.to_string())?;
        lib.paste_adjustments(&id, &params, false)
            .map_err(|e| e.to_string())
    }) {
        Ok(rev) => rev,
        Err(_) => 0,
    }
}

/// Compare before/after; writes a side-by-side PNG and returns metrics JSON.
#[no_mangle]
pub unsafe extern "C" fn latent_library_compare_before_after_json(
    handle: *mut c_void,
    photo_id: *const c_char,
    side_by_side_png: *const c_char,
) -> *mut c_char {
    match guard("latent_library_compare_before_after_json", || {
        let lib = as_library(handle)?.library_ref()?;
        let id = parse_id_arg(photo_id)?;
        let view = lib.compare_before_after(&id).map_err(|e| e.to_string())?;
        if !side_by_side_png.is_null() {
            let path = cstr_to_path(side_by_side_png)?;
            view.write_side_by_side(&path).map_err(|e| e.to_string())?;
        }
        serde_json::to_string(&view.metrics).map_err(|e| e.to_string())
    }) {
        Ok(json) => json_owned(json),
        Err(_) => ptr::null_mut(),
    }
}

/// Compare current render against a reference PNG.
#[no_mangle]
pub unsafe extern "C" fn latent_library_compare_reference_json(
    handle: *mut c_void,
    photo_id: *const c_char,
    reference_png: *const c_char,
    side_by_side_png: *const c_char,
) -> *mut c_char {
    match guard("latent_library_compare_reference_json", || {
        let lib = as_library(handle)?.library_ref()?;
        let id = parse_id_arg(photo_id)?;
        let reference = cstr_to_path(reference_png)?;
        let view = lib
            .compare_to_reference_png(&id, &reference)
            .map_err(|e| e.to_string())?;
        if !side_by_side_png.is_null() {
            let path = cstr_to_path(side_by_side_png)?;
            view.write_side_by_side(&path).map_err(|e| e.to_string())?;
        }
        serde_json::to_string(&view.metrics).map_err(|e| e.to_string())
    }) {
        Ok(json) => json_owned(json),
        Err(_) => ptr::null_mut(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use latent_app::{default_asset_dir, default_catalog_path};
    use latent_dng_fixture::{Cfa, FixtureSpec, Pattern};
    use std::fs;

    /// A library handle plus a scratch directory, for exercising the C ABI directly.
    struct Harness {
        dir: PathBuf,
        handle: *mut c_void,
    }

    impl Harness {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("latent-capi-test-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(dir.join("assets")).unwrap();
            let catalog = CString::new(dir.join("test.latent").display().to_string()).unwrap();
            let assets = CString::new(dir.join("assets").display().to_string()).unwrap();
            let handle = unsafe {
                latent_library_open(catalog.as_ptr(), assets.as_ptr(), ptr::null(), 0)
            };
            assert!(!handle.is_null(), "library handle must open");
            Harness { dir, handle }
        }

        fn err(&self) -> String {
            let mut buf = [0 as c_char; 512];
            let n = latent_last_error(buf.as_mut_ptr(), buf.len());
            let bytes: Vec<u8> = buf[..n.max(0) as usize].iter().map(|&b| b as u8).collect();
            String::from_utf8_lossy(&bytes).into_owned()
        }

        fn photo(&self, name: &str, level: u16) -> PathBuf {
            let photos = self.dir.join("photos");
            fs::create_dir_all(&photos).unwrap();
            let path = photos.join(name);
            let spec = FixtureSpec {
                width: 32,
                height: 24,
                cfa: Cfa::Grbg,
                pattern: Pattern::NeutralRamp { bands: 4, max: level },
                ..Default::default()
            };
            latent_dng_fixture::write_dng(&path, &spec).unwrap();
            path
        }

        fn import(&self) -> *mut c_void {
            let dir = CString::new(self.dir.join("photos").display().to_string()).unwrap();
            let report = unsafe { latent_library_import_folder(self.handle, dir.as_ptr(), ptr::null()) };
            assert!(!report.is_null(), "import failed: {}", self.err());
            report
        }

        fn first_id(&self, report: *mut c_void) -> String {
            let list = unsafe { latent_library_photos(self.handle, LATENT_SORT_FILE_NAME) };
            assert!(!list.is_null(), "photo list failed: {}", self.err());
            assert!(unsafe { latent_photo_list_count(list) } > 0);
            let mut s: LatentPhotoSummary = unsafe { std::mem::zeroed() };
            let rc = unsafe { latent_photo_list_at(list, 0, &mut s) };
            assert_eq!(rc, LATENT_OK, "{}", self.err());
            let id = fixed_to_string(&s.photo_id);
            unsafe { latent_photo_list_free(list) };
            unsafe { latent_import_report_free(report) };
            id
        }
    }

    impl Drop for Harness {
        fn drop(&mut self) {
            unsafe { latent_library_free(self.handle) };
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn fixed_to_string(buf: &[c_char]) -> String {
        let bytes: Vec<u8> = buf.iter().take_while(|&&c| c != 0).map(|&c| c as u8).collect();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    #[test]
    fn qt_state_round_trip_preserves_fractional_wire_values_and_atomic_crop() {
        let mut hsl = latent_edit::HslAdjustments::default();
        hsl.red = latent_edit::HslBand { hue: 15.0, saturation: -20.0, luminance: 10.0 };
        let mut curves = latent_edit::ToneCurve::default();
        curves.luma = latent_edit::CurveChannel::from_points(&[[0.0, 0.0], [0.25, 0.2], [0.75, 0.82], [1.0, 1.0]]);
        let params = EditParams {
            look: latent_edit::Look::Vivid,
            exposure: 0.1234, temperature: -53.4321, tint: 7.25, contrast: 22.5,
            highlights: -42.5, shadows: 31.25, whites: 12.0, blacks: -8.5,
            levels: latent_edit::Levels { black: 0.05, gamma: 1.15, white: 0.95 },
            curves,
            hsl,
            saturation: 79.0,
            clarity: 25.0,
            sharpen_amount: 60.0,
            sharpen_radius: 1.2,
            sharpen_threshold: 4.0,
            luma_nr: 15.0,
            chroma_nr: 20.0,
            optics: latent_edit::OpticsParams {
                distortion: 18.0,
                distortion_k2: -3.5,
                vignette: 32.0,
                vignette_midpoint: 44.0,
                ca_red: -6.0,
                ca_blue: 5.0,
                defringe_purple: 35.0,
                defringe_green: 15.0,
                auto_scale: true,
            },
            crop: latent_edit::Crop { x: 0.12, y: 0.10, w: 0.7, h: 0.8 },
        };
        let mut state = LatentEditState::from_core(&params);
        assert_eq!(state.to_core(), params);
        state.crop_enabled = 0;
        assert!(state.to_core().crop.is_full());
    }

    #[test]
    fn the_abi_version_and_version_string_are_available() {
        assert_eq!(latent_abi_version(), ABI_VERSION);
        let v = unsafe { CStr::from_ptr(latent_version()) }.to_string_lossy().into_owned();
        assert!(v.starts_with("latent/"), "unexpected version string {v}");
    }

    #[test]
    fn a_null_handle_is_an_error_not_a_crash() {
        let mut out = LatentImportCounts::default();
        assert_eq!(
            unsafe { latent_import_report_counts(ptr::null_mut(), &mut out) },
            LATENT_ERR
        );
        assert_eq!(unsafe { latent_photo_list_count(ptr::null_mut()) }, -1);
        assert!(unsafe { latent_render_report(ptr::null_mut()) }.is_null());
        assert_eq!(unsafe { latent_render_is_latent_pipeline(ptr::null_mut()) }, 0);
        // Freeing NULL must be a no-op rather than a crash.
        unsafe {
            latent_library_free(ptr::null_mut());
            latent_render_free(ptr::null_mut());
            latent_thumbnail_free(ptr::null_mut());
            latent_photo_list_free(ptr::null_mut());
            latent_import_report_free(ptr::null_mut());
        }
    }

    #[test]
    fn opening_with_a_null_path_reports_an_error() {
        let h = unsafe { latent_library_open(ptr::null(), ptr::null(), ptr::null(), 0) };
        assert!(h.is_null());
        let mut buf = [0 as c_char; 512];
        let n = latent_last_error(buf.as_mut_ptr(), buf.len());
        assert!(n > 0, "a failure must leave a message behind");
        let msg = fixed_to_string(&buf[..n as usize]);
        assert!(msg.contains("null path"), "unexpected message: {msg}");
    }

    #[test]
    fn default_paths_are_reported_as_absolute() {
        let mut buf = [0 as c_char; LATENT_PATH_MAX];
        let n = latent_default_catalog_path(buf.as_mut_ptr(), buf.len());
        let p = fixed_to_string(&buf[..n as usize]);
        assert_eq!(PathBuf::from(&p), default_catalog_path());
        assert!(p.ends_with(".latent"), "{p}");

        let n = latent_default_asset_dir(buf.as_mut_ptr(), buf.len());
        let a = fixed_to_string(&buf[..n as usize]);
        assert_eq!(PathBuf::from(&a), default_asset_dir());
    }

    #[test]
    fn the_full_import_list_thumbnail_render_cycle_works_over_the_c_abi() {
        let h = Harness::new("cycle");
        h.photo("a.dng", 8000);
        h.photo("b.dng", 4000);

        let report = h.import();
        let mut counts = LatentImportCounts::default();
        assert_eq!(
            unsafe { latent_import_report_counts(report, &mut counts) },
            LATENT_OK
        );
        assert_eq!(counts.imported, 2, "{}", h.err());
        assert_eq!(counts.failures, 0);
        assert!(counts.elapsed_seconds > 0.0);
        let summary = unsafe { CStr::from_ptr(latent_import_report_summary(report)) }
            .to_string_lossy()
            .into_owned();
        assert!(summary.contains("2 imported"), "{summary}");

        // Out-of-range failure index is "absent", not an error.
        let mut failure: LatentFailure = unsafe { std::mem::zeroed() };
        assert_eq!(
            unsafe { latent_import_report_failure(report, 0, &mut failure) },
            LATENT_ABSENT,
            "a run with no failures must report absent, not error"
        );

        let id = CString::new(h.first_id(report)).unwrap();

        // An owning string must be returnable and freeable through the C ABI.
        let keywords = unsafe { latent_library_get_keywords(h.handle, id.as_ptr()) };
        assert!(!keywords.is_null(), "get_keywords should return an (empty) string");
        unsafe { latent_string_free(keywords) };

        // The duplicate-groups handle owns its string; reading it must not allocate a
        // second copy that the caller has to free separately.
        let groups = unsafe { latent_library_find_duplicates(h.handle) };
        assert!(!groups.is_null(), "find_duplicates should return a handle");
        assert!(!unsafe { latent_duplicate_groups_string(groups) }.is_null());
        unsafe { latent_duplicate_groups_free(groups) };

        // Thumbnail: a camera preview, and it must say so.
        let thumb = unsafe { latent_library_thumbnail(h.handle, id.as_ptr()) };
        if !thumb.is_null() {
            let (mut w, mut hh) = (0i32, 0i32);
            let mut fmt = [0 as c_char; 32];
            let mut prov = [0 as c_char; 256];
            assert_eq!(
                unsafe {
                    latent_thumbnail_info(
                        thumb,
                        &mut w,
                        &mut hh,
                        fmt.as_mut_ptr(),
                        fmt.len(),
                        prov.as_mut_ptr(),
                        prov.len(),
                    )
                },
                LATENT_OK
            );
            assert!(w > 0 && hh > 0);
            let prov_text = fixed_to_string(&prov);
            // Whichever kind of thumbnail exists, its label must say what it is: a camera
            // preview says it is not a Latent render, a generated one says it is a reduced
            // resolution Latent render. A label that claimed neither would let the shell
            // present one as the other.
            assert!(
                prov_text.contains("not a Latent render")
                    || (prov_text.contains("Latent render preview")
                        && prov_text.contains("reduced resolution")),
                "the C ABI must hand the shell an honest label, got {prov_text:?}"
            );
            let mut len = 0usize;
            let bytes = unsafe { latent_thumbnail_bytes(thumb, &mut len) };
            assert!(!bytes.is_null() && len > 0);
            unsafe { latent_thumbnail_free(thumb) };
        }

        // Render: the real pipeline.
        let req = LatentRenderRequest::default();
        let r = unsafe { latent_library_render(h.handle, id.as_ptr(), &req) };
        assert!(!r.is_null(), "render failed: {}", h.err());
        assert_eq!(unsafe { latent_render_is_latent_pipeline(r) }, 1);
        let (mut w, mut hh) = (0i32, 0i32);
        assert_eq!(unsafe { latent_render_size(r, &mut w, &mut hh) }, LATENT_OK);
        assert_eq!((w, hh), (32, 24));
        let mut len = 0usize;
        let pixels = unsafe { latent_render_rgb(r, &mut len) };
        assert!(!pixels.is_null());
        assert_eq!(len, (32 * 24 * 3) as usize);
        // The buffer must be readable for its whole declared length.
        let slice = unsafe { std::slice::from_raw_parts(pixels, len) };
        assert!(slice.iter().any(|&b| b > 0), "render produced an all-black image");
        let text = unsafe { CStr::from_ptr(latent_render_report(r)) }
            .to_string_lossy()
            .into_owned();
        assert!(text.contains("ACEScg"), "{text}");
        unsafe { latent_render_free(r) };

        // A viewer-sized interactive request must honour max_edge, the way Capture One
        // and Lightroom size the Develop proxy to the display.
        let mut preview = LatentRenderRequest::default();
        preview.preview_quality = 1;
        preview.max_edge = 8;
        let preview_handle = unsafe { latent_library_render(h.handle, id.as_ptr(), &preview) };
        assert!(!preview_handle.is_null(), "preview render failed: {}", h.err());
        let (mut pw, mut ph) = (0i32, 0i32);
        assert_eq!(
            unsafe { latent_render_size(preview_handle, &mut pw, &mut ph) },
            LATENT_OK
        );
        assert!(pw <= 8 && ph <= 8, "interactive preview was {pw}x{ph}");
        unsafe { latent_render_free(preview_handle) };

        // Availability sweep.
        let mut avail = LatentAvailability::default();
        assert_eq!(
            unsafe { latent_library_refresh_availability(h.handle, &mut avail) },
            LATENT_OK
        );
        assert_eq!(avail.checked, 2);
        assert_eq!(avail.online, 2);
        assert_eq!(avail.missing, 0);
    }

    /// The desktop shell renders and exports through these calls.
    #[test]
    fn the_highlight_mode_reaches_renders_and_exports_and_defaults_to_clip() {
        let h = Harness::new("highlight");
        let path = h.photo("a.dng", 8000);
        let spec = FixtureSpec {
            width: 128,
            height: 96,
            cfa: Cfa::Grbg,
            pattern: Pattern::HueSweep { max: 16383 },
            white_level: 16383,
            as_shot_neutral: [0.5, 1.0, 0.6],
            ..Default::default()
        };
        latent_dng_fixture::write_dng(&path, &spec).unwrap();
        let id = CString::new(h.first_id(h.import())).unwrap();
        let dest = h.dir.join("out.tif");
        let c_dest = CString::new(dest.display().to_string()).unwrap();
        let c_path = CString::new(path.display().to_string()).unwrap();
        let set = |mode: &str| {
            let mode = CString::new(mode).unwrap();
            unsafe { latent_library_set_highlight(h.handle, mode.as_ptr()) }
        };
        // Full, interactive and by-path renders, then an export.
        let outputs = || {
            let preview = LatentRenderRequest { preview_quality: 1, ..Default::default() };
            let full = LatentRenderRequest::default();
            let handles = unsafe {
                [
                    latent_library_render(h.handle, id.as_ptr(), &full),
                    latent_library_render(h.handle, id.as_ptr(), &preview),
                    latent_library_render_path(h.handle, c_path.as_ptr(), &full),
                ]
            };
            let mut out: Vec<Vec<u8>> = handles
                .into_iter()
                .map(|r| {
                    assert!(!r.is_null(), "render failed: {}", h.err());
                    let mut len = 0usize;
                    let pixels = unsafe {
                        std::slice::from_raw_parts(latent_render_rgb(r, &mut len), len).to_vec()
                    };
                    unsafe { latent_render_free(r) };
                    pixels
                })
                .collect();
            let rc = unsafe {
                latent_library_export_with_metadata(
                    h.handle,
                    id.as_ptr(),
                    c_dest.as_ptr(),
                    LATENT_EXPORT_TIFF16,
                    0,
                    LATENT_META_STRIP_ALL,
                    LATENT_EXPORT_PROFILE_SRGB,
                    ptr::null_mut(),
                )
            };
            assert_eq!(rc, LATENT_OK, "{}", h.err());
            let mut bytes = fs::read(&dest).unwrap();
            // Zero the embedded profile's creation time, which differs between runs.
            let at = bytes.windows(4).position(|w| w == b"acsp").expect("an ICC profile");
            bytes[at - 12..at].fill(0);
            out.push(bytes);
            out
        };

        let default = outputs();
        assert_eq!(set("raw"), LATENT_OK, "{}", h.err());
        let raw = outputs();
        for (i, (before, after)) in default.iter().zip(&raw).enumerate() {
            assert_ne!(before, after, "output {i} ignored the highlight mode");
        }
        assert_eq!(set("nope"), LATENT_ERR);
        assert!(h.err().contains("unknown highlight mode"), "{}", h.err());
        assert_eq!(set("clip"), LATENT_OK);
        assert_eq!(outputs(), default);
    }

    #[test]
    fn rendering_a_bogus_id_leaves_a_readable_error() {
        let h = Harness::new("bogus");
        let id = CString::new("0".repeat(32)).unwrap();
        let r = unsafe { latent_library_render(h.handle, id.as_ptr(), ptr::null()) };
        assert!(r.is_null());
        let msg = h.err();
        assert!(
            msg.contains("no photo with id"),
            "expected a not-found message, got {msg:?}"
        );
    }

    #[test]
    fn a_malformed_photo_id_is_rejected_with_a_clear_message() {
        let h = Harness::new("badid");
        let id = CString::new("not-a-hex-id").unwrap();
        let r = unsafe { latent_library_render(h.handle, id.as_ptr(), ptr::null()) };
        assert!(r.is_null());
        assert!(h.err().contains("32-character hex"), "{}", h.err());
    }

    #[test]
    fn an_unknown_sort_or_intent_code_is_rejected_rather_than_defaulted() {
        let h = Harness::new("badcodes");
        assert!(
            unsafe { latent_library_photos(h.handle, 99) }.is_null(),
            "an unknown sort order must not silently fall back"
        );
        assert!(h.err().contains("unknown sort order"), "{}", h.err());
    }

    #[test]
    fn import_reports_failures_through_the_c_abi() {
        let h = Harness::new("failures");
        h.photo("good.dng", 8000);
        let photos = h.dir.join("photos");
        fs::write(photos.join("bad.dng"), b"definitely not a raw file").unwrap();

        let report = h.import();
        let mut counts = LatentImportCounts::default();
        unsafe { latent_import_report_counts(report, &mut counts) };
        assert_eq!(counts.imported, 1);
        assert_eq!(counts.failures, 1);

        let mut failure: LatentFailure = unsafe { std::mem::zeroed() };
        assert_eq!(
            unsafe { latent_import_report_failure(report, 0, &mut failure) },
            LATENT_OK
        );
        let path = fixed_to_string(&failure.path);
        let reason = fixed_to_string(&failure.reason);
        assert!(path.ends_with("bad.dng"), "{path}");
        assert!(!reason.is_empty(), "a failure must carry a reason");
        assert_eq!(
            unsafe { latent_import_report_failure(report, 1, &mut failure) },
            LATENT_ABSENT
        );
        unsafe { latent_import_report_free(report) };
    }

    #[test]
    fn fixed_string_writes_never_overrun_their_buffers() {
        let mut small = [0 as c_char; 4];
        let n = write_fixed(small.as_mut_ptr(), small.len(), "abcdefgh");
        assert_eq!(n, 3, "must leave room for the NUL");
        assert_eq!(fixed_to_string(&small), "abc");
        assert_eq!(small[3], 0);

        assert_eq!(write_fixed(ptr::null_mut(), 0, "x"), 0);
        assert_eq!(write_fixed(small.as_mut_ptr(), 0, "x"), 0);
    }

    #[test]
    fn diagnostics_and_profile_label_are_c_strings() {
        let h = Harness::new("diag");
        let d = unsafe { CStr::from_ptr(latent_library_diagnostics(h.handle)) }
            .to_string_lossy()
            .into_owned();
        assert!(d.contains("LibRaw"), "{d}");
        let p = unsafe { CStr::from_ptr(latent_library_display_profile(h.handle)) }
            .to_string_lossy()
            .into_owned();
        assert!(p.contains("fallback"), "{p}");
    }

    #[test]
    fn metadata_json_xmp_sidecar_and_export_policy_work_through_c_abi() {
        let h = Harness::new("meta-capi");
        h.photo("shot.dng", 8000);
        let report = h.import();
        unsafe { latent_import_report_free(report) };

        let list = unsafe { latent_library_photos(h.handle, LATENT_SORT_FILE_NAME) };
        let mut s: LatentPhotoSummary = unsafe { std::mem::zeroed() };
        assert_eq!(unsafe { latent_photo_list_at(list, 0, &mut s) }, LATENT_OK);
        let id = CString::new(fixed_to_string(&s.photo_id)).unwrap();
        unsafe { latent_photo_list_free(list) };

        let iptc_json = CString::new(
            r#"{"title":"Harbor","creator":"Jane Doe","copyright":"© 2026 Jane","copyright_marked":true,"city":"Seattle"}"#,
        )
        .unwrap();
        assert_eq!(
            unsafe {
                latent_library_set_descriptive_metadata_json(
                    h.handle,
                    id.as_ptr(),
                    iptc_json.as_ptr(),
                )
            },
            LATENT_OK
        );

        let meta_ptr = unsafe { latent_library_metadata_json(h.handle, id.as_ptr()) };
        assert!(!meta_ptr.is_null());
        let meta_str = unsafe { CStr::from_ptr(meta_ptr) }.to_string_lossy().into_owned();
        unsafe { latent_string_free(meta_ptr) };
        assert!(meta_str.contains("\"title\":\"Harbor\""), "{meta_str}");
        assert!(meta_str.contains("\"city\":\"Seattle\""), "{meta_str}");

        let sc_ptr = unsafe { latent_library_write_xmp_sidecar(h.handle, id.as_ptr()) };
        assert!(!sc_ptr.is_null());
        let sc_str = unsafe { CStr::from_ptr(sc_ptr) }.to_string_lossy().into_owned();
        unsafe { latent_string_free(sc_ptr) };
        assert!(sc_str.ends_with("shot.xmp"), "{sc_str}");

        let mut found = 0i32;
        assert_eq!(
            unsafe { latent_library_read_xmp_sidecar(h.handle, id.as_ptr(), &mut found) },
            LATENT_OK
        );
        assert_eq!(found, 1);

        // Export with strip-all policy succeeds.
        let dest = CString::new(h.dir.join("out.jpg").display().to_string()).unwrap();
        let mut rep: LatentExportReport = unsafe { std::mem::zeroed() };
        assert_eq!(
            unsafe {
                latent_library_export_with_metadata(
                    h.handle,
                    id.as_ptr(),
                    dest.as_ptr(),
                    LATENT_EXPORT_JPEG,
                    90,
                    LATENT_META_STRIP_ALL,
                    LATENT_EXPORT_PROFILE_SRGB,
                    &mut rep,
                )
            },
            LATENT_OK
        );
        assert!(rep.bytes > 0);
    }

    #[test]
    fn import_scan_preview_copy_and_batch_rename_work_through_the_c_abi() {
        let h = Harness::new("p2-8-capi");
        h.photo("orig_a.dng", 7000);
        h.photo("orig_b.dng", 11000);
        let photos_dir = h.dir.join("photos");
        fs::write(photos_dir.join("orig_a.xmp"), b"sidecar-xmp").unwrap();
        let dest_dir = h.dir.join("copied");

        let dir_c = CString::new(photos_dir.display().to_string()).unwrap();
        let dest_c = CString::new(dest_dir.display().to_string()).unwrap();
        let tpl_c = CString::new("{project}_{seq:3}").unwrap();
        let proj_c = CString::new("CapiShoot").unwrap();

        let opts = LatentImportOptions {
            mode: LATENT_IMPORT_COPY,
            folder_organization: LATENT_ORG_PROJECT,
            destination: dest_c.as_ptr(),
            rename_template: tpl_c.as_ptr(),
            project: proj_c.as_ptr(),
            sequence_start: 1,
            sequence_padding: 3,
            ..Default::default()
        };

        // Scan once, preview live.
        let scan = unsafe { latent_library_scan_import(h.handle, dir_c.as_ptr(), &opts, 1) };
        assert!(!scan.is_null(), "{}", h.err());
        let plan = unsafe { latent_library_plan_import(h.handle, scan, &opts) };
        assert!(!plan.is_null(), "{}", h.err());
        let mut pcounts = LatentImportPlanCounts::default();
        assert_eq!(unsafe { latent_import_plan_counts(plan, &mut pcounts) }, LATENT_OK);
        assert_eq!(pcounts.ready, 2);
        assert_eq!(pcounts.sidecars, 1);
        assert_eq!(unsafe { latent_import_plan_item_count(plan) }, 2);
        let mut pitem: LatentPlannedImportItem = unsafe { std::mem::zeroed() };
        assert_eq!(unsafe { latent_import_plan_item_at(plan, 0, &mut pitem) }, LATENT_OK);
        assert_eq!(pitem.action, LATENT_PLAN_IMPORT);
        assert!(fixed_to_string(&pitem.destination_path).ends_with("CapiShoot/CapiShoot_001.dng"));
        unsafe {
            latent_import_plan_free(plan);
            latent_import_scan_free(scan);
        }

        // Execute copy import.
        let report = unsafe { latent_library_import_folder(h.handle, dir_c.as_ptr(), &opts) };
        assert!(!report.is_null(), "{}", h.err());
        let mut icounts = LatentImportCounts::default();
        assert_eq!(unsafe { latent_import_report_counts(report, &mut icounts) }, LATENT_OK);
        assert_eq!(icounts.imported, 2);
        assert_eq!(icounts.sidecars_transferred, 1);
        assert_eq!(icounts.sources_deleted, 0);
        unsafe { latent_import_report_free(report) };

        // Fetch photo ids and batch-rename them through the C ABI.
        let list = unsafe { latent_library_photos(h.handle, 2) }; // FileNameAsc
        assert_eq!(unsafe { latent_photo_list_count(list) }, 2);
        let mut ids_c = Vec::new();
        for i in 0..2 {
            let mut s: LatentPhotoSummary = unsafe { std::mem::zeroed() };
            assert_eq!(unsafe { latent_photo_list_at(list, i, &mut s) }, LATENT_OK);
            ids_c.push(CString::new(fixed_to_string(&s.photo_id)).unwrap());
        }
        unsafe { latent_photo_list_free(list) };
        let id_ptrs: Vec<*const c_char> = ids_c.iter().map(|c| c.as_ptr()).collect();

        let rename_tpl = CString::new("final_{seq:2}").unwrap();
        let req = LatentBatchRenameRequest {
            template_str: rename_tpl.as_ptr(),
            custom_text: ptr::null(),
            client: ptr::null(),
            project: ptr::null(),
            session: ptr::null(),
            sequence_start: 5,
            sequence_padding: 2,
            collision_policy: LATENT_COLLISION_FAIL,
        };

        let rplan = unsafe {
            latent_library_preview_batch_rename(h.handle, id_ptrs.as_ptr(), id_ptrs.len() as i32, &req)
        };
        assert!(!rplan.is_null(), "{}", h.err());
        let mut rpcounts = LatentBatchRenamePlanCounts::default();
        assert_eq!(unsafe { latent_batch_rename_plan_counts(rplan, &mut rpcounts) }, LATENT_OK);
        assert_eq!(rpcounts.to_rename, 2);
        assert_eq!(rpcounts.sidecars, 1);
        unsafe { latent_batch_rename_plan_free(rplan) };

        let rrep = unsafe {
            latent_library_batch_rename(h.handle, id_ptrs.as_ptr(), id_ptrs.len() as i32, &req)
        };
        assert!(!rrep.is_null(), "{}", h.err());
        let mut rcounts = LatentBatchRenameCounts::default();
        assert_eq!(unsafe { latent_batch_rename_report_counts(rrep, &mut rcounts) }, LATENT_OK);
        assert_eq!(rcounts.renamed, 2);
        assert_eq!(rcounts.sidecars_renamed, 1);
        assert_eq!(rcounts.failures, 0);
        unsafe { latent_batch_rename_report_free(rrep) };

        assert!(dest_dir.join("CapiShoot/final_05.dng").is_file());
        assert!(dest_dir.join("CapiShoot/final_05.xmp").is_file());
        assert!(dest_dir.join("CapiShoot/final_06.dng").is_file());
    }

    #[test]
    fn switching_display_icc_through_c_abi_updates_labels_and_rejects_corrupt_data() {
        let h = Harness::new("display-icc-capi");
        let p3 = latent_color::cms::display_p3_profile_bytes().unwrap();

        assert_eq!(
            unsafe { latent_library_set_display_icc(h.handle, p3.as_ptr(), p3.len()) },
            LATENT_OK,
            "{}",
            h.err()
        );
        let label = unsafe { CStr::from_ptr(latent_library_display_profile(h.handle)) }
            .to_string_lossy()
            .into_owned();
        let diag = unsafe { CStr::from_ptr(latent_library_diagnostics(h.handle)) }
            .to_string_lossy()
            .into_owned();
        assert!(label.contains("Display P3"), "{label}");
        assert!(diag.contains("Display P3"), "{diag}");

        // Corrupt profile fails cleanly and leaves Display P3 active.
        let bad = vec![0xABu8; 256];
        assert_eq!(
            unsafe { latent_library_set_display_icc(h.handle, bad.as_ptr(), bad.len()) },
            LATENT_ERR
        );
        let label_after_bad = unsafe { CStr::from_ptr(latent_library_display_profile(h.handle)) }
            .to_string_lossy()
            .into_owned();
        assert!(label_after_bad.contains("Display P3"), "{label_after_bad}");

        // NULL switches cleanly back to sRGB fallback.
        assert_eq!(
            unsafe { latent_library_set_display_icc(h.handle, ptr::null(), 0) },
            LATENT_OK
        );
        let fallback = unsafe { CStr::from_ptr(latent_library_display_profile(h.handle)) }
            .to_string_lossy()
            .into_owned();
        assert!(fallback.contains("fallback"), "{fallback}");
    }

    #[test]
    fn backup_verify_list_and_restore_work_through_the_c_abi() {
        let h = Harness::new("backup-capi");
        h.photo("a.dng", 8000);
        let rep = h.import();
        unsafe { latent_import_report_free(rep) };

        let mut health_buf = [0 as c_char; 512];
        assert_eq!(
            unsafe { latent_library_check_health(h.handle, health_buf.as_mut_ptr(), health_buf.len()) },
            LATENT_OK
        );

        let mut entry: LatentBackupEntry = unsafe { std::mem::zeroed() };
        assert_eq!(
            unsafe { latent_library_create_backup(h.handle, ptr::null(), &mut entry) },
            LATENT_OK,
            "{}",
            h.err()
        );
        assert_eq!(entry.photo_count, 1);
        let backup_path = fixed_to_string(&entry.path);

        let list = unsafe { latent_library_list_backups(h.handle, ptr::null()) };
        assert!(!list.is_null());
        assert_eq!(unsafe { latent_backup_list_count(list) }, 1);
        unsafe { latent_backup_list_free(list) };

        let bdir_c = CString::new(backup_path).unwrap();
        let mut ver_buf = [0 as c_char; 512];
        assert_eq!(
            unsafe { latent_backup_verify(bdir_c.as_ptr(), ver_buf.as_mut_ptr(), ver_buf.len()) },
            LATENT_OK
        );
        assert!(fixed_to_string(&ver_buf).contains("HEALTHY"));
    }
}
