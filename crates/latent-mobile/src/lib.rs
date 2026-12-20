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

use latent_edit::{EditParams, EditKernel, OutputSpace, SceneImage};
use latent_gpu::{EditUniforms, GpuContext, GpuRenderer};
use latent_smartpreview::{SmartPreview, SourceInfo};
use latent_sync::channel::{device_id, Identity};
use latent_sync::client::{self, ClientStore, NewLocalAsset, PairingSession};
use std::collections::HashMap;
use std::ffi::{c_char, CStr, CString};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

/// ABI version. Bump on any signature or semantic change.
pub const ABI_VERSION: u32 = 5;

/// The app's handle.
pub struct LatentMobile {
    dir: PathBuf,
    identity: Identity,
    device_name: String,
    store: Mutex<ClientStore>,
    previews: Mutex<HashMap<String, Arc<SmartPreview>>>,
}

/// Process-wide GPU renderer (Metal via wgpu). `None` means init failed; CPU is used.
fn shared_gpu() -> Option<&'static Arc<GpuRenderer>> {
    static GPU: OnceLock<Option<Arc<GpuRenderer>>> = OnceLock::new();
    GPU.get_or_init(|| {
        match GpuContext::new_blocking() {
            Ok(ctx) => match GpuRenderer::new(Arc::new(ctx)) {
                Ok(r) => Some(Arc::new(r)),
                Err(_) => None,
            },
            Err(_) => None,
        }
    })
    .as_ref()
}

/// Render a smart-preview scene with GPU EditKernel+ACES when available, else CPU.
fn render_preview_scene(
    scene: &SceneImage<'_>,
    params: &EditParams,
    max_w: u32,
    max_h: u32,
    space: OutputSpace,
) -> latent_edit::Rendered {
    if let Some(gpu) = shared_gpu() {
        let p = params.sanitised();
        let (mut rgb, out_w, out_h) = latent_edit::resample_for_edit(scene, &p, max_w, max_h);
        if latent_edit::spatial::has_scene_spatial(&p) {
            latent_edit::spatial::apply_scene_spatial(&mut rgb, out_w, out_h, scene.reference_white, &p);
        }
        let kernel = EditKernel::new(&p, scene.reference_white);
        let gp = kernel.gpu_parts();
        let edits = EditUniforms::from_parts(
            gp.wb,
            gp.look_matrix,
            gp.luma,
            gp.gain,
            gp.contrast_power,
            gp.saturation,
            [gp.highlights, gp.shadows, gp.whites, gp.blacks],
            gp.levels,
            gp.flags,
            gp.hsl,
            gp.curve_lut,
        );
        if gpu.process_band_edited(&mut rgb, &edits).is_ok() {
            for s in &mut rgb {
                *s = s.clamp(0.0, 1.0);
            }
            if latent_edit::spatial::has_display_sharpening(&p) {
                latent_edit::spatial::apply_display_sharpening(&mut rgb, out_w, out_h, &p);
            }
            return latent_edit::encode_display_ap1(&rgb, out_w, out_h, space);
        }
    }
    latent_edit::render(scene, params, max_w, max_h, space)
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
        Ok(Box::into_raw(Box::new(LatentMobile { dir, identity, device_name, store: Mutex::new(store), previews: Mutex::new(HashMap::new()) })))
    })
}

/// Close a handle.
#[no_mangle]
pub unsafe extern "C" fn latent_m_close(h: *mut LatentMobile) {
    if !h.is_null() {
        drop(Box::from_raw(h));
    }
}

/// `{"device_id","fingerprint","device_name","server":ServerInfo|null,"outbox":n,"open_conflicts":n,"abi":n,"renderer":s,"gpu":bool}`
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
            "gpu": shared_gpu().is_some(),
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

/// Persisted undo/redo state for an asset (`HistoryState` JSON).
#[no_mangle]
pub extern "C" fn latent_m_history_json(h: *const LatentMobile, asset: *const c_char, err: *mut *mut c_char) -> *mut c_char {
    guard(err, std::ptr::null_mut(), || {
        let m = handle(h)?;
        let st = m.store.lock().map_err(|_| "lock")?.history_state(&cstr(asset)?).map_err(|e| e.to_string())?;
        Ok(out_string(json(&st)))
    })
}

