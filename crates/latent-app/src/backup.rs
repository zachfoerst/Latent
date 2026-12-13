//! Consistent catalog + edit-store backups, verification, retention pruning, crash
//! recovery, and transactional restore (spec §7 / backlog P2-11).
//!
//! ## What is backed up
//!
//! Each backup is a self-contained directory containing:
//! - `catalog.latent` — a consistent, WAL-free SQLite snapshot (`VACUUM INTO`) of the
//!   catalog (photos, ratings, labels, pick flags, keywords, collections, preferences,
//!   import log, migration history);
//! - `sync.sqlite` — a consistent, WAL-free SQLite snapshot (`VACUUM INTO`) of the shared
//!   edit store (every photo's `latent-edit/v1` adjustments, undo/redo timeline, paired
//!   devices, and conflicts);
//! - `manifest.json` — metadata and BLAKE3 checksums for both database snapshots.
//!
//! Disposable preview caches (`*.previews`) and original RAW files are deliberately
//! excluded (spec §7: "Back up irreplaceable masks/edits separately from disposable
//! caches").
//!
//! ## Crash safety & restore guarantees
//!
//! - Backups stage into `.latent-backup-tmp-*` and are only published via an atomic
//!   directory rename after both snapshots pass read-only SQLite integrity checks and
//!   BLAKE3 checksumming. A crash mid-backup never leaves a half-written backup visible.
//! - Restore refuses any backup that fails BLAKE3 or SQLite integrity verification,
//!   preserves the current live database in a `pre-restore` snapshot (or preserves corrupt
//!   live files when recovering from corruption), removes stale `-wal`/`-shm` sidecars
//!   before swapping staged files into place, and verifies the restored databases.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use latent_catalog::{Catalog, IntegrityReport, ENGINE_VERSION};
use latent_core::error::{Error, Result};
use latent_core::hash_file;
use latent_sync::server_store::{EditStoreIntegrity, ServerStore};
use serde::{Deserialize, Serialize};

use crate::importing::unix_to_utc_parts;
use crate::Library;

/// Manifest format version written into `manifest.json`.
pub const BACKUP_FORMAT_VERSION: u32 = 1;

const CATALOG_SNAPSHOT_NAME: &str = "catalog.latent";
const EDIT_STORE_SNAPSHOT_NAME: &str = "sync.sqlite";
const MANIFEST_NAME: &str = "manifest.json";
const TEMP_PREFIX: &str = ".latent-backup-tmp-";

static BACKUP_TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Preference keys used by [`BackupPolicy`].
pub mod policy_keys {
    /// Whether automatic backups are enabled (`"true"` / `"false"`).
    pub const AUTO_BACKUP_ENABLED: &str = "backup_auto_enabled";
    /// Minimum hours between automatic backups.
    pub const AUTO_BACKUP_INTERVAL_HOURS: &str = "backup_interval_hours";
    /// Maximum number of automatic backups to keep before pruning the oldest.
    pub const BACKUP_RETENTION_COUNT: &str = "backup_retention_count";
    /// Optional custom directory for backups; empty means `<catalog dir>/backups`.
    pub const BACKUP_CUSTOM_DIR: &str = "backup_custom_dir";
}

/// Default backup directory alongside a catalog (`<catalog dir>/backups`).
pub fn default_backup_dir(catalog_path: &Path) -> PathBuf {
    catalog_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .join("backups")
}

/// Why a backup was created.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackupTrigger {
    /// Explicitly requested by the user (CLI or UI).
    Manual,
    /// Triggered automatically by [`BackupPolicy`].
    Auto,
    /// Created automatically as a safety net right before restoring another backup.
    PreRestore,
}

impl BackupTrigger {
    /// Stable storage key written into `manifest.json` and directory names.
    pub fn as_str(self) -> &'static str {
        match self {
            BackupTrigger::Manual => "manual",
            BackupTrigger::Auto => "auto",
            BackupTrigger::PreRestore => "pre-restore",
        }
    }

    /// Parse a stored trigger string.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "manual" => Some(BackupTrigger::Manual),
            "auto" => Some(BackupTrigger::Auto),
            "pre-restore" => Some(BackupTrigger::PreRestore),
            _ => None,
        }
    }
}

