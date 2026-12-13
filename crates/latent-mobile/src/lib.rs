//! `latent-mobile`: the narrow, versioned C ABI the SwiftUI app links (spec §3).
//!
//! Design rules (same as `latent-capi` on the desktop, see docs/decisions/0002-ios-core.md):
//!
//! * Opaque handles, plain scalars, UTF-8 C strings, and one pixel struct. No Rust type
//!   crosses the boundary; structured data travels as JSON strings whose shapes are the
//!   `Serialize` types in `latent_sync::client` and `latent_edit::params`.
//! * Every entry point runs inside `catch_unwind`; a panic becomes an error string.
//! * Ownership: strings returned by this library are freed with
//!   [`latent_m_string_free`], images with [`latent_m_image_free`]. Error out-params, when
//!   non-null on return, are such strings.
//! * Thread safety: a [`LatentMobile`] handle may be used from several threads. Edits and
//!   queries share one SQLite connection behind a mutex; [`latent_m_sync`] opens its own
//!   connection so a long sync never blocks the editor; renders run outside any lock.
//!
//! The header is `ios/LatentCore/include/latent_mobile.h`; `LATENT_M_ABI_VERSION` there must
//! equal [`ABI_VERSION`], which the Swift side checks at launch.

#![allow(clippy::missing_safety_doc)]

use latent_edit::{EditParams, OutputSpace};
use latent_smartpreview::SmartPreview;
use latent_sync::channel::{device_id, Identity};
use latent_sync::client::{self, ClientStore, PairingSession};
use std::collections::HashMap;
use std::ffi::{c_char, CStr, CString};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// ABI version. Bump on any signature or semantic change.
pub const ABI_VERSION: u32 = 1;

/// The app's handle.
pub struct LatentMobile {
    dir: PathBuf,
    identity: Identity,
    device_name: String,
    store: Mutex<ClientStore>,
    previews: Mutex<HashMap<String, Arc<SmartPreview>>>,
    /// Serialises `latent_m_sync` calls so two syncs cannot interleave the same outbox and
    /// preview-part files.
    sync_lock: Mutex<()>,
}

/// A pairing in progress.
pub struct LatentMPairing(Option<PairingSession>);

/// An RGBA8 image owned by Rust.
#[repr(C)]
pub struct LatentMImage {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Bytes, `width * height * 4`, alpha 255.
    pub rgba: *mut u8,
    /// Length of `rgba`.
    pub len: usize,
}

fn cstr(p: *const c_char) -> Result<String, String> {
    if p.is_null() {
        return Err("null string argument".into());
    }
    // SAFETY: caller passes a NUL-terminated string valid for the call.
    unsafe { CStr::from_ptr(p) }.to_str().map(|s| s.to_string()).map_err(|e| e.to_string())
}

fn out_string(s: String) -> *mut c_char {
    CString::new(s.replace('\0', " ")).map(|c| c.into_raw()).unwrap_or(std::ptr::null_mut())
}

unsafe fn set_err(err: *mut *mut c_char, msg: String) {
    if !err.is_null() {
        *err = out_string(msg);
    }
}

/// Run `f`, converting `Err` and panics into an error string; returns `fallback` on failure.
fn guard<T>(err: *mut *mut c_char, fallback: T, f: impl FnOnce() -> Result<T, String>) -> T {
    if !err.is_null() {
        // SAFETY: caller-provided out-param.
        unsafe { *err = std::ptr::null_mut() };
    }
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => {
            unsafe { set_err(err, e) };
            fallback
        }
        Err(p) => {
            let msg = p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_else(|| "panic".into());
            unsafe { set_err(err, format!("internal error (panic): {msg}")) };
            fallback
        }
    }
}

fn handle<'a>(h: *const LatentMobile) -> Result<&'a LatentMobile, String> {
    // SAFETY: the handle came from latent_m_open and has not been closed.
    unsafe { h.as_ref() }.ok_or_else(|| "null handle".to_string())
}

fn json<T: serde::Serialize>(v: &T) -> String {
    serde_json::to_string(v).unwrap_or_else(|e| format!("{{\"error\":\"{e}\"}}"))
}

/// ABI version of this library.
#[no_mangle]
pub extern "C" fn latent_m_abi_version() -> u32 {
    ABI_VERSION
}

/// Free a string returned by this library.
#[no_mangle]
pub unsafe extern "C" fn latent_m_string_free(s: *mut c_char) {
    if !s.is_null() {
        drop(CString::from_raw(s));
    }
}