/// Step back one edit in the persisted phone timeline. Returns the newly applied
/// `EditParams` JSON, or `""` when already at baseline, or null on error.
#[no_mangle]
pub extern "C" fn latent_m_undo(h: *const LatentMobile, asset: *const c_char, err: *mut *mut c_char) -> *mut c_char {
    guard(err, std::ptr::null_mut(), || {
        let m = handle(h)?;
        let res = m.store.lock().map_err(|_| "lock")?.undo(&cstr(asset)?).map_err(|e| e.to_string())?;
        Ok(out_string(res.map(|p| p.to_json()).unwrap_or_default()))
    })
}

/// Step forward one edit in the persisted phone timeline. Returns the newly applied
/// `EditParams` JSON, or `""` when nothing to redo, or null on error.
#[no_mangle]
pub extern "C" fn latent_m_redo(h: *const LatentMobile, asset: *const c_char, err: *mut *mut c_char) -> *mut c_char {
    guard(err, std::ptr::null_mut(), || {
        let m = handle(h)?;
        let res = m.store.lock().map_err(|_| "lock")?.redo(&cstr(asset)?).map_err(|e| e.to_string())?;
        Ok(out_string(res.map(|p| p.to_json()).unwrap_or_default()))
    })
}

#[derive(serde::Deserialize)]
struct CullingPatch {
    rating: Option<u8>,
    color_label: Option<u8>,
    pick_flag: Option<i8>,
}

/// Update culling metadata (`{"rating":0..5,"color_label":0..5,"pick_flag":-1..1}`,
/// omitted fields left unchanged) and queue for sync. Returns changed field count, or -1.
#[no_mangle]
pub extern "C" fn latent_m_set_culling(h: *const LatentMobile, asset: *const c_char, culling_json: *const c_char, err: *mut *mut c_char) -> i32 {
    guard(err, -1, || {
        let m = handle(h)?;
        let patch: CullingPatch = serde_json::from_str(&cstr(culling_json)?).map_err(|e| e.to_string())?;
        let changed = m
            .store
            .lock()
            .map_err(|_| "lock")?
            .set_local_culling(&cstr(asset)?, patch.rating, patch.color_label, patch.pick_flag)
            .map_err(|e| e.to_string())?;
        Ok(changed.len() as i32)
    })
}