/// Automatic backup and retention settings persisted in the catalog preferences table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackupPolicy {
    /// Whether automatic backups run when due.
    pub auto_backup_enabled: bool,
    /// Minimum hours between automatic backups (1..=8760).
    pub interval_hours: u32,
    /// Maximum number of automatic backups retained before pruning oldest (1..=500).
    /// Manual and pre-restore backups are never auto-pruned.
    pub retention_count: u32,
    /// Optional custom backup root directory; `None` uses [`default_backup_dir`].
    pub custom_dir: Option<PathBuf>,
}

impl Default for BackupPolicy {
    fn default() -> Self {
        BackupPolicy {
            auto_backup_enabled: true,
            interval_hours: 24,
            retention_count: 10,
            custom_dir: None,
        }
    }
}

impl BackupPolicy {
    /// Load policy from catalog preferences, falling back to safe defaults.
    pub fn load(library: &Library) -> Result<Self> {
        let mut p = BackupPolicy::default();
        let get = |k: &str| -> Result<Option<String>> { library.catalog().preference(k) };
        if let Some(v) = get(policy_keys::AUTO_BACKUP_ENABLED)? {
            p.auto_backup_enabled = v == "true" || v == "1";
        }
        if let Some(v) = get(policy_keys::AUTO_BACKUP_INTERVAL_HOURS)? {
            if let Ok(n) = v.parse::<u32>() {
                p.interval_hours = n.clamp(1, 8760);
            }
        }
        if let Some(v) = get(policy_keys::BACKUP_RETENTION_COUNT)? {
            if let Ok(n) = v.parse::<u32>() {
                p.retention_count = n.clamp(1, 500);
            }
        }
        if let Some(v) = get(policy_keys::BACKUP_CUSTOM_DIR)? {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                p.custom_dir = Some(PathBuf::from(trimmed));
            }
        }
        Ok(p)
    }

    /// Persist policy into catalog preferences.
    pub fn store(&self, library: &mut Library) -> Result<()> {
        let interval = self.interval_hours.clamp(1, 8760);
        let retention = self.retention_count.clamp(1, 500);
        let cat = library.catalog_mut_for_test();
        cat.set_preference(
            policy_keys::AUTO_BACKUP_ENABLED,
            if self.auto_backup_enabled { "true" } else { "false" },
        )?;
        cat.set_preference(policy_keys::AUTO_BACKUP_INTERVAL_HOURS, &interval.to_string())?;
        cat.set_preference(policy_keys::BACKUP_RETENTION_COUNT, &retention.to_string())?;
        cat.set_preference(
            policy_keys::BACKUP_CUSTOM_DIR,
            &self
                .custom_dir
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
        )?;
        Ok(())
    }
}

/// Machine-readable manifest stored in `<backup_dir>/manifest.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupManifest {
    /// Format version (`1`).
    pub format_version: u32,
    /// Unique backup identifier (matches directory name).
    pub backup_id: String,
    /// Creation time in Unix seconds (UTC).
    pub created_at_unix: i64,
    /// `"manual"`, `"auto"`, or `"pre-restore"`.
    pub trigger: String,
    /// Engine version that created the backup.
    pub engine_version: String,
    /// Catalog schema version recorded in the snapshot.
    pub schema_version: i64,
    /// Number of photos in the backed-up catalog.
    pub photo_count: usize,
    /// Number of tracked edit-store assets.
    pub edit_asset_count: usize,
    /// Number of edit-store history revisions.
    pub edit_revision_count: usize,
    /// Filename of the catalog snapshot inside the backup directory.
    pub catalog_file: String,
    /// Size of the catalog snapshot in bytes.
    pub catalog_bytes: u64,
    /// BLAKE3 checksum of the catalog snapshot.
    pub catalog_blake3: String,
    /// Filename of the edit-store snapshot inside the backup directory.
    pub edit_store_file: String,
    /// Size of the edit-store snapshot in bytes.
    pub edit_store_bytes: u64,
    /// BLAKE3 checksum of the edit-store snapshot.
    pub edit_store_blake3: String,
    /// Always `true`: preview caches are disposable and excluded.
    pub disposable_caches_excluded: bool,
}

/// One discovered backup on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackupRecord {
    /// Full path to the backup directory.
    pub path: PathBuf,
    /// Parsed manifest.
    pub manifest: BackupManifest,
}

impl BackupRecord {
    /// Combined size of the catalog and edit-store snapshots in bytes.
    pub fn total_bytes(&self) -> u64 {
        self.manifest.catalog_bytes + self.manifest.edit_store_bytes
    }
}

