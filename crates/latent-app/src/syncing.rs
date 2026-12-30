//! Desktop sync management: pairing, devices, conflicts, share/unshare.
//!
//! These are the application-API surfaces behind `latent-syncd` and the Qt Sync dialog
//! (P3-5). Integrations never touch `sync.sqlite` directly.

use std::path::{Path, PathBuf};
use std::time::Instant;

use latent_color::exposure::analyse_default;
use latent_core::error::{Error, Result};
use latent_core::{hash_file, PhotoId};
use latent_render::{decode_to_working_space, DecodeOptions};
use latent_smartpreview::SourceInfo;
use latent_sync::channel::Identity;
use latent_sync::protocol::ConflictInfo;
use latent_sync::server_store::{Device, NewAsset, PairingRequest};

use crate::editing::store_err;
use crate::{folder_of, Library, PhotoSummary, SortOrder};

/// What a share produced.
#[derive(Clone, Debug)]
pub struct ShareReport {
    /// Asset id (photo content hash hex).
    pub asset_id: String,
    /// File name.
    pub file_name: String,
    /// Preview size.
    pub preview: (u32, u32),
    /// Original size.
    pub source: (u32, u32),
    /// `.lsp` bytes.
    pub bytes: u64,
    /// Decode time, ms.
    pub decode_ms: u128,
    /// Encode time, ms.
    pub encode_ms: u128,
    /// Reference white.
    pub reference_white: f32,
}

fn previews_dir(edit_store_path: &Path) -> PathBuf {
    edit_store_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("previews")
}

fn find_photo(lib: &Library, needle: &str) -> Result<PhotoSummary> {
    let photos = lib.photos(SortOrder::ImportOrderAsc)?;
    if let Some(id) = PhotoId::parse(needle) {
        if let Some(p) = photos.iter().find(|p| p.photo_id == id) {
            return Ok(p.clone());
        }
    }
    let m: Vec<_> = photos
        .into_iter()
        .filter(|p| p.photo_id.to_hex().starts_with(needle) || p.file_name == needle)
        .collect();
    match m.len() {
        1 => Ok(m.into_iter().next().unwrap()),
        0 => Err(Error::InvalidArgument(format!("no catalog photo matches `{needle}`"))),
        n => Err(Error::InvalidArgument(format!(
            "{n} catalog photos match `{needle}`; use a longer id"
        ))),
    }
}

fn build_smart_preview(
    path: &Path,
    asset_id: &str,
    long_edge: u32,
    decode: &DecodeOptions,
) -> Result<(Vec<u8>, ShareReport)> {
    let t = Instant::now();
    let working = decode_to_working_space(path, decode)
        .map_err(|e| Error::InvalidArgument(e.to_string()))?;
    let decode_ms = t.elapsed().as_millis();
    let stats = analyse_default(&working.image);
    let content_hash = hash_file(path)?;
    let m = &working.metadata;
    let info = SourceInfo {
        asset_id: asset_id.to_string(),
        reference_white: stats.reference_white,
        source_content_hash: content_hash.to_string(),
        source_file_name: path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        camera: m.camera(),
        lens: m.lens.clone(),
        iso: m.iso_speed,
        shutter_seconds: m.shutter_seconds,
        aperture: m.aperture,
        focal_length_mm: m.focal_length_mm,
        capture_time_unix: m.timestamp_unix,
        produced_by: format!(
            "{} | {} | latent-app {}",
            working.decode_report.summary(),
            latent_color::WORKING_SPACE_VERSION,
            env!("CARGO_PKG_VERSION")
        ),
        working_space: latent_color::WORKING_SPACE_NAME.into(),
        working_space_version: latent_color::WORKING_SPACE_VERSION.into(),
        mantissa_bits: 0, // v1 only; ignored for default v2
        as_shot_kelvin: working.as_shot_kelvin(),
        // Same policy as latent-syncd: lossy log/Haar v2 unless LATENT_SMARTPREVIEW_FORCE_V1 is set.
        force_v1: std::env::var_os("LATENT_SMARTPREVIEW_FORCE_V1").is_some(),
        log_steps_per_stop: 0,
        detail_qstep: 0,
        dwt_levels: 0,
    };
    let t = Instant::now();
    let (w, h) = (working.image.width(), working.image.height());
    let bytes = latent_smartpreview::encode(working.image.data(), w, h, long_edge, &info)
        .map_err(|e| Error::InvalidArgument(e.to_string()))?;
    let encode_ms = t.elapsed().as_millis();
    let meta = latent_smartpreview::read_metadata(&bytes)
        .map_err(|e| Error::InvalidArgument(e.to_string()))?;
    let report = ShareReport {
        asset_id: asset_id.into(),
        file_name: info.source_file_name.clone(),
        preview: (meta.width, meta.height),
        source: (w, h),
        bytes: bytes.len() as u64,
        decode_ms,
        encode_ms,
        reference_white: stats.reference_white,
    };
    Ok((bytes, report))
}