/// Display-only Kelvin temperature label for a relative `latent-edit/v1` temperature
/// slider offset, given the photo's as-shot CCT from smart-preview metadata (P3-6).
#[no_mangle]
pub extern "C" fn latent_m_kelvin_label(as_shot_kelvin: f64, temperature: f64) -> f64 {
    if !as_shot_kelvin.is_finite() || as_shot_kelvin <= 0.0 || !temperature.is_finite() {
        return 0.0;
    }
    latent_edit::wb::kelvin_label(as_shot_kelvin, temperature)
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
        let r = render_preview_scene(&sp.scene(), &p, max_w, max_h, space);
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
/// sets `*code_out` to the request ID and six-digit code separated by a space.
#[no_mangle]
pub extern "C" fn latent_m_pair_begin(h: *const LatentMobile, address: *const c_char, code_out: *mut *mut c_char, err: *mut *mut c_char) -> *mut LatentMPairing {
    guard(err, std::ptr::null_mut(), || {
        let m = handle(h)?;
        let s = PairingSession::begin(&cstr(address)?, &m.identity, &m.device_name).map_err(|e| e.to_string())?;
        if !code_out.is_null() {
            let code = format!("{} {}", s.request_id(), s.code());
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

/// JSON array of known Macs ([`latent_sync::client::KnownServer`]).
#[no_mangle]
pub extern "C" fn latent_m_known_servers_json(h: *const LatentMobile, err: *mut *mut c_char) -> *mut c_char {
    guard(err, std::ptr::null_mut(), || {
        let m = handle(h)?;
        let v = m.store.lock().map_err(|_| "lock")?.known_servers().map_err(|e| e.to_string())?;
        Ok(out_string(json(&v)))
    })
}

/// Activate a previously paired Mac by public-key hex.
#[no_mangle]
pub extern "C" fn latent_m_activate_server(h: *const LatentMobile, public_key: *const c_char, err: *mut *mut c_char) -> i32 {
    guard(err, -1, || {
        let m = handle(h)?;
        m.store
            .lock()
            .map_err(|_| "lock")?
            .activate_server(&cstr(public_key)?)
            .map_err(|e| e.to_string())?;
        Ok(0)
    })
}

/// Remove a Mac from the known list (and forget it if active).
#[no_mangle]
pub extern "C" fn latent_m_remove_known_server(h: *const LatentMobile, public_key: *const c_char, err: *mut *mut c_char) -> i32 {
    guard(err, -1, || {
        let m = handle(h)?;
        m.store
            .lock()
            .map_err(|_| "lock")?
            .remove_known_server(&cstr(public_key)?)
            .map_err(|e| e.to_string())?;
        Ok(0)
    })
}

/// Discard the outbox so a different Mac can be activated. Returns the number removed.
#[no_mangle]
pub extern "C" fn latent_m_discard_outbox(h: *const LatentMobile, err: *mut *mut c_char) -> i32 {
    guard(err, -1, || {
        let m = handle(h)?;
        let n = m.store.lock().map_err(|_| "lock")?.discard_outbox().map_err(|e| e.to_string())?;
        Ok(n as i32)
    })
}

#[derive(Default, serde::Deserialize)]
struct LocalImportMeta {
    source_width: Option<u32>,
    source_height: Option<u32>,
    camera: Option<String>,
    lens: Option<String>,
    iso: Option<f32>,
    shutter_seconds: Option<f32>,
    aperture: Option<f32>,
    focal_length_mm: Option<f32>,
    capture_time_unix: Option<i64>,
}

/// Import a photo from the device's local library (decoded to RGBA8 by the OS picker).
/// Converts display-referred sRGB (`color_space = 0`) or Display P3 (`color_space = 1`) into
/// a scene-linear ACEScg `.lsp` proxy on device, registers it as a `"local"` asset (never
/// queued for Mac sync), and returns its newly assigned `asset_id` string.
#[no_mangle]
pub extern "C" fn latent_m_import_local(
    h: *const LatentMobile,
    file_name: *const c_char,
    width: u32,
    height: u32,
    rgba: *const u8,
    rgba_len: usize,
    color_space: i32,
    meta_json: *const c_char,
    err: *mut *mut c_char,
) -> *mut c_char {
    guard(err, std::ptr::null_mut(), || {
        let m = handle(h)?;
        let expected = (width as usize).checked_mul(height as usize).and_then(|n| n.checked_mul(4)).ok_or("image dimensions overflow")?;
        if width == 0 || height == 0 || rgba.is_null() || rgba_len != expected {
            return Err("invalid RGBA buffer for local import".into());
        }
        let file_name = cstr(file_name)?;
        let meta: LocalImportMeta = if meta_json.is_null() {
            LocalImportMeta::default()
        } else {
            let s = cstr(meta_json)?;
            if s.trim().is_empty() {
                LocalImportMeta::default()
            } else {
                serde_json::from_str(&s).map_err(|e| format!("invalid import metadata: {e}"))?
            }
        };
        // SAFETY: validated non-null and exact byte length above.
        let pixels = unsafe { std::slice::from_raw_parts(rgba, rgba_len) };
        let space = if color_space == 1 { OutputSpace::DisplayP3 } else { OutputSpace::Srgb };
        let scene = latent_edit::render::display_rgba_to_acescg(pixels, width, height, space);

        let asset_id = format!("local-{}", client::random_id());
        let src_w = meta.source_width.filter(|&v| v > 0).unwrap_or(width);
        let src_h = meta.source_height.filter(|&v| v > 0).unwrap_or(height);
        let camera = meta.camera.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "On This Device".into());
        let info = SourceInfo {
            asset_id: asset_id.clone(),
            reference_white: 1.0,
            source_content_hash: String::new(),
            source_file_name: file_name.clone(),
            camera: camera.clone(),
            lens: meta.lens.unwrap_or_default(),
            iso: meta.iso.unwrap_or(0.0),
            shutter_seconds: meta.shutter_seconds.unwrap_or(0.0),
            aperture: meta.aperture.unwrap_or(0.0),
            focal_length_mm: meta.focal_length_mm.unwrap_or(0.0),
            capture_time_unix: meta.capture_time_unix,
            produced_by: format!("on-device import (inverse ACES from {})", space.label()),
            working_space: "ACEScg (AP1, D60) scene-linear".into(),
            working_space_version: "latent-working/v1".into(),
            mantissa_bits: 0,
            as_shot_kelvin: None,
            force_v1: false,
            log_steps_per_stop: 0,
            detail_qstep: 0,
            dwt_levels: 0,
        };
        let bytes = latent_smartpreview::encode_exact(&scene, width, height, src_w, src_h, &info).map_err(|e| e.to_string())?;
        let sp_meta = latent_smartpreview::read_metadata(&bytes).map_err(|e| e.to_string())?;

        let mut store = m.store.lock().map_err(|_| "lock")?;
        let out_path = store.preview_path(&asset_id);
        let tmp_path = out_path.with_extension("lsp.tmp");
        std::fs::write(&tmp_path, &bytes).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp_path, &out_path).map_err(|e| e.to_string())?;

        store
            .add_local_asset(&NewLocalAsset {
                asset_id: asset_id.clone(),
                file_name,
                camera,
                capture_time_unix: meta.capture_time_unix,
                preview_hash: sp_meta.payload_blake3,
                preview_size: bytes.len() as u64,
                preview_width: width,
                preview_height: height,
                source_width: src_w,
                source_height: src_h,
            })
            .map_err(|e| e.to_string())?;
        Ok(out_string(asset_id))
    })
}

/// Built-in presets as JSON `[{id,name,category,description}, ...]`.
#[no_mangle]
pub extern "C" fn latent_m_presets_json(err: *mut *mut c_char) -> *mut c_char {
    guard(err, std::ptr::null_mut(), || {
        let rows: Vec<serde_json::Value> = latent_edit::builtin_presets()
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
        Ok(out_string(json(&rows)))
    })
}

/// Apply a built-in preset onto the asset's current edits, persist, and return the new
/// `EditParams` JSON. Crop, exposure, and white balance stay unless the preset declares them.
#[no_mangle]
pub extern "C" fn latent_m_apply_preset(
    h: *const LatentMobile,
    asset: *const c_char,
    preset_id: *const c_char,
    err: *mut *mut c_char,
) -> *mut c_char {
    guard(err, std::ptr::null_mut(), || {
        let m = handle(h)?;
        let asset = cstr(asset)?;
        let preset_id = cstr(preset_id)?;
        let preset = latent_edit::builtin_presets()
            .into_iter()
            .find(|p| p.id == preset_id)
            .ok_or_else(|| format!("unknown preset `{preset_id}`"))?;
        let mut store = m.store.lock().map_err(|_| "lock")?;
        let base = store.local_params(&asset).map_err(|e| e.to_string())?;
        let merged = preset.apply_to(&base);
        store
            .set_local_params(&asset, &merged)
            .map_err(|e| e.to_string())?;
        Ok(out_string(merged.to_json()))
    })
}

/// Paste an edit document onto an asset, preserving the destination crop.
/// Returns the applied `EditParams` JSON.
#[no_mangle]
pub extern "C" fn latent_m_paste_adjustments(
    h: *const LatentMobile,
    asset: *const c_char,
    params_json: *const c_char,
    err: *mut *mut c_char,
) -> *mut c_char {
    guard(err, std::ptr::null_mut(), || {
        let m = handle(h)?;
        let asset = cstr(asset)?;
        let incoming = EditParams::from_json(&cstr(params_json)?).map_err(|e| e.to_string())?;
        let mut store = m.store.lock().map_err(|_| "lock")?;
        let current = store.local_params(&asset).map_err(|e| e.to_string())?;
        let mut next = incoming.sanitised();
        next.crop = current.crop;
        store
            .set_local_params(&asset, &next)
            .map_err(|e| e.to_string())?;
        Ok(out_string(next.to_json()))
    })
}

/// Remove an on-device local asset, its edit timeline, and its `.lsp` preview file.
/// Refuses to delete Mac-synced assets. Returns 0 on success, -1 on error.
#[no_mangle]
pub extern "C" fn latent_m_delete_local(h: *const LatentMobile, asset: *const c_char, err: *mut *mut c_char) -> i32 {
    guard(err, -1, || {
        let m = handle(h)?;
        let id = cstr(asset)?;
        m.store.lock().map_err(|_| "lock")?.delete_local_asset(&id).map_err(|e| e.to_string())?;
        m.previews.lock().map_err(|_| "lock")?.remove(&id);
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

        // Kelvin label helper matches latent-edit::wb.
        let k0 = latent_m_kelvin_label(5500.0, 0.0);
        assert!((k0 - 5500.0).abs() < 1e-6);
        assert!(latent_m_kelvin_label(5500.0, 40.0) > 5500.0);
        assert_eq!(latent_m_kelvin_label(0.0, 10.0), 0.0);

        // Unknown asset culling / history / undo return errors cleanly.
        let mut err4: *mut c_char = std::ptr::null_mut();
        let cj = CString::new(r#"{"rating":4}"#).unwrap();
        assert_eq!(latent_m_set_culling(h, a.as_ptr(), cj.as_ptr(), &mut err4), -1);
        assert!(!err4.is_null());
        unsafe { latent_m_string_free(err4) };

        let mut err5: *mut c_char = std::ptr::null_mut();
        assert!(latent_m_history_json(h, a.as_ptr(), &mut err5).is_null());
        assert!(!err5.is_null());
        unsafe { latent_m_string_free(err5) };

        // On-device local photo import, edit, undo, culling (never touches outbox), render & delete.
        let rgba: Vec<u8> = (0..16 * 16).flat_map(|_| [128u8, 128, 128, 255]).collect();
        let fname = CString::new("IMG_0001.HEIC").unwrap();
        let meta_j = CString::new(r#"{"camera":"iPhone 17 Pro","source_width":4032,"source_height":3024}"#).unwrap();
        let mut err_imp: *mut c_char = std::ptr::null_mut();
        let local_id_ptr = latent_m_import_local(h, fname.as_ptr(), 16, 16, rgba.as_ptr(), rgba.len(), 0, meta_j.as_ptr(), &mut err_imp);
        assert!(!local_id_ptr.is_null() && err_imp.is_null());
        let local_id = unsafe { CStr::from_ptr(local_id_ptr) }.to_str().unwrap().to_string();
        assert!(local_id.starts_with("local-"));
        unsafe { latent_m_string_free(local_id_ptr) };

        let cid = CString::new(local_id.as_str()).unwrap();
        let edited = CString::new(EditParams { exposure: 1.0, ..Default::default() }.to_json()).unwrap();
        let mut err_ed: *mut c_char = std::ptr::null_mut();
        assert_eq!(latent_m_set_params(h, cid.as_ptr(), edited.as_ptr(), &mut err_ed), 1);
        assert!(err_ed.is_null());
        let cull = CString::new(r#"{"rating":5,"pick_flag":1}"#).unwrap();
        assert_eq!(latent_m_set_culling(h, cid.as_ptr(), cull.as_ptr(), &mut err_ed), 2);
        // Local assets must NEVER enqueue into the Mac sync outbox.
        let st2 = latent_m_status_json(h, &mut err_ed);
        let v2: serde_json::Value = serde_json::from_str(unsafe { CStr::from_ptr(st2) }.to_str().unwrap()).unwrap();
        assert_eq!(v2["outbox"], 0);
        unsafe { latent_m_string_free(st2) };

        // Render and verify undo works on local assets.
        let mut img = LatentMImage { width: 0, height: 0, rgba: std::ptr::null_mut(), len: 0 };
        let neutral = CString::new(EditParams::default().to_json()).unwrap();
        assert_eq!(latent_m_render(h, cid.as_ptr(), neutral.as_ptr(), 16, 16, 0, &mut img, &mut err_ed), 0);
        assert_eq!((img.width, img.height), (16, 16));
        let px0 = unsafe { *img.rgba };
        assert!(px0.abs_diff(128) <= 3, "neutral render should match ~128, got {px0}");
        unsafe { latent_m_image_free(&mut img) };

        let undone = latent_m_undo(h, cid.as_ptr(), &mut err_ed);
        assert!(!undone.is_null() && err_ed.is_null());
        unsafe { latent_m_string_free(undone) };

        // Built-in presets and paste preserve crop/exposure unless the preset declares them.
        let presets = latent_m_presets_json(&mut err_ed);
        assert!(!presets.is_null() && err_ed.is_null());
        let preset_rows: serde_json::Value =
            serde_json::from_str(unsafe { CStr::from_ptr(presets) }.to_str().unwrap()).unwrap();
        unsafe { latent_m_string_free(presets) };
        assert!(preset_rows.as_array().map(|a| a.len()).unwrap_or(0) >= 5);
        let cropped = EditParams {
            exposure: 0.4,
            crop: latent_edit::Crop {
                x: 0.1,
                y: 0.1,
                w: 0.8,
                h: 0.8,
            },
            ..Default::default()
        };
        let cropped_json = CString::new(cropped.to_json()).unwrap();
        assert!(latent_m_set_params(h, cid.as_ptr(), cropped_json.as_ptr(), &mut err_ed) >= 1);
        let preset = CString::new("clean-daylight").unwrap();
        let applied = latent_m_apply_preset(h, cid.as_ptr(), preset.as_ptr(), &mut err_ed);
        assert!(!applied.is_null() && err_ed.is_null());
        let applied_params =
            EditParams::from_json(unsafe { CStr::from_ptr(applied) }.to_str().unwrap()).unwrap();
        unsafe { latent_m_string_free(applied) };
        assert!((applied_params.exposure - 0.4).abs() < 1e-5);
        assert!((applied_params.crop.x - 0.1).abs() < 1e-5);

        let paste_src = CString::new(
            EditParams {
                contrast: 18.0,
                crop: latent_edit::Crop {
                    x: 0.2,
                    y: 0.2,
                    w: 0.5,
                    h: 0.5,
                },
                ..Default::default()
            }
            .to_json(),
        )
        .unwrap();
        let pasted = latent_m_paste_adjustments(h, cid.as_ptr(), paste_src.as_ptr(), &mut err_ed);
        assert!(!pasted.is_null() && err_ed.is_null());
        let pasted_params =
            EditParams::from_json(unsafe { CStr::from_ptr(pasted) }.to_str().unwrap()).unwrap();
        unsafe { latent_m_string_free(pasted) };
        assert!((pasted_params.contrast - 18.0).abs() < 1e-5);
        assert!((pasted_params.crop.x - 0.1).abs() < 1e-5);

        // Delete local asset cleanly.
        assert_eq!(latent_m_delete_local(h, cid.as_ptr(), &mut err_ed), 0);
        assert!(err_ed.is_null());

        unsafe { latent_m_close(h) };
    }

    #[test]
    fn gpu_edit_kernel_matches_cpu_within_one_level() {
        // Requires a Metal/Vulkan adapter (macOS CI / local Mac). Skip only if init fails.
        let Some(gpu) = shared_gpu() else {
            eprintln!("skipping: no GPU adapter");
            return;
        };
        let mut data = vec![0.18f32; 64 * 48 * 3];
        for (i, px) in data.chunks_exact_mut(3).enumerate() {
            let t = (i % 17) as f32 / 16.0;
            px[0] = 0.02 + t;
            px[1] = 0.04 + 0.5 * t;
            px[2] = 0.01 + 0.25 * t;
        }
        let scene = SceneImage {
            width: 64,
            height: 48,
            data: &data,
            reference_white: 1.0,
        };
        let mut hsl = latent_edit::HslAdjustments::default();
        hsl.red = latent_edit::HslBand { hue: 25.0, saturation: -20.0, luminance: 15.0 };
        hsl.blue = latent_edit::HslBand { hue: -15.0, saturation: 30.0, luminance: -10.0 };
        let mut curves = latent_edit::ToneCurve::default();
        curves.luma = latent_edit::CurveChannel::from_points(&[[0.0, 0.0], [0.25, 0.18], [0.75, 0.84], [1.0, 1.0]]);
        curves.red = latent_edit::CurveChannel::from_points(&[[0.0, 0.0], [0.5, 0.56], [1.0, 1.0]]);
        let params = EditParams {
            look: latent_edit::Look::Vivid,
            exposure: 0.7,
            contrast: 20.0,
            highlights: -45.0,
            shadows: 35.0,
            whites: 20.0,
            blacks: -15.0,
            levels: latent_edit::Levels { black: 0.04, gamma: 1.15, white: 0.96 },
            curves,
            hsl,
            saturation: -15.0,
            temperature: 12.0,
            tint: -4.0,
            ..Default::default()
        };
        let cpu = latent_edit::render(&scene, &params, 64, 48, OutputSpace::Srgb);
        let (mut rgb, w, h) = latent_edit::resample_for_edit(&scene, &params, 64, 48);
        let kernel = EditKernel::new(&params, scene.reference_white);
        let gp = kernel.gpu_parts();
        let edits = EditUniforms::from_parts(
            gp.wb,
            gp.look_matrix,
            gp.luma,
            gp.gain,
            gp.contrast_power,
            gp.saturation,
            [gp.highlights, gp.shadows, gp.whites, gp.blacks],
            gp.levels,
            gp.flags,
            gp.hsl,
            gp.curve_lut,
        );
        gpu.process_band_edited(&mut rgb, &edits).expect("gpu");
        for s in &mut rgb {
            *s = s.clamp(0.0, 1.0);
        }
        let gpu_out = latent_edit::encode_display_ap1(&rgb, w, h, OutputSpace::Srgb);
        assert_eq!((cpu.width, cpu.height), (gpu_out.width, gpu_out.height));
        let mut worst = 0u8;
        for (&a, &b) in cpu.rgba.iter().zip(&gpu_out.rgba) {
            worst = worst.max(a.abs_diff(b));
        }
        assert!(
            worst <= 1,
            "GPU vs CPU worst channel delta {worst} (allow 1 level)"
        );
        let _ = gpu;
    }
}