/// Combined health report for both SQLite databases in a [`Library`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HealthReport {
    /// Catalog database (`*.latent`) integrity report.
    pub catalog: IntegrityReport,
    /// Edit store (`sync.sqlite`) integrity report.
    pub edit_store: EditStoreIntegrity,
}

impl HealthReport {
    /// True only when BOTH the catalog and edit store are completely healthy.
    pub fn is_healthy(&self) -> bool {
        self.catalog.is_healthy() && self.edit_store.is_healthy()
    }

    /// Multi-line summary for CLI, diagnostics, and UI.
    pub fn summary(&self) -> String {
        format!(
            "catalog: {}\nedit store: {}",
            self.catalog.summary(),
            self.edit_store.summary()
        )
    }
}

/// Result of [`verify_backup`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackupVerification {
    /// Path that was verified.
    pub backup_path: PathBuf,
    /// Parsed manifest, if readable.
    pub manifest: Option<BackupManifest>,
    /// Catalog snapshot SQLite integrity result, if readable.
    pub catalog_integrity: Option<IntegrityReport>,
    /// Edit-store snapshot SQLite integrity result, if readable.
    pub edit_store_integrity: Option<EditStoreIntegrity>,
    /// Any checksum, manifest, or SQLite integrity problems discovered.
    pub issues: Vec<String>,
}

impl BackupVerification {
    /// True when the manifest, both BLAKE3 checksums, and both SQLite integrity checks passed.
    pub fn is_healthy(&self) -> bool {
        self.issues.is_empty()
            && self.manifest.is_some()
            && self
                .catalog_integrity
                .as_ref()
                .is_some_and(IntegrityReport::is_healthy)
            && self
                .edit_store_integrity
                .as_ref()
                .is_some_and(EditStoreIntegrity::is_healthy)
    }

    /// Human-readable summary of the verification outcome.
    pub fn summary(&self) -> String {
        if self.is_healthy() {
            let m = self.manifest.as_ref().expect("healthy implies manifest");
            format!(
                "backup {} is HEALTHY (schema v{}, {} photo(s), {} edit revision(s), \
                 {} bytes; BLAKE3 + SQLite + migration checksums verified)",
                m.backup_id,
                m.schema_version,
                m.photo_count,
                m.edit_revision_count,
                m.catalog_bytes + m.edit_store_bytes,
            )
        } else {
            format!(
                "backup {} FAILED verification ({} issue(s)): {}",
                self.backup_path.display(),
                self.issues.len(),
                self.issues.join("; ")
            )
        }
    }
}

/// Result of [`restore_backup`].
#[derive(Clone, Debug)]
pub struct RestoreReport {
    /// Backup directory that was restored.
    pub backup_path: PathBuf,
    /// Restored catalog path.
    pub restored_catalog: PathBuf,
    /// Restored edit-store path.
    pub restored_edit_store: PathBuf,
    /// Path where the previous live databases were preserved before overwriting, if any.
    pub pre_restore_backup: Option<PathBuf>,
    /// Pre-restore verification of the backup.
    pub verification: BackupVerification,
    /// Post-restore integrity verification of the live files.
    pub restored_health: HealthReport,
    /// Number of stale `-wal` / `-shm` sidecar files removed during restore.
    pub cleared_wal_files: usize,
}