/// Generate a new device identity (128 hex chars). The app stores it in the Keychain.
#[no_mangle]
pub extern "C" fn latent_m_generate_identity() -> *mut c_char {
    out_string(Identity::generate().to_hex())
}

/// Open the store in `dir` with the device's identity. Returns null on failure.
#[no_mangle]
pub extern "C" fn latent_m_open(dir: *const c_char, identity_hex: *const c_char, device_name: *const c_char, err: *mut *mut c_char) -> *mut LatentMobile {
    guard(err, std::ptr::null_mut(), || {
        let dir = PathBuf::from(cstr(dir)?);
        let identity = Identity::from_hex(&cstr(identity_hex)?).ok_or("malformed identity")?;
        let device_name = cstr(device_name)?;
        let store = ClientStore::open(&dir).map_err(|e| e.to_string())?;
        Ok(Box::into_raw(Box::new(LatentMobile { dir, identity, device_name, store: Mutex::new(store), previews: Mutex::new(HashMap::new()), sync_lock: Mutex::new(()) })))
    })
}

/// Close a handle.
#[no_mangle]
pub unsafe extern "C" fn latent_m_close(h: *mut LatentMobile) {
    if !h.is_null() {
        drop(Box::from_raw(h));
    }
}

/// `{"device_id","fingerprint","device_name","server":ServerInfo|null,"outbox":n,"open_conflicts":n,"abi":n,"renderer":s}`
#[no_mangle]
pub extern "C" fn latent_m_status_json(h: *const LatentMobile, err: *mut *mut c_char) -> *mut c_char {
    guard(err, std::ptr::null_mut(), || {
        let m = handle(h)?;
        let s = m.store.lock().map_err(|_| "store lock poisoned")?;
        let v = serde_json::json!({
            "device_id": device_id(&m.identity.public),
            "fingerprint": m.identity.fingerprint(),
            "device_name": m.device_name,
            "server": s.server().map_err(|e| e.to_string())?,
            "outbox": s.outbox_len().map_err(|e| e.to_string())?,
            "open_conflicts": s.conflicts().map_err(|e| e.to_string())?.iter().filter(|c| c.state == "open").count(),
            "abi": ABI_VERSION,
            "renderer": latent_edit::RENDERER_VERSION,
            "edit_schema": latent_edit::EDIT_SCHEMA,
        });
        Ok(out_string(v.to_string()))
    })
}

/// JSON array of `LocalAsset`.
#[no_mangle]
pub extern "C" fn latent_m_assets_json(h: *const LatentMobile, err: *mut *mut c_char) -> *mut c_char {
    guard(err, std::ptr::null_mut(), || {
        let m = handle(h)?;
        let v = m.store.lock().map_err(|_| "lock")?.assets().map_err(|e| e.to_string())?;
        Ok(out_string(json(&v)))
    })
}

/// JSON array of `LocalConflict` (open and resolving).
#[no_mangle]
pub extern "C" fn latent_m_conflicts_json(h: *const LatentMobile, err: *mut *mut c_char) -> *mut c_char {
    guard(err, std::ptr::null_mut(), || {
        let m = handle(h)?;
        let v = m.store.lock().map_err(|_| "lock")?.conflicts().map_err(|e| e.to_string())?;
        Ok(out_string(json(&v)))
    })
}

/// Current local params of an asset (`latent-edit/v1` JSON).
#[no_mangle]
pub extern "C" fn latent_m_get_params(h: *const LatentMobile, asset: *const c_char, err: *mut *mut c_char) -> *mut c_char {
    guard(err, std::ptr::null_mut(), || {
        let m = handle(h)?;
        let p = m.store.lock().map_err(|_| "lock")?.local_params(&cstr(asset)?).map_err(|e| e.to_string())?;
        Ok(out_string(p.to_json()))
    })
}

/// Commit an edit (persisted + queued for sync in one transaction). Returns the number of
/// changed fields, or -1 on error.
#[no_mangle]
pub extern "C" fn latent_m_set_params(h: *const LatentMobile, asset: *const c_char, params_json: *const c_char, err: *mut *mut c_char) -> i32 {
    guard(err, -1, || {
        let m = handle(h)?;
        let p = EditParams::from_json(&cstr(params_json)?).map_err(|e| e.to_string())?;
        let changed = m.store.lock().map_err(|_| "lock")?.set_local_params(&cstr(asset)?, &p).map_err(|e| e.to_string())?;
        Ok(changed.len() as i32)
    })
}