impl Library {
    /// Fingerprint of this Mac's sync identity (creates the key on first use).
    pub fn sync_identity_fingerprint(&self) -> Result<String> {
        let hex = self
            .edit_store
            .identity_hex(|| Identity::generate().to_hex())
            .map_err(store_err)?;
        let id = Identity::from_hex(&hex)
            .ok_or_else(|| Error::InvalidArgument("stored identity is malformed".into()))?;
        Ok(id.fingerprint())
    }

    /// Pending pairing requests waiting for Mac approval.
    pub fn sync_pending_pairings(&self) -> Result<Vec<PairingRequest>> {
        self.edit_store.pending_pairings().map_err(store_err)
    }

    /// Approve a pairing request with the six-digit code shown on the phone.
    pub fn sync_approve(&mut self, request_id: i64, code: &str) -> Result<PairingRequest> {
        self.edit_store.approve(request_id, code).map_err(store_err)
    }

    /// Deny a pending pairing request.
    pub fn sync_deny(&mut self, request_id: i64) -> Result<()> {
        self.edit_store.deny(request_id).map_err(store_err)
    }

    /// Authorised and revoked devices.
    pub fn sync_devices(&self) -> Result<Vec<Device>> {
        self.edit_store.devices().map_err(store_err)
    }

    /// Revoke a device by id or unique prefix.
    pub fn sync_revoke(&mut self, device_prefix: &str) -> Result<Device> {
        self.edit_store.revoke(device_prefix).map_err(store_err)
    }

    /// Open conflicts (or all when `open_only` is false).
    pub fn sync_conflicts(&self, open_only: bool) -> Result<Vec<ConflictInfo>> {
        self.edit_store.all_conflicts(open_only).map_err(store_err)
    }

    /// Resolve a conflict: keep Mac value, or take the device's incoming value.
    pub fn sync_resolve(&mut self, conflict_id: i64, take_device: bool) -> Result<()> {
        self.edit_store
            .resolve_on_mac(conflict_id, take_device)
            .map_err(store_err)
    }

    /// Shared assets currently listed in the edit store.
    pub fn sync_shared_assets(&self) -> Result<Vec<latent_sync::protocol::AssetRecord>> {
        self.edit_store.assets().map_err(store_err)
    }

    /// Build a smart preview and share a catalog photo with paired devices.
    pub fn share_photo(&mut self, needle: &str, long_edge: u32) -> Result<ShareReport> {
        let photo = find_photo(self, needle)?;
        let id = photo.photo_id.to_hex();
        let (bytes, report) =
            build_smart_preview(&photo.path, &id, long_edge, &self.full_quality_decode())?;
        let dir = previews_dir(&self.edit_store_path);
        latent_sync::create_state_dir(&dir).map_err(|e| Error::io(&dir, e))?;
        let out = dir.join(format!("{id}.lsp"));
        let tmp = out.with_extension("lsp.tmp");
        std::fs::write(&tmp, &bytes).map_err(|e| Error::io(&tmp, e))?;
        std::fs::rename(&tmp, &out).map_err(|e| Error::io(&out, e))?;
        let keywords = self.keywords(&photo.photo_id).unwrap_or_default();
        self.edit_store
            .share_asset(&NewAsset {
                asset_id: id,
                file_name: photo.file_name.clone(),
                camera: photo.camera.clone(),
                capture_time_unix: photo.captured_at_unix,
                preview_path: out,
                preview_hash: blake3::hash(&bytes).to_hex().to_string(),
                preview_size: bytes.len() as u64,
                preview_width: report.preview.0,
                preview_height: report.preview.1,
                source_width: report.source.0,
                source_height: report.source.1,
                session_id: self.session_id().unwrap_or("").to_string(),
                session_name: self.session_name().unwrap_or("").to_string(),
                folder: self
                    .session()
                    .and_then(|s| folder_of(&s.paths.root, &photo.path))
                    .map(|f| f.wire_name().to_string())
                    .unwrap_or_default(),
                rating: photo.rating,
                color_label: photo.color_label,
                pick_flag: photo.pick_flag,
                keywords,
            })
            .map_err(store_err)?;
        Ok(report)
    }

    /// Stop sharing an asset (edits and history are kept).
    pub fn unshare_photo(&mut self, needle: &str) -> Result<()> {
        let assets = self.edit_store.assets().map_err(store_err)?;
        let m: Vec<_> = assets
            .into_iter()
            .filter(|a| a.asset_id.starts_with(needle) || a.file_name == needle)
            .collect();
        let id = match m.len() {
            1 => m[0].asset_id.clone(),
            0 => {
                return Err(Error::InvalidArgument(format!(
                    "no shared asset matches `{needle}`"
                )))
            }
            n => {
                return Err(Error::InvalidArgument(format!(
                    "{n} assets match `{needle}`"
                )))
            }
        };
        self.edit_store.unshare_asset(&id).map_err(store_err)
    }
}

/// Default long edge for shared smart previews.
pub fn default_share_long_edge() -> u32 {
    latent_smartpreview::DEFAULT_LONG_EDGE
}