impl RestoreReport {
    /// Human-readable one-line summary.
    pub fn summary(&self) -> String {
        let safety = self
            .pre_restore_backup
            .as_ref()
            .map(|p| format!("; previous state preserved at {}", p.display()))
            .unwrap_or_default();
        format!(
            "restored {} photo(s) and {} edit revision(s) from {}{safety}",
            self.restored_health.catalog.photo_count,
            self.restored_health.edit_store.history_count,
            self.backup_path.display(),
        )
    }
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn format_backup_timestamp(unix_secs: i64) -> String {
    let (y, m, d, h, min, s) = unix_to_utc_parts(unix_secs);
    format!("{y:04}{m:02}{d:02}-{h:02}{min:02}{s:02}Z")
}

/// Remove any leftover `.latent-backup-tmp-*` staging directories left behind by a crashed
/// backup run. Returns the number of incomplete staging directories removed.
pub fn cleanup_incomplete_backups(backup_root: &Path) -> Result<usize> {
    if !backup_root.is_dir() {
        return Ok(0);
    }
    let mut removed = 0;
    for entry in fs::read_dir(backup_root).map_err(|e| Error::io(backup_root, e))? {
        let entry = entry.map_err(|e| Error::io(backup_root, e))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(TEMP_PREFIX) {
            let p = entry.path();
            if p.is_dir() {
                let _ = fs::remove_dir_all(&p);
                removed += 1;
            }
        }
    }
    Ok(removed)
}

/// List all completed backups under `backup_root`, newest first.
///
/// Staging directories (`.latent-backup-tmp-*`) and unrelated entries without a readable
/// `manifest.json` are skipped cleanly.
pub fn list_backups(backup_root: &Path) -> Result<Vec<BackupRecord>> {
    if !backup_root.is_dir() {
        return Ok(Vec::new());
    }
    let mut records = Vec::new();
    for entry in fs::read_dir(backup_root).map_err(|e| Error::io(backup_root, e))? {
        let entry = entry.map_err(|e| Error::io(backup_root, e))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(TEMP_PREFIX) || name.starts_with('.') {
            continue;
        }
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let manifest_path = dir.join(MANIFEST_NAME);
        if !manifest_path.is_file() {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&manifest_path) else {
            continue;
        };
        let Ok(manifest) = serde_json::from_str::<BackupManifest>(&raw) else {
            continue;
        };
        records.push(BackupRecord {
            path: dir,
            manifest,
        });
    }
    records.sort_by(|a, b| {
        b.manifest
            .created_at_unix
            .cmp(&a.manifest.created_at_unix)
            .then_with(|| b.manifest.backup_id.cmp(&a.manifest.backup_id))
    });
    Ok(records)
}

/// Prune the oldest automatic backups beyond `keep`, never deleting manual or pre-restore
/// backups. Returns the paths removed.
pub fn prune_auto_backups(backup_root: &Path, keep: usize) -> Result<Vec<PathBuf>> {
    let keep = keep.max(1);
    let all = list_backups(backup_root)?;
    let autos: Vec<BackupRecord> = all
        .into_iter()
        .filter(|r| r.manifest.trigger == BackupTrigger::Auto.as_str())
        .collect();
    if autos.len() <= keep {
        return Ok(Vec::new());
    }
    let mut removed = Vec::new();
    for old in &autos[keep..] {
        if fs::remove_dir_all(&old.path).is_ok() {
            removed.push(old.path.clone());
        }
    }
    Ok(removed)
}

/// Thoroughly verify a backup directory:
/// 1. `manifest.json` exists and parses with a supported `format_version`;
/// 2. `catalog.latent` and `sync.sqlite` match their recorded byte sizes and BLAKE3 hashes;
/// 3. Both snapshots pass read-only SQLite `PRAGMA integrity_check`, `PRAGMA foreign_key_check`,
///    and (for the catalog) schema migration checksum verification.
pub fn verify_backup(backup_path: &Path) -> Result<BackupVerification> {
    let mut out = BackupVerification {
        backup_path: backup_path.to_path_buf(),
        manifest: None,
        catalog_integrity: None,
        edit_store_integrity: None,
        issues: Vec::new(),
    };

    if !backup_path.is_dir() {
        out.issues
            .push(format!("backup directory {} does not exist", backup_path.display()));
        return Ok(out);
    }

    let manifest_path = backup_path.join(MANIFEST_NAME);
    let manifest_text = match fs::read_to_string(&manifest_path) {
        Ok(s) => s,
        Err(e) => {
            out.issues
                .push(format!("cannot read {}: {e}", manifest_path.display()));
            return Ok(out);
        }
    };
    let manifest: BackupManifest = match serde_json::from_str(&manifest_text) {
        Ok(m) => m,
        Err(e) => {
            out.issues.push(format!("malformed manifest.json: {e}"));
            return Ok(out);
        }
    };
    if manifest.format_version != BACKUP_FORMAT_VERSION {
        out.issues.push(format!(
            "unsupported backup format version {} (expected {BACKUP_FORMAT_VERSION})",
            manifest.format_version
        ));
    }

    // Verify catalog snapshot size, BLAKE3, and SQLite + migration integrity.
    let cat_path = backup_path.join(&manifest.catalog_file);
    match fs::metadata(&cat_path) {
        Ok(meta) => {
            if meta.len() != manifest.catalog_bytes {
                out.issues.push(format!(
                    "catalog size mismatch: expected {} bytes, found {}",
                    manifest.catalog_bytes,
                    meta.len()
                ));
            }
            match hash_file(&cat_path) {
                Ok(h) if h.as_hex() != manifest.catalog_blake3 => {
                    out.issues.push(format!(
                        "catalog BLAKE3 mismatch: expected {}, found {}",
                        manifest.catalog_blake3,
                        h.as_hex()
                    ));
                }
                Err(e) => out.issues.push(format!("cannot hash catalog snapshot: {e}")),
                Ok(_) => {}
            }
            match Catalog::verify_file_integrity(&cat_path) {
                Ok(rep) => {
                    if !rep.is_healthy() {
                        out.issues.push(format!("catalog integrity failed: {}", rep.summary()));
                    }
                    out.catalog_integrity = Some(rep);
                }
                Err(e) => out
                    .issues
                    .push(format!("catalog snapshot failed SQLite check: {e}")),
            }
        }
        Err(e) => out.issues.push(format!(
            "missing catalog snapshot {}: {e}",
            cat_path.display()
        )),
    }

    // Verify edit-store snapshot size, BLAKE3, and SQLite integrity.
    let edit_path = backup_path.join(&manifest.edit_store_file);
    match fs::metadata(&edit_path) {
        Ok(meta) => {
            if meta.len() != manifest.edit_store_bytes {
                out.issues.push(format!(
                    "edit store size mismatch: expected {} bytes, found {}",
                    manifest.edit_store_bytes,
                    meta.len()
                ));
            }
            match hash_file(&edit_path) {
                Ok(h) if h.as_hex() != manifest.edit_store_blake3 => {
                    out.issues.push(format!(
                        "edit store BLAKE3 mismatch: expected {}, found {}",
                        manifest.edit_store_blake3,
                        h.as_hex()
                    ));
                }
                Err(e) => out
                    .issues
                    .push(format!("cannot hash edit store snapshot: {e}")),
                Ok(_) => {}
            }
            match ServerStore::verify_file_integrity(&edit_path) {
                Ok(rep) => {
                    if !rep.is_healthy() {
                        out.issues
                            .push(format!("edit store integrity failed: {}", rep.summary()));
                    }
                    out.edit_store_integrity = Some(rep);
                }
                Err(e) => out
                    .issues
                    .push(format!("edit store snapshot failed SQLite check: {e}")),
            }
        }
        Err(e) => out.issues.push(format!(
            "missing edit store snapshot {}: {e}",
            edit_path.display()
        )),
    }

    out.manifest = Some(manifest);
    Ok(out)
}

/// Restore a verified backup over `catalog_path` and `edit_store_path`.
///
/// The caller must close any open [`Library`] handle pointing at `catalog_path` /
/// `edit_store_path` before calling `restore_backup`.
///
/// Safety sequence:
/// 1. Verify the backup completely (`verify_backup`); refuse immediately if unhealthy.
/// 2. Preserve the current live databases as a `pre-restore` backup (or copy raw files into
///    a `pre-restore-corrupt` folder if the live database is too damaged to open).
/// 3. Copy the verified backup snapshots to sibling temp files, re-verify their BLAKE3
///    hashes on disk, and `sync_all`.
/// 4. Remove any stale `-wal` and `-shm` sidecar files so SQLite cannot replay old WAL
///    frames onto the restored database.
/// 5. Atomically rename the verified temp files into place and re-verify the live files.
pub fn restore_backup(
    backup_path: &Path,
    catalog_path: &Path,
    edit_store_path: &Path,
    asset_dir: &Path,
) -> Result<RestoreReport> {
    // 1. Verify backup completely before touching anything live.
    let verification = verify_backup(backup_path)?;
    if !verification.is_healthy() {
        return Err(Error::Catalog(format!(
            "refusing to restore unhealthy backup: {}",
            verification.summary()
        )));
    }
    let manifest = verification
        .manifest
        .clone()
        .expect("healthy verification carries manifest");

    // 2. Preserve existing live state as a safety net.
    let pre_restore_backup = preserve_live_before_restore(catalog_path, edit_store_path, asset_dir)?;

    // Ensure target parent directories exist.
    for target in [catalog_path, edit_store_path] {
        if let Some(parent) = target.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|e| Error::io(parent, e))?;
            }
        }
    }

    // 3. Copy verified snapshots to sibling temp files and verify BLAKE3 on destination disk.
    let src_cat = backup_path.join(&manifest.catalog_file);
    let src_edit = backup_path.join(&manifest.edit_store_file);

    let staged_cat = stage_verified_copy(&src_cat, catalog_path, &manifest.catalog_blake3)?;
    let staged_edit = match stage_verified_copy(&src_edit, edit_store_path, &manifest.edit_store_blake3) {
        Ok(p) => p,
        Err(e) => {
            let _ = fs::remove_file(&staged_cat);
            return Err(e);
        }
    };

    // 4. Clear stale WAL/SHM sidecars so SQLite never replays obsolete WAL frames over the
    // restored snapshots.
    let mut cleared_wal_files = 0;
    cleared_wal_files += remove_sqlite_sidecars(catalog_path);
    cleared_wal_files += remove_sqlite_sidecars(edit_store_path);

    // 5. Atomically swap the staged snapshots into place.
    if let Err(e) = fs::rename(&staged_cat, catalog_path) {
        let _ = fs::remove_file(&staged_cat);
        let _ = fs::remove_file(&staged_edit);
        return Err(Error::io(catalog_path, format!("failed to install restored catalog: {e}")));
    }
    if let Err(e) = fs::rename(&staged_edit, edit_store_path) {
        let _ = fs::remove_file(&staged_edit);
        return Err(Error::io(
            edit_store_path,
            format!("failed to install restored edit store: {e}"),
        ));
    }

    // 6. Verify restored live databases.
    let cat_health = Catalog::verify_file_integrity(catalog_path)?;
    let edit_health = ServerStore::verify_file_integrity(edit_store_path)
        .map_err(crate::editing::store_err)?;
    let restored_health = HealthReport {
        catalog: cat_health,
        edit_store: edit_health,
    };
    if !restored_health.is_healthy() {
        return Err(Error::Catalog(format!(
            "restored databases failed post-restore verification: {}",
            restored_health.summary()
        )));
    }

    Ok(RestoreReport {
        backup_path: backup_path.to_path_buf(),
        restored_catalog: catalog_path.to_path_buf(),
        restored_edit_store: edit_store_path.to_path_buf(),
        pre_restore_backup,
        verification,
        restored_health,
        cleared_wal_files,
    })
}

