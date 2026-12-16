//! Mac-side LAN sync administration: share/unshare, pairing, devices and conflicts.
//!
//! These operations live in the shared application API so the Qt shell (via `latent-capi`)
//! and `latent-syncd` use the same code paths. The sync endpoint (`serve`) stays in
//! `latent-syncd`; everything that mutates or inspects share/pairing/conflict state goes
//! through [`Library`].

use std::path::{Path, PathBuf};
use std::time::Instant;

use latent_color::exposure::analyse_default;
use latent_core::error::{Error, Result};
use latent_core::{hash_bytes, hash_file, PhotoId};
use latent_render::{decode_to_working_space, DecodeOptions};
use latent_smartpreview::SourceInfo;
use latent_sync::channel::{fingerprint, unhex};
use latent_sync::protocol::{AssetRecord, ConflictInfo};
use latent_sync::server_store::{Device, NewAsset, PairingRequest};

pub use latent_sync::server_store::{Device as SyncDevice, PairingRequest as SyncPairingRequest};

use crate::editing;
use crate::{folder_of, Library};

/// What sharing one photo produced.
#[derive(Clone, Debug)]
pub struct ShareReport {
    /// Asset / photo id (hex).
    pub asset_id: String,
    /// File name.
    pub file_name: String,
    /// Smart-preview pixel size.
    pub preview: (u32, u32),
    /// Original pixel size.
    pub source: (u32, u32),
    /// Encoded `.lsp` size in bytes.
    pub bytes: u64,
    /// Decode time, milliseconds.
    pub decode_ms: u128,
    /// Encode time, milliseconds.
    pub encode_ms: u128,
    /// Scene-linear reference white used for the preview.
    pub reference_white: f32,
}

/// A shared (or previously shared) asset as shown in the Mac sync UI.
#[derive(Clone, Debug)]
pub struct SharedAssetSummary {
    /// Photo / asset id.
    pub asset_id: String,
    /// Whether the asset is currently offered to paired devices.
    pub shared: bool,
    /// Original file name.
    pub file_name: String,
    /// Current edit revision.
    pub revision: i64,
    /// Preview width.
    pub preview_width: u32,
    /// Preview height.
    pub preview_height: u32,
    /// Preview payload size in bytes.
    pub preview_size: u64,
}

/// An open (or resolved) same-field conflict for Mac administration.
#[derive(Clone, Debug)]
pub struct SyncConflictSummary {
    /// Server-assigned conflict id.
    pub conflict_id: i64,
    /// Asset id.
    pub asset_id: String,
    /// File name when known.
    pub file_name: String,
    /// Field wire name (`exposure`, `crop`, …).
    pub field: String,
    /// Value the Mac currently keeps, as JSON.
    pub server_value: String,
    /// Value that arrived from the device, as JSON.
    pub incoming_value: String,
    /// Who last set the Mac value (`desktop` or a device id).
    pub server_origin: String,
    /// `"open"` or `"resolved"`.
    pub state: String,
    /// Field revision on the Mac.
    pub server_revision: i64,
}

fn sync_parent(edit_store_path: &Path) -> PathBuf {
    edit_store_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf()
}

impl Library {
    /// Directory that holds generated `.lsp` smart previews for shared assets.
    pub fn sync_previews_dir(&self) -> PathBuf {
        sync_parent(&self.edit_store_path).join("previews")
    }