fn preview(m: &LatentMobile, asset: &str) -> Result<Arc<SmartPreview>, String> {
    if let Some(p) = m.previews.lock().map_err(|_| "lock")?.get(asset) {
        return Ok(p.clone());
    }
    let path = m.store.lock().map_err(|_| "lock")?.preview_path(asset);
    let bytes = std::fs::read(&path).map_err(|e| format!("smart preview not downloaded yet ({e})"))?;
    let sp = Arc::new(latent_smartpreview::decode(&bytes).map_err(|e| e.to_string())?);
    let mut cache = m.previews.lock().map_err(|_| "lock")?;
    // Keep at most three decoded previews (~2048x1365x3 f32 = 34 MB each).
    if cache.len() >= 3 {
        if let Some(k) = cache.keys().find(|k| k.as_str() != asset).cloned() {
            cache.remove(&k);
        }
    }
    cache.insert(asset.to_string(), sp.clone());
    Ok(sp)
}

/// Smart-preview metadata JSON (see `latent_smartpreview::Metadata`).
#[no_mangle]
pub extern "C" fn latent_m_preview_metadata(h: *const LatentMobile, asset: *const c_char, err: *mut *mut c_char) -> *mut c_char {
    guard(err, std::ptr::null_mut(), || {
        let m = handle(h)?;
        let sp = preview(m, &cstr(asset)?)?;
        Ok(out_string(serde_json::to_string(&sp.meta).map_err(|e| e.to_string())?))
    })
}

/// Render `params_json` applied to the asset's smart preview, fitted in `max_w x max_h`.
/// `space`: 0 = sRGB, 1 = Display P3. Returns 0 on success.
#[no_mangle]
pub extern "C" fn latent_m_render(
    h: *const LatentMobile,
    asset: *const c_char,
    params_json: *const c_char,
    max_w: u32,
    max_h: u32,
    space: i32,
    out: *mut LatentMImage,
    err: *mut *mut c_char,
) -> i32 {
    guard(err, -1, || {
        let m = handle(h)?;
        if out.is_null() {
            return Err("null output image".into());
        }
        let p = EditParams::from_json(&cstr(params_json)?).map_err(|e| e.to_string())?;
        let sp = preview(m, &cstr(asset)?)?;
        let space = if space == 1 { OutputSpace::DisplayP3 } else { OutputSpace::Srgb };
        let r = latent_edit::render(&sp.scene(), &p, max_w, max_h, space);
        let mut bytes = r.rgba.into_boxed_slice();
        let len = bytes.len();
        let ptr = bytes.as_mut_ptr();
        std::mem::forget(bytes);
        // SAFETY: checked non-null above.
        unsafe { *out = LatentMImage { width: r.width, height: r.height, rgba: ptr, len } };
        Ok(0)
    })
}

/// Free an image from [`latent_m_render`].
#[no_mangle]
pub unsafe extern "C" fn latent_m_image_free(img: *mut LatentMImage) {
    if let Some(i) = img.as_mut() {
        if !i.rgba.is_null() {
            drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(i.rgba, i.len)));
            i.rgba = std::ptr::null_mut();
            i.len = 0;
        }
    }
}

/// Start pairing with the Mac at `address` ("host:port"). On success returns a session and
/// sets `*code_out` to the six-digit code to display (or "" when already paired).
#[no_mangle]
pub extern "C" fn latent_m_pair_begin(h: *const LatentMobile, address: *const c_char, code_out: *mut *mut c_char, err: *mut *mut c_char) -> *mut LatentMPairing {
    guard(err, std::ptr::null_mut(), || {
        let m = handle(h)?;
        let s = PairingSession::begin(&cstr(address)?, &m.identity, &m.device_name).map_err(|e| e.to_string())?;
        if !code_out.is_null() {
            let code = if s.already_paired() { String::new() } else { s.code().to_string() };
            // SAFETY: caller-provided out-param.
            unsafe { *code_out = out_string(code) };
        }
        Ok(Box::into_raw(Box::new(LatentMPairing(Some(s)))))
    })
}

/// Block until the Mac owner approves or refuses; consumes and frees the session. Returns
/// the paired server's `ServerInfo` JSON, or null with `err` set.
#[no_mangle]
pub extern "C" fn latent_m_pair_wait(h: *const LatentMobile, session: *mut LatentMPairing, err: *mut *mut c_char) -> *mut c_char {
    guard(err, std::ptr::null_mut(), || {
        let m = handle(h)?;
        if session.is_null() {
            return Err("null session".into());
        }
        // SAFETY: from latent_m_pair_begin; freed here exactly once.
        let mut s = unsafe { Box::from_raw(session) };
        let info = s.0.take().ok_or("session already used")?.wait().map_err(|e| e.to_string())?;
        m.store.lock().map_err(|_| "lock")?.set_server(&info).map_err(|e| e.to_string())?;
        Ok(out_string(json(&info)))
    })
}