fn preserve_live_before_restore(
    catalog_path: &Path,
    edit_store_path: &Path,
    asset_dir: &Path,
) -> Result<Option<PathBuf>> {
    if !catalog_path.is_file() && !edit_store_path.is_file() {
        return Ok(None);
    }
    let backup_root = default_backup_dir(catalog_path);
    fs::create_dir_all(&backup_root).map_err(|e| Error::io(&backup_root, e))?;

    // Only open the live databases read-write for a clean PreRestore snapshot if BOTH
    // pass a read-only SQLite check first; otherwise preserve the untouched corrupt files
    // and WAL/SHM sidecars verbatim before touching anything.
    let live_looks_healthy = catalog_path.is_file()
        && Catalog::verify_file_integrity(catalog_path)
            .map(|r| r.is_healthy())
            .unwrap_or(false)
        && (!edit_store_path.is_file()
            || ServerStore::verify_file_integrity(edit_store_path)
                .map(|r| r.is_healthy())
                .unwrap_or(false));

    if live_looks_healthy {
        if let Ok(lib) =
            Library::open_with_edit_store(catalog_path, asset_dir, None, edit_store_path)
        {
            if let Ok(rec) = lib.create_backup(Some(&backup_root), BackupTrigger::PreRestore) {
                return Ok(Some(rec.path));
            }
        }
    }

    // Live catalog is corrupted or unreadable: preserve the raw files (including WAL/SHM)
    // in a dedicated recovery folder before overwriting them.
    let ts = format_backup_timestamp(now_unix());
    let seq = BACKUP_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let preserve_dir = backup_root.join(format!("{ts}-pre-restore-corrupt-{seq}"));
    fs::create_dir_all(&preserve_dir).map_err(|e| Error::io(&preserve_dir, e))?;
    for (src, base) in [
        (catalog_path, CATALOG_SNAPSHOT_NAME),
        (edit_store_path, EDIT_STORE_SNAPSHOT_NAME),
    ] {
        if src.is_file() {
            let _ = fs::copy(src, preserve_dir.join(base));
        }
        for suffix in ["-wal", "-shm"] {
            let sidecar = append_suffix(src, suffix);
            if sidecar.is_file() {
                let _ = fs::copy(&sidecar, preserve_dir.join(format!("{base}{suffix}")));
            }
        }
    }
    Ok(Some(preserve_dir))
}