    /// Build a smart preview for one catalog photo and mark it shared.
    pub fn share_photo(&mut self, photo_id: &PhotoId, long_edge: u32) -> Result<ShareReport> {
        let record = self
            .catalog
            .photo(photo_id)?
            .ok_or_else(|| Error::NotFound(format!("no photo with id {photo_id}")))?;
        let id = photo_id.to_hex();
        let long_edge = if long_edge == 0 {
            latent_smartpreview::DEFAULT_LONG_EDGE
        } else {
            long_edge
        };

        let t = Instant::now();
        let working =
            decode_to_working_space(&record.file_path, &DecodeOptions::full_quality())?;
        let decode_ms = t.elapsed().as_millis();
        let stats = analyse_default(&working.image);
        let content_hash = hash_file(&record.file_path)?;
        let m = &working.metadata;
        let info = SourceInfo {
            asset_id: id.clone(),
            reference_white: stats.reference_white,
            source_content_hash: content_hash.to_string(),
            source_file_name: record.file_name.clone(),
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
            as_shot_kelvin: working.as_shot_kelvin(),
            ..Default::default()
        };

        let t = Instant::now();
        let (w, h) = (working.image.width(), working.image.height());
        let bytes = latent_smartpreview::encode(working.image.data(), w, h, long_edge, &info)
            .map_err(|e| Error::Catalog(format!("smart preview encode: {e}")))?;
        let encode_ms = t.elapsed().as_millis();
        let meta = latent_smartpreview::read_metadata(&bytes)
            .map_err(|e| Error::Catalog(format!("smart preview metadata: {e}")))?;

        let previews = self.sync_previews_dir();
        latent_sync::create_state_dir(&previews).map_err(|e| Error::Io {
            path: previews.clone(),
            detail: e.to_string(),
        })?;
        let out = previews.join(format!("{id}.lsp"));
        let tmp = out.with_extension("lsp.tmp");
        std::fs::write(&tmp, &bytes).map_err(|e| Error::Io {
            path: tmp.clone(),
            detail: e.to_string(),
        })?;
        std::fs::rename(&tmp, &out).map_err(|e| Error::Io {
            path: out.clone(),
            detail: e.to_string(),
        })?;

        let keywords = self.keywords(photo_id).unwrap_or_default();
        self.edit_store
            .share_asset(&NewAsset {
                asset_id: id.clone(),
                file_name: record.file_name.clone(),
                camera: record.metadata.camera(),
                capture_time_unix: record.metadata.timestamp_unix,
                preview_path: out,
                preview_hash: hash_bytes(&bytes).to_string(),
                preview_size: bytes.len() as u64,
                preview_width: meta.width,
                preview_height: meta.height,
                source_width: w,
                source_height: h,
                session_id: self.session_id().unwrap_or("").to_string(),
                session_name: self.session_name().unwrap_or("").to_string(),
                folder: self
                    .session()
                    .and_then(|s| folder_of(&s.paths.root, &record.file_path))
                    .map(|f| f.wire_name().to_string())
                    .unwrap_or_default(),
                rating: record.rating,
                color_label: record.color_label,
                pick_flag: record.pick_flag,
                keywords,
            })
            .map_err(editing::store_err)?;

        Ok(ShareReport {
            asset_id: id,
            file_name: record.file_name,
            preview: (meta.width, meta.height),
            source: (w, h),
            bytes: bytes.len() as u64,
            decode_ms,
            encode_ms,
            reference_white: stats.reference_white,
        })
    }

    /// Share every photo currently in the catalog.
    pub fn share_all(&mut self, long_edge: u32) -> Result<Vec<ShareReport>> {
        let photos = self.photos(crate::SortOrder::ImportOrderAsc)?;
        let mut out = Vec::with_capacity(photos.len());
        for p in photos {
            out.push(self.share_photo(&p.photo_id, long_edge)?);
        }
        Ok(out)
    }

    /// Stop offering a photo to paired devices. Edits and history are kept.
    pub fn unshare_photo(&mut self, photo_id: &PhotoId) -> Result<()> {
        self.edit_store
            .unshare_asset(&photo_id.to_hex())
            .map_err(editing::store_err)
    }

    /// Every asset row in the edit store (shared or previously shared).
    pub fn shared_assets(&self) -> Result<Vec<SharedAssetSummary>> {
        Ok(self
            .edit_store
            .assets()
            .map_err(editing::store_err)?
            .into_iter()
            .filter(|a| !a.preview_hash.is_empty() || a.shared)
            .map(summarise_asset)
            .collect())
    }