/// Abandon a pairing session without waiting.
#[no_mangle]
pub unsafe extern "C" fn latent_m_pair_cancel(session: *mut LatentMPairing) {
    if !session.is_null() {
        drop(Box::from_raw(session));
    }
}

/// Run one sync session. `address` may be null to use the last working address. Returns a
/// `SyncReport` JSON, or null with `err` set to a `SyncError` JSON (`{"kind","message"}`).
#[no_mangle]
pub extern "C" fn latent_m_sync(h: *const LatentMobile, address: *const c_char, err: *mut *mut c_char) -> *mut c_char {
    guard(err, std::ptr::null_mut(), || {
        let m = handle(h)?;
        let _sync = m.sync_lock.lock().map_err(|_| "sync lock")?;
        let mut store = ClientStore::open(&m.dir).map_err(|e| json(&e))?;
        let addr = if address.is_null() {
            store.server().map_err(|e| json(&e))?.map(|s| s.address).filter(|a| !a.is_empty()).ok_or_else(|| {
                json(&client::SyncError { kind: "not_paired".into(), message: "no Mac address known".into() })
            })?
        } else {
            cstr(address)?
        };
        let r = client::sync(&mut store, &m.identity, &addr, &m.device_name).map_err(|e| json(&e))?;
        if r.previews_completed > 0 || r.pulled > 0 {
            // A regenerated preview must not be served from the decode cache.
            m.previews.lock().map_err(|_| "lock")?.clear();
        }
        Ok(out_string(json(&r)))
    })
}

/// Resolve a conflict (`keep_device` != 0 keeps this iPhone's value). Queued like an edit.
#[no_mangle]
pub extern "C" fn latent_m_resolve_conflict(h: *const LatentMobile, conflict_id: i64, keep_device: i32, err: *mut *mut c_char) -> i32 {
    guard(err, -1, || {
        let m = handle(h)?;
        m.store.lock().map_err(|_| "lock")?.resolve_conflict(conflict_id, keep_device != 0).map_err(|e| e.to_string())?;
        Ok(0)
    })
}

/// Forget the paired Mac (local previews and unsent edits are kept).
#[no_mangle]
pub extern "C" fn latent_m_forget_server(h: *const LatentMobile, err: *mut *mut c_char) -> i32 {
    guard(err, -1, || {
        let m = handle(h)?;
        m.store.lock().map_err(|_| "lock")?.forget_server().map_err(|e| e.to_string())?;
        Ok(0)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_edit_and_errors_through_the_c_abi() {
        let dir = std::env::temp_dir().join(format!("latent-mobile-abi-{}", latent_sync::client::random_id()));
        let d = CString::new(dir.to_string_lossy().as_ref()).unwrap();
        let id_ptr = latent_m_generate_identity();
        let name = CString::new("Test iPhone").unwrap();
        let mut err: *mut c_char = std::ptr::null_mut();
        let h = latent_m_open(d.as_ptr(), id_ptr, name.as_ptr(), &mut err);
        assert!(!h.is_null() && err.is_null());
        unsafe { latent_m_string_free(id_ptr) };

        let st = latent_m_status_json(h, &mut err);
        let v: serde_json::Value = serde_json::from_str(unsafe { CStr::from_ptr(st) }.to_str().unwrap()).unwrap();
        assert_eq!(v["outbox"], 0);
        assert!(v["server"].is_null());
        unsafe { latent_m_string_free(st) };

        // Unknown asset: an error string, not a crash.
        let a = CString::new("nope").unwrap();
        let p = CString::new(EditParams::default().to_json()).unwrap();
        assert_eq!(latent_m_set_params(h, a.as_ptr(), p.as_ptr(), &mut err), -1);
        assert!(!err.is_null());
        unsafe { latent_m_string_free(err) };

        // Sync without pairing: structured error.
        let mut err2: *mut c_char = std::ptr::null_mut();
        assert!(latent_m_sync(h, std::ptr::null(), &mut err2).is_null());
        let e: serde_json::Value = serde_json::from_str(unsafe { CStr::from_ptr(err2) }.to_str().unwrap()).unwrap();
        assert_eq!(e["kind"], "not_paired");
        unsafe { latent_m_string_free(err2) };

        // Null handle is reported, not dereferenced.
        let mut err3: *mut c_char = std::ptr::null_mut();
        assert!(latent_m_assets_json(std::ptr::null(), &mut err3).is_null());
        unsafe { latent_m_string_free(err3) };
        unsafe { latent_m_close(h) };
    }
}