fn stage_verified_copy(src: &Path, target: &Path, expected_blake3: &str) -> Result<PathBuf> {
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "db".to_string());
    let seq = BACKUP_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".latent-restore-tmp-{}-{seq}-{name}", std::process::id()));

    let bytes = fs::read(src).map_err(|e| Error::io(src, e))?;
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(|e| Error::io(&tmp, e))?;
    f.write_all(&bytes).map_err(|e| Error::io(&tmp, e))?;
    f.sync_all().map_err(|e| Error::io(&tmp, e))?;
    drop(f);

    let actual = hash_file(&tmp)?;
    if actual.as_hex() != expected_blake3 {
        let _ = fs::remove_file(&tmp);
        return Err(Error::Io {
            path: tmp,
            detail: format!(
                "staged restore checksum mismatch: expected {expected_blake3}, got {}",
                actual.as_hex()
            ),
        });
    }
    Ok(tmp)
}

fn append_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

fn remove_sqlite_sidecars(db_path: &Path) -> usize {
    let mut count = 0;
    for suffix in ["-wal", "-shm"] {
        let p = append_suffix(db_path, suffix);
        if p.exists() && fs::remove_file(&p).is_ok() {
            count += 1;
        }
    }
    count
}

fn allocate_final_backup_dir(backup_root: &Path, ts: &str, trigger: BackupTrigger) -> PathBuf {
    let base = format!("{ts}-{}", trigger.as_str());
    let first = backup_root.join(&base);
    if !first.exists() {
        return first;
    }
    for n in 1u32..=9999 {
        let cand = backup_root.join(format!("{base}-{n}"));
        if !cand.exists() {
            return cand;
        }
    }
    backup_root.join(format!("{base}-{}", BACKUP_TEMP_SEQ.fetch_add(1, Ordering::Relaxed)))
}