    /// Whether this photo is currently shared with paired devices.
    pub fn is_shared(&self, photo_id: &PhotoId) -> Result<bool> {
        Ok(self
            .edit_store
            .asset(&photo_id.to_hex())
            .map_err(editing::store_err)?
            .map(|a| a.shared)
            .unwrap_or(false))
    }

    /// Pending (unexpired) pairing requests waiting for Mac approval.
    pub fn pending_pairings(&self) -> Result<Vec<PairingRequest>> {
        self.edit_store.pending_pairings().map_err(editing::store_err)
    }

    /// Approve a pending request using the request id and six-digit code shown on the phone.
    pub fn approve_pairing(&mut self, request_id: i64, code: &str) -> Result<PairingRequest> {
        self.edit_store
            .approve(request_id, code)
            .map_err(editing::store_err)
    }

    /// Refuse a pending pairing request.
    pub fn deny_pairing(&mut self, request_id: i64) -> Result<()> {
        self.edit_store.deny(request_id).map_err(editing::store_err)
    }

    /// Authorised and revoked devices.
    pub fn sync_devices(&self) -> Result<Vec<Device>> {
        self.edit_store.devices().map_err(editing::store_err)
    }

    /// Revoke a device by id or unique id prefix. Takes effect on its next request.
    pub fn revoke_device(&mut self, device_prefix: &str) -> Result<Device> {
        self.edit_store
            .revoke(device_prefix)
            .map_err(editing::store_err)
    }

    /// Same-field conflicts preserved for Mac resolution.
    pub fn sync_conflicts(&self, open_only: bool) -> Result<Vec<SyncConflictSummary>> {
        let assets = self.edit_store.assets().map_err(editing::store_err)?;
        let conflicts = self
            .edit_store
            .all_conflicts(open_only)
            .map_err(editing::store_err)?;
        Ok(conflicts
            .into_iter()
            .map(|c| summarise_conflict(c, &assets))
            .collect())
    }

    /// Resolve an open conflict on the Mac: keep the current value, or take the device's.
    pub fn resolve_conflict(&mut self, conflict_id: i64, take_device: bool) -> Result<()> {
        self.edit_store
            .resolve_on_mac(conflict_id, take_device)
            .map_err(editing::store_err)
    }

    /// This Mac's sync key fingerprint (creates the identity on first use).
    pub fn sync_fingerprint(&self) -> Result<String> {
        let id = latent_sync::load_server_identity(&self.edit_store)
            .map_err(|e| Error::Catalog(e))?;
        Ok(id.fingerprint())
    }

    /// Fingerprint of a paired device's public key, for display.
    pub fn device_fingerprint(public_key_hex: &str) -> Option<String> {
        let pk = unhex(public_key_hex)?;
        Some(fingerprint(&pk))
    }
}

fn summarise_asset(a: AssetRecord) -> SharedAssetSummary {
    SharedAssetSummary {
        asset_id: a.asset_id,
        shared: a.shared,
        file_name: a.file_name,
        revision: a.revision,
        preview_width: a.preview_width,
        preview_height: a.preview_height,
        preview_size: a.preview_size,
    }
}

fn summarise_conflict(c: ConflictInfo, assets: &[AssetRecord]) -> SyncConflictSummary {
    let file_name = assets
        .iter()
        .find(|a| a.asset_id == c.asset_id)
        .map(|a| a.file_name.clone())
        .unwrap_or_default();
    SyncConflictSummary {
        conflict_id: c.conflict_id,
        asset_id: c.asset_id,
        file_name,
        field: c.field,
        server_value: c.server_value.to_string(),
        incoming_value: c.incoming_value.to_string(),
        server_origin: c.server_origin,
        state: c.state,
        server_revision: c.server_revision,
    }
}

/// Re-export for callers that need the default smart-preview long edge.
pub use latent_smartpreview::DEFAULT_LONG_EDGE;