impl Library {
    /// Run integrity checks across both the catalog and the edit store (`sync.sqlite`).
    pub fn check_health(&self) -> Result<HealthReport> {
        let catalog = self.catalog.integrity_check()?;
        let edit_store = self
            .edit_store
            .integrity_check()
            .map_err(crate::editing::store_err)?;
        Ok(HealthReport {
            catalog,
            edit_store,
        })
    }

    /// Current automatic backup and retention policy.
    pub fn backup_policy(&self) -> Result<BackupPolicy> {
        BackupPolicy::load(self)
    }

    /// Persist automatic backup and retention policy.
    pub fn set_backup_policy(&mut self, policy: &BackupPolicy) -> Result<()> {
        policy.store(self)
    }

    /// Resolved backup directory for this library (policy custom dir or `<catalog dir>/backups`).
    pub fn backup_dir(&self) -> Result<PathBuf> {
        let policy = self.backup_policy()?;
        if let Some(custom) = policy.custom_dir {
            return Ok(custom);
        }
        let cat_path = self
            .catalog
            .path()
            .ok_or_else(|| Error::InvalidArgument("in-memory catalog has no default backup directory".into()))?;
        Ok(default_backup_dir(cat_path))
    }

    /// List completed backups for this library, newest first.
    pub fn list_backups(&self, dest_root: Option<&Path>) -> Result<Vec<BackupRecord>> {
        let root = match dest_root {
            Some(p) => p.to_path_buf(),
            None => self.backup_dir()?,
        };
        list_backups(&root)
    }

    /// Create a consistent, verified backup of the catalog and edit store (excluding
    /// disposable preview caches and original RAW files).
    pub fn create_backup(
        &self,
        dest_root: Option<&Path>,
        trigger: BackupTrigger,
    ) -> Result<BackupRecord> {
        let health = self.check_health()?;
        if !health.is_healthy() {
            return Err(Error::Catalog(format!(
                "refusing to back up an unhealthy library: {}",
                health.summary()
            )));
        }

        let root = match dest_root {
            Some(p) => p.to_path_buf(),
            None => self.backup_dir()?,
        };
        fs::create_dir_all(&root).map_err(|e| Error::io(&root, e))?;

        let seq = BACKUP_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let staging = root.join(format!("{TEMP_PREFIX}{}-{seq}", std::process::id()));
        fs::create_dir_all(&staging).map_err(|e| Error::io(&staging, e))?;

        let result = (|| -> Result<BackupRecord> {
            let cat_dest = staging.join(CATALOG_SNAPSHOT_NAME);
            let edit_dest = staging.join(EDIT_STORE_SNAPSHOT_NAME);

            // Consistent WAL-free snapshots via SQLite `VACUUM INTO`.
            self.catalog.snapshot_to(&cat_dest)?;
            self.edit_store
                .snapshot_to(&edit_dest)
                .map_err(crate::editing::store_err)?;

            // Verify both snapshots read-only before publishing.
            let cat_check = Catalog::verify_file_integrity(&cat_dest)?;
            if !cat_check.is_healthy() {
                return Err(Error::Catalog(format!(
                    "catalog backup snapshot failed verification: {}",
                    cat_check.summary()
                )));
            }
            let edit_check = ServerStore::verify_file_integrity(&edit_dest)
                .map_err(crate::editing::store_err)?;
            if !edit_check.is_healthy() {
                return Err(Error::Catalog(format!(
                    "edit store backup snapshot failed verification: {}",
                    edit_check.summary()
                )));
            }

            let catalog_bytes = fs::metadata(&cat_dest)
                .map_err(|e| Error::io(&cat_dest, e))?
                .len();
            let catalog_blake3 = hash_file(&cat_dest)?.as_hex().to_string();
            let edit_store_bytes = fs::metadata(&edit_dest)
                .map_err(|e| Error::io(&edit_dest, e))?
                .len();
            let edit_store_blake3 = hash_file(&edit_dest)?.as_hex().to_string();

            let created_at_unix = now_unix();
            let ts = format_backup_timestamp(created_at_unix);
            let final_dir = allocate_final_backup_dir(&root, &ts, trigger);
            let backup_id = final_dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| format!("{ts}-{}", trigger.as_str()));

            let manifest = BackupManifest {
                format_version: BACKUP_FORMAT_VERSION,
                backup_id,
                created_at_unix,
                trigger: trigger.as_str().to_string(),
                engine_version: ENGINE_VERSION.to_string(),
                schema_version: cat_check.schema_version,
                photo_count: cat_check.photo_count,
                edit_asset_count: edit_check.asset_count,
                edit_revision_count: edit_check.history_count,
                catalog_file: CATALOG_SNAPSHOT_NAME.to_string(),
                catalog_bytes,
                catalog_blake3,
                edit_store_file: EDIT_STORE_SNAPSHOT_NAME.to_string(),
                edit_store_bytes,
                edit_store_blake3,
                disposable_caches_excluded: true,
            };

            let manifest_json = serde_json::to_string_pretty(&manifest)
                .map_err(|e| Error::Catalog(format!("serialize backup manifest: {e}")))?;
            let manifest_path = staging.join(MANIFEST_NAME);
            let mut mf = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&manifest_path)
                .map_err(|e| Error::io(&manifest_path, e))?;
            mf.write_all(manifest_json.as_bytes())
                .map_err(|e| Error::io(&manifest_path, e))?;
            mf.sync_all().map_err(|e| Error::io(&manifest_path, e))?;
            drop(mf);

            // Atomically publish the completed, verified backup directory.
            fs::rename(&staging, &final_dir).map_err(|e| Error::io(&final_dir, e))?;

            Ok(BackupRecord {
                path: final_dir,
                manifest,
            })
        })();

        if result.is_err() {
            let _ = fs::remove_dir_all(&staging);
        }
        result
    }

    /// Run an automatic backup if enabled and due under [`BackupPolicy`], cleaning up any
    /// incomplete staging directories from prior crashes and pruning oldest automatic
    /// backups beyond the retention limit.
    ///
    /// Returns `Ok(Some(record))` when a backup was created, or `Ok(None)` when disabled,
    /// the catalog is empty, or a recent backup already exists within the configured
    /// interval.
    pub fn maybe_run_auto_backup(&mut self) -> Result<Option<BackupRecord>> {
        let policy = self.backup_policy()?;
        if !policy.auto_backup_enabled {
            return Ok(None);
        }
        if self.photo_count()? == 0 {
            return Ok(None);
        }
        let root = self.backup_dir()?;
        let _ = cleanup_incomplete_backups(&root);

        let existing = list_backups(&root)?;
        let now = now_unix();
        let interval_secs = i64::from(policy.interval_hours.clamp(1, 8760)) * 3600;
        if let Some(newest) = existing.first() {
            if now.saturating_sub(newest.manifest.created_at_unix) < interval_secs {
                return Ok(None);
            }
        }

        let created = self.create_backup(Some(&root), BackupTrigger::Auto)?;
        let _ = prune_auto_backups(&root, policy.retention_count as usize);
        Ok(Some(created))
    }
}
