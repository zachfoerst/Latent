//! The SQLite catalog: schema, migrations, transactional writes and queries.
//!
//! ## Boundaries
//!
//! This crate is the only place in Latent that talks to SQLite. The desktop shell, the CLI
//! and (later) mobile sync and the MCP server all go through `latent-app`, never through
//! here directly — spec section 3 is explicit that integrations must not write to the
//! database themselves.
//!
//! ## Durability
//!
//! Writes that must succeed or fail together run in one transaction: importing a photo and
//! recording the import-log entry are the same transaction, so a crash cannot leave a
//! photo with no history or a log entry with no photo. The database runs in WAL mode with
//! `synchronous = NORMAL`, which survives process crashes and is the standard trade-off
//! for a local desktop catalog. It is deliberately *not* `synchronous = OFF`: the catalog
//! holds the only record of edits, and losing it to a power cut is worse than a slightly
//! slower import.
//!
//! The catalog file must live on a local disk. Spec section 7 warns against a live SQLite
//! database on a network filesystem; Latent enforces that by refusing to open a catalog
//! whose path is on one, and by keeping *originals* — which may live on a NAS — as plain
//! file references that are never written.

#![deny(missing_docs)]
#![warn(clippy::all)]

pub mod schema;

use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::{params, Connection, OptionalExtension, Row, Transaction};

use latent_edit::EditParams;
use latent_core::error::{Error, Result};
use latent_core::meta::SourceMetadata;
use latent_core::{ContentHash, PhotoId};
use latent_meta::{DescriptiveMetadata, Exif, PhotoMetadata, XmpCulling};

pub use schema::{AppliedMigration, CURRENT_SCHEMA_VERSION};

/// Version of the SQLite library actually linked in.
///
/// Reported from SQLite itself rather than from a constant, so the diagnostics panel can
/// never claim a version that is not the one in use.
pub fn sqlite_version() -> String {
    rusqlite::version().to_string()
}

/// Engine identity recorded with every row Latent writes, so a decode can be reproduced
/// or invalidated after the engine changes (spec section 5: "Record deterministic
/// processing versions with edits").
pub const ENGINE_VERSION: &str = concat!("latent/", env!("CARGO_PKG_VERSION"), "+schema9");

/// How a file entered the catalog.
///
/// The column has carried these keys since schema v1 so that adding copy, move and
/// app-managed organisation is a data change rather than a schema migration.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ImportMode {
    /// Reference the file where it already is. The original is never modified, moved or
    /// renamed.
    #[default]
    AddInPlace,
    /// Copy the file (and its sidecars) to a destination folder — user-chosen path, NAS,
    /// or a Session `Capture/` folder — leaving the source outside untouched.
    Copy,
    /// Copy with full content-hash verification, catalog the destination, and delete the
    /// source only after verification and catalog commit succeed. Requires explicit user
    /// consent.
    Move,
    /// Copy into Latent's app-managed originals folder organised by date, project or a
    /// custom folder structure, leaving the source untouched.
    Managed,
}

impl ImportMode {
    /// Stable storage key. Changing any of these strings would orphan existing rows, so
    /// they are part of the schema contract.
    pub fn as_str(self) -> &'static str {
        match self {
            ImportMode::AddInPlace => "add-in-place",
            ImportMode::Copy => "copy",
            ImportMode::Move => "move",
            ImportMode::Managed => "managed",
        }
    }

    /// Parse a stored key.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "add-in-place" => Some(ImportMode::AddInPlace),
            "copy" => Some(ImportMode::Copy),
            "move" => Some(ImportMode::Move),
            "managed" => Some(ImportMode::Managed),
            _ => None,
        }
    }

    /// Short human-readable description for CLI output and UI labels.
    pub fn label(self) -> &'static str {
        match self {
            ImportMode::AddInPlace => "add in place",
            ImportMode::Copy => "copy to folder",
            ImportMode::Move => "move (verified copy, then delete source)",
            ImportMode::Managed => "app-managed library",
        }
    }
}

/// A creative LUT bound to one catalog photo.
#[derive(Clone, Debug, PartialEq)]
pub struct PhotoLut {
    /// Absolute path of the `.cube` or `.3dl` file.
    pub path: PathBuf,
    /// Blend intensity in `0..=1`.
    pub intensity: f32,
    /// LUT colour-space token (`srgb`, `ap1-display`, `ap1-scene`).
    pub color_space: String,
}

/// A named snapshot of a photo's edit parameters (and optional LUT) at a point in time.
#[derive(Clone, Debug, PartialEq)]
pub struct PhotoSnapshot {
    /// Stable snapshot id.
    pub snapshot_id: String,
    /// Photo this snapshot belongs to.
    pub photo_id: PhotoId,
    /// User-visible name.
    pub name: String,
    /// Creation time in Unix seconds.
    pub created_at_unix: i64,
    /// Serialised [`latent_edit::EditParams`] document.
    pub params_json: String,
    /// LUT assignment captured with the snapshot, if any.
    pub lut: Option<PhotoLut>,
}

/// Everything the catalog stores about one photograph.
#[derive(Clone, Debug, PartialEq)]
pub struct PhotoRecord {
    /// Stable id, derived from catalog + content hash + path.
    pub photo_id: PhotoId,
    /// BLAKE3 hash of the file's bytes at import time.
    pub content_hash: String,
    /// Absolute path of the original. Latent only ever reads it.
    pub file_path: PathBuf,
    /// File name, stored separately so the grid can sort and search without path parsing.
    pub file_name: String,
    /// Size in bytes at import time.
    pub file_size: u64,
    /// Modification time in Unix seconds at import time, if the filesystem reported one.
    pub file_mtime_unix: Option<i64>,
    /// How the file was imported.
    pub import_mode: ImportMode,
    /// When Latent imported it, in Unix seconds.
    pub imported_at_unix: i64,
    /// False when the file could not be found at the last availability check.
    pub online: bool,
    /// When availability was last checked, in Unix seconds.
    pub last_checked_unix: Option<i64>,
    /// Camera and EXIF facts.
    pub metadata: SourceMetadata,
    /// Extra RAW facts kept for diagnostics.
    pub data_maximum: u32,
    /// Number of RAW images in the container.
    pub raw_count: u32,
    /// True for Foveon sensors, which the phase-1 pipeline cannot process.
    pub is_foveon: bool,
    /// The decoder's camera -> XYZ matrix, as a diagnostic string.
    pub cam_xyz: String,
    /// Engine version that read the file.
    pub engine_version: String,
    /// Star rating: 0 (unrated) to 5.
    pub rating: u8,
    /// Color label: 0 (none), 1-5 (red/orange/yellow/green/blue).
    pub color_label: u8,
    /// Pick flag: -1 (reject), 0 (unflagged), 1 (pick).
    pub pick_flag: i8,
}

impl PhotoRecord {
    /// Absolute path, as a string, for display.
    pub fn path_text(&self) -> String {
        self.file_path.display().to_string()
    }
}

/// What an insert decided to do.
#[derive(Clone, Debug, PartialEq)]
pub enum ImportDecision {
    /// A new row was created.
    Inserted(PhotoId),
    /// A photo with identical bytes is already catalogued, possibly at another path.
    /// Nothing was written.
    DuplicateContent {
        /// Id of the existing row.
        photo_id: PhotoId,
        /// Path the existing row points at.
        existing_path: PathBuf,
    },
    /// This exact path is already catalogued. Nothing was written.
    DuplicatePath {
        /// Id of the existing row.
        photo_id: PhotoId,
    },
}

/// Input for inserting one photo.
#[derive(Clone, Debug)]
pub struct PhotoInput<'a> {
    /// Absolute path of the original.
    pub path: &'a Path,
    /// Size in bytes.
    pub file_size: u64,
    /// Modification time in Unix seconds.
    pub file_mtime_unix: Option<i64>,
    /// Import mode.
    pub import_mode: ImportMode,
    /// Content hash of the file's bytes.
    pub content_hash: &'a ContentHash,
    /// Camera and EXIF facts.
    pub metadata: &'a SourceMetadata,
    /// Extra RAW facts.
    pub data_maximum: u32,
    /// Number of RAW images in the container.
    pub raw_count: u32,
    /// True for Foveon sensors.
    pub is_foveon: bool,
    /// Decoder camera -> XYZ matrix, as a diagnostic string.
    pub cam_xyz: String,
    /// Engine version to record.
    pub engine_version: &'a str,
}

/// A stored preview's metadata. The payload lives in the catalog's asset directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviewRecord {
    /// Photo the preview belongs to.
    pub photo_id: PhotoId,
    /// Provenance, e.g. `"embedded-camera-preview"`. Never `"latent-render"` in phase 1,
    /// because renders are not cached yet.
    pub kind: String,
    /// Payload format, e.g. `"JPEG"`.
    pub format: String,
    /// Preview width.
    pub width: u32,
    /// Preview height.
    pub height: u32,
    /// Path relative to the catalog's asset directory.
    pub relative_path: String,
    /// Payload size in bytes.
    pub byte_size: u64,
    /// BLAKE3 of the payload.
    pub content_hash: String,
    /// When it was written, in Unix seconds.
    pub created_at_unix: i64,
    /// Last time the payload was read, in Unix seconds (LRU for disk-cache limits).
    pub accessed_at_unix: i64,
    /// Engine version that produced it.
    pub engine_version: String,
}

/// A phase-2 edit history found in the catalog, waiting to be imported into the edit
/// store (see [`Catalog::legacy_edit_histories`]).
#[derive(Clone, Debug, PartialEq)]
pub struct LegacyEditHistory {
    /// The photo.
    pub photo_id: PhotoId,
    /// Every committed state, oldest first.
    pub states: Vec<EditParams>,
    /// How many of `states` were applied (0 = an undo back to identity).
    pub cursor: usize,
}

/// Size of the disposable preview cache.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheStats {
    /// Preview rows in the catalog.
    pub rows: usize,
    /// Payload files present in the asset directory.
    pub files: usize,
    /// Total payload bytes.
    pub bytes: u64,
}

impl CacheStats {
    /// One-line description for the diagnostics panel.
    pub fn summary(&self) -> String {
        format!(
            "{} preview row(s), {} file(s), {:.1} MB",
            self.rows,
            self.files,
            self.bytes as f64 / 1e6
        )
    }
}

/// One recorded import attempt, including failures.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportLogEntry {
    /// Path that was attempted.
    pub file_path: PathBuf,
    /// `"imported"`, `"duplicate"` or `"failed"`.
    pub outcome: String,
    /// Photo id, when one exists.
    pub photo_id: Option<String>,
    /// Why it failed or was skipped.
    pub reason: String,
    /// When, in Unix seconds.
    pub imported_at_unix: i64,
}

/// Grid ordering.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SortOrder {
    /// Newest capture first. Photos without a capture time sort last.
    #[default]
    CaptureDateDesc,
    /// Oldest capture first.
    CaptureDateAsc,
    /// File name, ascending.
    FileNameAsc,
    /// Import order, oldest first.
    ImportOrderAsc,
    /// Camera model, then capture date.
    CameraAsc,
    /// Highest rating first; unrated (0) sorts last.
    RatingDesc,
    /// Lowest rating first; unrated (0) sorts first.
    RatingAsc,
    /// Colour label, then capture date.
    ColorLabelAsc,
}

impl SortOrder {
    fn sql(self) -> &'static str {
        match self {
            SortOrder::CaptureDateDesc => {
                "ORDER BY (captured_at_unix IS NULL), captured_at_unix DESC, file_name ASC"
            }
            SortOrder::CaptureDateAsc => {
                "ORDER BY (captured_at_unix IS NULL), captured_at_unix ASC, file_name ASC"
            }
            SortOrder::FileNameAsc => "ORDER BY file_name ASC",
            SortOrder::ImportOrderAsc => "ORDER BY imported_at_unix ASC, rowid ASC",
            SortOrder::CameraAsc => {
                "ORDER BY model ASC, (captured_at_unix IS NULL), captured_at_unix ASC"
            }
            SortOrder::RatingDesc => {
                "ORDER BY rating DESC, (captured_at_unix IS NULL), captured_at_unix DESC"
            }
            SortOrder::RatingAsc => {
                "ORDER BY rating ASC, (captured_at_unix IS NULL), captured_at_unix DESC"
            }
            SortOrder::ColorLabelAsc => {
                "ORDER BY color_label ASC, (captured_at_unix IS NULL), captured_at_unix DESC"
            }
        }
    }
}

/// Criteria for filtering the photo list. All fields are optional; `None` means "no
/// constraint on this axis". Multiple constraints are ANDed together.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct PhotoFilter {
    /// Only photos with at least this many stars.
    pub min_rating: Option<u8>,
    /// Only photos with exactly this colour label (0 = none).
    pub color_label: Option<u8>,
    /// Only photos with this pick flag (-1, 0, or 1).
    pub pick_flag: Option<i8>,
    /// Only photos that have at least one of these keywords (case-insensitive).
    pub any_keyword: Vec<String>,
    /// If true, photos with pick_flag = -1 (reject) are excluded.
    pub exclude_rejected: bool,
    /// Text search across filename, camera make/model, and keywords (case-insensitive).
    pub search_text: Option<String>,
}

impl PhotoFilter {
    /// True when no constraints are set — equivalent to "show everything".
    pub fn is_empty(&self) -> bool {
        self.min_rating.is_none()
            && self.color_label.is_none()
            && self.pick_flag.is_none()
            && self.any_keyword.is_empty()
            && !self.exclude_rejected
            && self.search_text.is_none()
    }
}

/// Result of [`Catalog::integrity_check`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IntegrityReport {
    /// Output of SQLite's `PRAGMA integrity_check`.
    pub integrity_check: String,
    /// Number of foreign-key violations reported by `PRAGMA foreign_key_check`.
    pub foreign_key_violations: usize,
    /// Migrations whose recorded checksum no longer matches their SQL.
    pub checksum_mismatches: Vec<i64>,
    /// Schema version currently in the database.
    pub schema_version: i64,
    /// Number of photos in the catalog.
    pub photo_count: usize,
    /// Number of preview rows.
    pub preview_count: usize,
}

impl IntegrityReport {
    /// True when nothing is wrong.
    pub fn is_healthy(&self) -> bool {
        self.integrity_check == "ok" && self.foreign_key_violations == 0 && self.checksum_mismatches.is_empty()
    }

    /// One-line summary for the UI.
    pub fn summary(&self) -> String {
        format!(
            "integrity_check={} | fk violations={} | checksum mismatches={:?} | schema v{} | {} photos, {} previews",
            self.integrity_check,
            self.foreign_key_violations,
            self.checksum_mismatches,
            self.schema_version,
            self.photo_count,
            self.preview_count,
        )
    }
}

/// An open catalog.
pub struct Catalog {
    conn: Connection,
    path: Option<PathBuf>,
    asset_dir: PathBuf,
    catalog_key: String,
    schema_version: i64,
}

impl std::fmt::Debug for Catalog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Catalog")
            .field("path", &self.path)
            .field("asset_dir", &self.asset_dir)
            .field("catalog_key", &self.catalog_key)
            .field("schema_version", &self.schema_version)
            .finish_non_exhaustive()
    }
}

/// A saved smart collection with filter criteria.
#[derive(Clone, Debug)]
pub struct Collection {
    /// Unique collection ID.
    pub id: i64,
    /// User-visible name.
    pub name: String,
    /// Filter criteria.
    pub filter: PhotoFilter,
    /// Sort order.
    pub sort: SortOrder,
    /// When the collection was created (Unix seconds).
    pub created_at_unix: i64,
    /// When the collection was last updated (Unix seconds).
    pub updated_at_unix: i64,
}

impl Catalog {
    /// Open a catalog file, creating it and running migrations if needed.
    ///
    /// `asset_dir` is where disposable preview payloads are written. It is kept outside the
    /// database file so the catalog stays small enough to back up as a unit.
    pub fn open(path: &Path, asset_dir: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)
                    .map_err(|e| Error::io(path, format!("cannot create catalog directory: {e}")))?;
            }
        }
        let conn = Connection::open(path).map_err(|e| Error::Catalog(format!("{path:?}: {e}")))?;
        let catalog_key = catalog_key_for(path);
        Self::finish_open(conn, Some(path.to_path_buf()), asset_dir.to_path_buf(), catalog_key)
    }

    /// Open an in-memory catalog. For tests only: nothing persists past the handle.
    ///
    /// Each call gets a *distinct* catalog key. Sharing one would make two independent
    /// in-memory catalogs derive identical photo ids, which is exactly the collision the
    /// key exists to prevent.
    pub fn open_in_memory(asset_dir: &Path) -> Result<Self> {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let conn = Connection::open_in_memory().map_err(|e| Error::Catalog(e.to_string()))?;
        Self::finish_open(
            conn,
            None,
            asset_dir.to_path_buf(),
            format!("in-memory-catalog-{}-{n}", std::process::id()),
        )
    }

    fn finish_open(
        mut conn: Connection,
        path: Option<PathBuf>,
        asset_dir: PathBuf,
        catalog_key: String,
    ) -> Result<Self> {
        // `busy_timeout` first: every later statement can otherwise fail immediately if
        // another handle holds the write lock.
        conn.busy_timeout(std::time::Duration::from_secs(10))
            .map_err(map_sqlite)?;
        conn.pragma_update(None, "journal_mode", "WAL")
            .map_err(map_sqlite)?;
        conn.pragma_update(None, "synchronous", "NORMAL")
            .map_err(map_sqlite)?;
        conn.pragma_update(None, "foreign_keys", "ON")
            .map_err(map_sqlite)?;

        schema::validate_migrations()?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(map_sqlite)?;
        let schema_version = Self::migrate(&tx)?;
        tx.commit().map_err(map_sqlite)?;

        fs::create_dir_all(&asset_dir)
            .map_err(|e| Error::io(&asset_dir, format!("cannot create preview asset directory: {e}")))?;

        let mut catalog = Catalog {
            conn,
            path,
            asset_dir,
            catalog_key,
            schema_version,
        };
        catalog.ensure_catalog_row()?;
        Ok(catalog)
    }

    /// Apply pending migrations under the opening transaction’s writer lock.
    fn migrate(conn: &Connection) -> Result<i64> {
        // schema_migrations must exist before it can be read. Creating it outside the
        // versioned list is safe because migration 1 also contains the same statement with
        // IF NOT EXISTS, so the two cannot disagree.
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS schema_migrations (
                 version     INTEGER PRIMARY KEY,
                 description TEXT    NOT NULL,
                 checksum    TEXT    NOT NULL,
                 applied_at_unix INTEGER NOT NULL
             );",
        )
        .map_err(map_sqlite)?;

        let applied: Vec<AppliedMigration> = {
            let mut stmt = conn
                .prepare(
                    "SELECT version, description, checksum, applied_at_unix
                       FROM schema_migrations ORDER BY version",
                )
                .map_err(map_sqlite)?;
            let rows = stmt
                .query_map([], |row| {
                    Ok(AppliedMigration {
                        version: row.get(0)?,
                        description: row.get(1)?,
                        checksum: row.get(2)?,
                        applied_at_unix: row.get(3)?,
                    })
                })
                .map_err(map_sqlite)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r.map_err(map_sqlite)?);
            }
            out
        };

        let current = applied.last().map(|m| m.version).unwrap_or(0);

        // A migration whose SQL has changed since it was applied means two machines'
        // catalogs have silently diverged. Refusing to open is better than continuing on a
        // schema nobody can describe.
        let mut mismatches = Vec::new();
        for a in &applied {
            let Some(m) = schema::MIGRATIONS.iter().find(|m| m.version == a.version) else {
                return Err(Error::Migration {
                    version: a.version,
                    reason: "the database has a migration this build of Latent does not know about; \
                             the catalog was written by a newer version"
                        .to_string(),
                });
            };
            if schema::checksum(m.sql) != a.checksum {
                mismatches.push(a.version);
            }
        }
        if !mismatches.is_empty() {
            return Err(Error::Migration {
                version: mismatches[0],
                reason: format!(
                    "applied migration(s) {mismatches:?} no longer match their recorded checksum; \
                     a shipped migration must never be edited, only superseded by a new one"
                ),
            });
        }

        for m in schema::MIGRATIONS.iter().filter(|m| m.version > current) {
            conn.execute_batch(m.sql).map_err(|e| Error::Migration {
                version: m.version,
                reason: e.to_string(),
            })?;
            conn.execute(
                "INSERT INTO schema_migrations (version, description, checksum, applied_at_unix)
                 VALUES (?1, ?2, ?3, ?4)",
                params![m.version, m.description, schema::checksum(m.sql), now_unix()],
            )
            .map_err(|e| Error::Migration {
                version: m.version,
                reason: format!("could not record the migration: {e}"),
            })?;
        }

        let version: i64 = conn
            .query_row(
                "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
                [],
                |r| r.get(0),
            )
            .map_err(map_sqlite)?;
        Ok(version)
    }

    fn ensure_catalog_row(&mut self) -> Result<()> {
        self.conn.execute(
            "INSERT INTO catalog (id, catalog_key, created_at, schema_version)
             VALUES (1, ?1, ?2, ?3) ON CONFLICT(id) DO UPDATE SET schema_version=excluded.schema_version
             WHERE catalog.schema_version != excluded.schema_version",
            params![self.catalog_key, now_unix(), self.schema_version],
        ).map_err(map_sqlite)?;
        Ok(())
    }

    /// Schema version in the database.
    pub fn schema_version(&self) -> i64 {
        self.schema_version
    }

    /// Namespaces photo ids so the same original in two catalogs gets two ids.
    pub fn catalog_key(&self) -> &str {
        &self.catalog_key
    }

    /// Path of the catalog file, or `None` for an in-memory catalog.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Directory holding disposable preview payloads.
    pub fn asset_dir(&self) -> &Path {
        &self.asset_dir
    }

    /// Derive the photo id the same way for every caller.
    pub fn photo_id_for(&self, content_hash: &ContentHash, path: &Path) -> PhotoId {
        PhotoId::derive(&self.catalog_key, content_hash.as_hex(), path)
    }

    /// Insert one photo, or report why it was not inserted.
    ///
    /// The insert and its import-log entry share a transaction, so the log can never
    /// disagree with the table.
    pub fn insert_photo(&mut self, input: &PhotoInput<'_>) -> Result<ImportDecision> {
        self.insert_photo_with_duplicates(input, false)
    }

    /// Allow identical bytes at distinct locations. A path is always unique.
    pub fn insert_photo_with_duplicates(&mut self, input: &PhotoInput<'_>, allow_duplicates: bool) -> Result<ImportDecision> {
        let mut photo_id = self.photo_id_for(input.content_hash, input.path);
        let file_name = input
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| input.path.display().to_string());
        let path_text = input.path.display().to_string();
        let m = input.metadata;
        let cam_xyz = input.cam_xyz.clone();

        let tx = self.conn.transaction().map_err(map_sqlite)?;

        let existing_by_path: Option<String> = tx
            .query_row(
                "SELECT photo_id FROM photos WHERE file_path = ?1 AND copy_index = 0",
                params![path_text],
                |r| r.get(0),
            )
            .optional()
            .map_err(map_sqlite)?;
        let existing_by_path = match existing_by_path {
            None if allow_duplicates => matching_alias(&tx, input.path, input.content_hash.as_hex(), "")?,
            other => other,
        };
        if let Some(id) = existing_by_path {
            let parsed = PhotoId::parse(&id).ok_or_else(|| {
                Error::Catalog(format!("stored photo_id {id:?} is not valid hex"))
            })?;
            log_import_tx(
                &tx,
                &path_text,
                "duplicate",
                Some(&id),
                "this exact path is already in the catalog",
            )?;
            tx.commit().map_err(map_sqlite)?;
            return Ok(ImportDecision::DuplicatePath { photo_id: parsed });
        }

        let existing_by_hash: Option<(String, String)> = tx
            .query_row(
                "SELECT p.photo_id, p.file_path FROM photos p LEFT JOIN duplicate_keepers k ON k.photo_id=p.photo_id
                 WHERE p.content_hash = ?1 AND p.copy_index = 0 AND NOT ?2 ORDER BY k.photo_id IS NULL, p.rowid LIMIT 1",
                params![input.content_hash.as_hex(), allow_duplicates],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(map_sqlite)?;
        if let Some((id, existing_path)) = existing_by_hash {
            let parsed = PhotoId::parse(&id)
                .ok_or_else(|| Error::Catalog(format!("stored photo_id {id:?} is not valid hex")))?;
            log_import_tx(
                &tx,
                &path_text,
                "duplicate",
                Some(&id),
                &format!("identical bytes are already catalogued at {existing_path}"),
            )?;
            tx.commit().map_err(map_sqlite)?;
            return Ok(ImportDecision::DuplicateContent {
                photo_id: parsed,
                existing_path: PathBuf::from(existing_path),
            });
        }

        // Relinking keeps the original ID. A new copy at that first path must
        // not reuse the moved photo's edit history.
        let mut generation = 0u64;
        while tx.query_row("SELECT EXISTS(SELECT 1 FROM photos WHERE photo_id=?1)",
            [photo_id.to_hex()], |r| r.get::<_, bool>(0)).map_err(map_sqlite)? {
            generation += 1;
            photo_id = PhotoId::derive(&format!("{}:{generation}", self.catalog_key), input.content_hash.as_hex(), input.path);
        }

        tx.execute(
            "INSERT INTO photos (
                photo_id, content_hash, file_path, file_name, file_size, file_mtime_unix,
                import_mode, imported_at_unix, online,
                make, model, normalized_make, normalized_model, software, lens,
                iso_speed, shutter_seconds, aperture, focal_length_mm, captured_at_unix,
                width, height, raw_width, raw_height, colors, raw_bits, black_level, white_level,
                data_maximum, flip, dng_version, decoder, filters, colour_order, raw_count,
                is_foveon, cam_xyz, engine_version
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 1,
                ?9, ?10, ?11, ?12, ?13, ?14,
                ?15, ?16, ?17, ?18, ?19,
                ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27,
                ?28, ?29, ?30, ?31, ?32, ?33, ?34, ?35, ?36, ?37
             )",
            params![
                photo_id.to_hex(),
                input.content_hash.as_hex(),
                path_text,
                file_name,
                input.file_size as i64,
                input.file_mtime_unix,
                input.import_mode.as_str(),
                now_unix(),
                m.make,
                m.model,
                m.normalized_make,
                m.normalized_model,
                m.software,
                m.lens,
                positive_f64(m.iso_speed),
                positive_f64(m.shutter_seconds),
                positive_f64(m.aperture),
                positive_f64(m.focal_length_mm),
                m.timestamp_unix,
                m.width as i64,
                m.height as i64,
                m.raw_width as i64,
                m.raw_height as i64,
                m.colors as i64,
                m.raw_bits as i64,
                m.black_level as i64,
                m.white_level as i64,
                input.data_maximum as i64,
                m.flip as i64,
                m.dng_version as i64,
                m.decoder,
                m.filters as i64,
                m.colour_order,
                input.raw_count as i64,
                i64::from(input.is_foveon),
                cam_xyz,
                input.engine_version,
            ],
        )
        .map_err(map_sqlite)?;

        log_import_tx(&tx, &path_text, "imported", Some(&photo_id.to_hex()), "")?;
        tx.commit().map_err(map_sqlite)?;
        Ok(ImportDecision::Inserted(photo_id))
    }

    /// Record an import attempt that produced no photo row (a failure, or a file Latent
    /// was asked about and rejected).
    pub fn log_import_failure(&mut self, path: &Path, reason: &str) -> Result<()> {
        let tx = self.conn.transaction().map_err(map_sqlite)?;
        log_import_tx(
            &tx,
            &path.display().to_string(),
            "failed",
            None,
            reason,
        )?;
        tx.commit().map_err(map_sqlite)?;
        Ok(())
    }

    /// All photos, in the given order.
    pub fn photos(&self, sort: SortOrder) -> Result<Vec<PhotoRecord>> {
        let sql = format!(
            "SELECT photo_id, content_hash, file_path, file_name, file_size, file_mtime_unix,
                    import_mode, imported_at_unix, online, last_checked_unix,
                    make, model, normalized_make, normalized_model, software, lens,
                    iso_speed, shutter_seconds, aperture, focal_length_mm, captured_at_unix,
                    width, height, raw_width, raw_height, colors, raw_bits, black_level,
                    white_level, data_maximum, flip, dng_version, decoder, filters,
                    colour_order, raw_count, is_foveon, cam_xyz, engine_version,
                    rating, color_label, pick_flag
               FROM photos {}",
            sort.sql()
        );
        let mut stmt = self.conn.prepare(&sql).map_err(map_sqlite)?;
        let rows = stmt.query_map([], row_to_photo).map_err(map_sqlite)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(map_sqlite)?);
        }
        Ok(out)
    }

    /// Photos matching the filter, in the given order.
    ///
    /// When the filter is empty this is equivalent to [`Catalog::photos`]. Keyword
    /// filtering joins against the `photo_keywords` table; multiple keywords are ORed
    /// (a photo matches if it has *any* of them). Text search matches against filename,
    /// camera make/model, and keywords (all case-insensitive).
    pub fn photos_filtered(&self, sort: SortOrder, filter: &PhotoFilter) -> Result<Vec<PhotoRecord>> {
        let mut where_clauses: Vec<String> = Vec::new();
        let mut params: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();

        if let Some(min) = filter.min_rating {
            where_clauses.push(format!("rating >= ?{}", params.len() + 1));
            params.push(Box::new(min as i64));
        }
        if let Some(label) = filter.color_label {
            where_clauses.push(format!("color_label = ?{}", params.len() + 1));
            params.push(Box::new(label as i64));
        }
        if let Some(flag) = filter.pick_flag {
            where_clauses.push(format!("pick_flag = ?{}", params.len() + 1));
            params.push(Box::new(flag as i64));
        }
        if filter.exclude_rejected {
            where_clauses.push("pick_flag != -1".to_string());
        }
        let need_keyword_join = !filter.any_keyword.is_empty();
        let keyword_clause = if need_keyword_join {
            let placeholders: Vec<String> = filter
                .any_keyword
                .iter()
                .enumerate()
                .map(|(i, _)| format!("?{}", params.len() + i + 1))
                .collect();
            for kw in &filter.any_keyword {
                params.push(Box::new(kw.to_lowercase()));
            }
            format!(
                "photo_id IN (SELECT pk.photo_id FROM photo_keywords pk \
                 JOIN keywords k ON pk.keyword_id = k.keyword_id \
                 WHERE k.normalized_name IN ({}))",
                placeholders.join(", ")
            )
        } else {
            String::new()
        };
        if need_keyword_join {
            where_clauses.push(keyword_clause);
        }
        
        // Text search: match against filename, camera make/model, or keywords. INSTR is used
        // instead of LIKE so a user typing % or _ searches for that character rather than
        // matching everything.
        if let Some(ref search) = filter.search_text {
            if !search.trim().is_empty() {
                let needle = search.trim().to_lowercase();
                let param_idx = params.len() + 1;
                params.push(Box::new(needle.clone()));
                params.push(Box::new(needle.clone()));
                params.push(Box::new(needle.clone()));
                params.push(Box::new(needle));
                where_clauses.push(format!(
                    "(INSTR(LOWER(file_name), ?{0}) > 0 \
                     OR INSTR(LOWER(make), ?{1}) > 0 \
                     OR INSTR(LOWER(model), ?{2}) > 0 \
                     OR photo_id IN (SELECT pk.photo_id FROM photo_keywords pk \
                                     JOIN keywords k ON pk.keyword_id = k.keyword_id \
                                     WHERE INSTR(LOWER(k.name), ?{3}) > 0) \
                     OR photo_id IN (SELECT pm.photo_id FROM photo_metadata pm \
                                     WHERE INSTR(LOWER(pm.title), ?{3}) > 0 \
                                        OR INSTR(LOWER(pm.caption), ?{3}) > 0 \
                                        OR INSTR(LOWER(pm.headline), ?{3}) > 0 \
                                        OR INSTR(LOWER(pm.creator), ?{3}) > 0 \
                                        OR INSTR(LOWER(pm.copyright), ?{3}) > 0 \
                                        OR INSTR(LOWER(pm.city), ?{3}) > 0 \
                                        OR INSTR(LOWER(pm.country), ?{3}) > 0))",
                    param_idx, param_idx + 1, param_idx + 2, param_idx + 3
                ));
            }
        }

        let where_sql = if where_clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", where_clauses.join(" AND "))
        };

        let sql = format!(
            "SELECT photo_id, content_hash, file_path, file_name, file_size, file_mtime_unix,
                    import_mode, imported_at_unix, online, last_checked_unix,
                    make, model, normalized_make, normalized_model, software, lens,
                    iso_speed, shutter_seconds, aperture, focal_length_mm, captured_at_unix,
                    width, height, raw_width, raw_height, colors, raw_bits, black_level,
                    white_level, data_maximum, flip, dng_version, decoder, filters,
                    colour_order, raw_count, is_foveon, cam_xyz, engine_version,
                    rating, color_label, pick_flag
               FROM photos {} {}",
            where_sql,
            sort.sql()
        );

        let mut stmt = self.conn.prepare(&sql).map_err(map_sqlite)?;
        let param_refs: Vec<&dyn rusqlite::types::ToSql> = params.iter().map(|p| p.as_ref()).collect();
        let rows = stmt.query_map(param_refs.as_slice(), row_to_photo).map_err(map_sqlite)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(map_sqlite)?);
        }
        Ok(out)
    }

    /// One photo by id.
    pub fn photo(&self, id: &PhotoId) -> Result<Option<PhotoRecord>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT photo_id, content_hash, file_path, file_name, file_size, file_mtime_unix,
                        import_mode, imported_at_unix, online, last_checked_unix,
                        make, model, normalized_make, normalized_model, software, lens,
                        iso_speed, shutter_seconds, aperture, focal_length_mm, captured_at_unix,
                        width, height, raw_width, raw_height, colors, raw_bits, black_level,
                        white_level, data_maximum, flip, dng_version, decoder, filters,
                        colour_order, raw_count, is_foveon, cam_xyz, engine_version,
                        rating, color_label, pick_flag
                   FROM photos WHERE photo_id = ?1",
            )
            .map_err(map_sqlite)?;
        stmt.query_row(params![id.to_hex()], row_to_photo)
            .optional()
            .map_err(map_sqlite)
    }

    /// Look a photo up by its path, for relinking and availability checks.
    pub fn photo_by_path(&self, path: &Path) -> Result<Option<PhotoRecord>> {
        let id: Option<String> = self
            .conn
            .query_row(
                "SELECT photo_id FROM photos WHERE file_path = ?1 AND copy_index = 0",
                params![path.display().to_string()],
                |r| r.get(0),
            )
            .optional()
            .map_err(map_sqlite)?;
        match id {
            Some(s) => {
                let parsed = PhotoId::parse(&s)
                    .ok_or_else(|| Error::Catalog(format!("stored photo_id {s:?} is not valid hex")))?;
                self.photo(&parsed)
            }
            None => Ok(None),
        }
    }

    /// Look a photo up by its content hash, for pre-copy duplicate detection.
    pub fn photo_by_content_hash(&self, content_hash: &ContentHash) -> Result<Option<PhotoRecord>> {
        let id: Option<String> = self
            .conn
            .query_row(
                "SELECT photo_id FROM photos WHERE content_hash = ?1 AND copy_index = 0 LIMIT 1",
                params![content_hash.as_hex()],
                |r| r.get(0),
            )
            .optional()
            .map_err(map_sqlite)?;
        match id {
            Some(s) => {
                let parsed = PhotoId::parse(&s)
                    .ok_or_else(|| Error::Catalog(format!("stored photo_id {s:?} is not valid hex")))?;
                self.photo(&parsed)
            }
            None => Ok(None),
        }
    }

    /// Find photos with duplicate content (same content_hash). Returns groups of photo IDs.
    pub fn find_duplicates(&self) -> Result<Vec<Vec<PhotoId>>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT content_hash, GROUP_CONCAT(photo_id, ',') as ids
                 FROM photos
                 WHERE copy_index = 0
                 GROUP BY content_hash
                 HAVING COUNT(*) > 1
                 ORDER BY COUNT(*) DESC",
            )
            .map_err(map_sqlite)?;
        let rows = stmt
            .query_map([], |r| {
                let _hash: String = r.get(0)?;
                let ids_str: String = r.get(1)?;
                Ok(ids_str)
            })
            .map_err(map_sqlite)?;
        let mut out = Vec::new();
        for r in rows {
            let ids_str = r.map_err(map_sqlite)?;
            let ids: Vec<PhotoId> = ids_str
                .split(',')
                .filter_map(|s| PhotoId::parse(s.trim()))
                .collect();
            if ids.len() > 1 {
                out.push(ids);
            }
        }
        Ok(out)
    }

    /// Mark the preferred copy without deleting files, edits or catalog entries.
    pub fn choose_keeper(&mut self, id: &PhotoId) -> Result<()> {
        let changed = self.conn.execute(
            "INSERT INTO duplicate_keepers(content_hash, photo_id)
             SELECT p.content_hash, p.photo_id FROM photos p WHERE p.photo_id=?1 AND p.copy_index=0 AND EXISTS
                (SELECT 1 FROM photos q WHERE q.content_hash=p.content_hash AND q.photo_id<>p.photo_id AND q.copy_index=0)
             ON CONFLICT(content_hash) DO UPDATE SET photo_id=excluded.photo_id",
            [id.to_hex()],
        ).map_err(map_sqlite)?;
        if changed == 0 {
            return Err(Error::InvalidArgument("select a photo in a duplicate group".into()));
        }
        Ok(())
    }

    /// Whether this copy was selected during duplicate review.
    pub fn is_keeper(&self, id: &PhotoId) -> Result<bool> {
        self.conn.query_row("SELECT EXISTS(SELECT 1 FROM duplicate_keepers WHERE photo_id=?1)",
            [id.to_hex()], |r| r.get(0)).map_err(map_sqlite)
    }

    /// Relink a photo to a new file path. Used when the original file has moved.
    pub fn relink_photo(&mut self, id: &PhotoId, new_path: &Path) -> Result<()> {
        if new_path.as_os_str().is_empty() {
            return Err(Error::InvalidArgument("relink path is empty".into()));
        }
        let record = self
            .photo(id)?
            .ok_or_else(|| Error::NotFound(format!("no photo with id {}", id.to_hex())))?;
        // Check if the new path is already used by another photo
        let existing: Option<String> = self
            .conn
            .query_row(
                "SELECT photo_id FROM photos WHERE file_path = ?1 AND photo_id != ?2 AND copy_index = 0",
                params![new_path.display().to_string(), id.to_hex()],
                |r| r.get(0),
            )
            .optional()
            .map_err(map_sqlite)?;
        if existing.is_some() || matching_alias(&self.conn, new_path, &record.content_hash, &id.to_hex())?.is_some() {
            return Err(Error::Catalog(format!(
                "path {} is already catalogued under a different photo",
                new_path.display()
            )));
        }

        // Keep the metadata that describes the file we can actually see. A missing path is
        // recorded as offline rather than claiming it exists; the old size/mtime stay until
        // the drive is reconnected and a later check refreshes them.
        let metadata = match fs::metadata(new_path) {
            Ok(m) if m.is_file() => {
                if latent_core::hash_file(new_path)?.as_hex() != record.content_hash {
                    return Err(Error::InvalidArgument("file contents do not match the catalogued original".into()));
                }
                Some(m)
            }
            Ok(_) => return Err(Error::InvalidArgument("select a regular file".into())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(Error::io(new_path, e)),
        };
        let file_size = metadata.as_ref().map(|m| m.len()).unwrap_or(record.file_size);
        let file_mtime_unix = metadata
            .as_ref()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .or(record.file_mtime_unix);
        let file_name = new_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or(record.file_name);
        let online = new_path.is_file();

        let changed = self
            .conn
            .execute(
                "UPDATE photos SET file_path = ?1, file_name = ?2, file_size = ?3,
                        file_mtime_unix = ?4, online = ?5, last_checked_unix = ?6
                 WHERE photo_id = ?7",
                params![
                    new_path.display().to_string(),
                    file_name,
                    file_size as i64,
                    file_mtime_unix,
                    i64::from(online),
                    now_unix(),
                    id.to_hex()
                ],
            )
            .map_err(map_sqlite)?;
        if changed == 0 {
            return Err(Error::NotFound(format!("no photo with id {}", id.to_hex())));
        }
        // Virtual copies share the master's file; keep them pointing at the relinked original.
        self.conn
            .execute(
                "UPDATE photos SET file_path = ?1, file_size = ?2, file_mtime_unix = ?3,
                        online = ?4, last_checked_unix = ?5
                 WHERE file_path = ?6 AND copy_index > 0",
                params![
                    new_path.display().to_string(),
                    file_size as i64,
                    file_mtime_unix,
                    i64::from(online),
                    now_unix(),
                    record.file_path.display().to_string()
                ],
            )
            .map_err(map_sqlite)?;
        Ok(())
    }

    /// Atomically update `file_path` and `file_name` for one or more photos (e.g. after a
    /// batch rename on disk).
    ///
    /// Uses a two-phase update inside a single SQLite transaction so overlapping renames
    /// within the batch (such as shifting `001 -> 002, 002 -> 003` or swapping two names)
    /// succeed without tripping the `photos_path` unique index, while still rejecting any
    /// collision with a photo outside the batch.
    pub fn update_photo_paths(&mut self, updates: &[(PhotoId, PathBuf)]) -> Result<()> {
        if updates.is_empty() {
            return Ok(());
        }
        let batch_ids: std::collections::HashSet<String> =
            updates.iter().map(|(id, _)| id.to_hex()).collect();
        let mut seen_targets = std::collections::HashSet::with_capacity(updates.len());
        for (_, new_path) in updates {
            let text = new_path.display().to_string();
            if !seen_targets.insert(text.clone()) {
                return Err(Error::Catalog(format!(
                    "duplicate target path {text} in batch rename"
                )));
            }
        }

        let now = now_unix();
        let tx = self.conn.transaction().map_err(map_sqlite)?;

        // Check every target against catalog rows outside this batch.
        for (id, new_path) in updates {
            let exists_id: Option<String> = tx
                .query_row(
                    "SELECT photo_id FROM photos WHERE photo_id = ?1",
                    params![id.to_hex()],
                    |r| r.get(0),
                )
                .optional()
                .map_err(map_sqlite)?;
            if exists_id.is_none() {
                return Err(Error::NotFound(format!(
                    "no photo with id {id} in this catalog"
                )));
            }

            let conflict: Option<String> = tx
                .query_row(
                    "SELECT photo_id FROM photos WHERE file_path = ?1 AND copy_index = 0",
                    params![new_path.display().to_string()],
                    |r| r.get(0),
                )
                .optional()
                .map_err(map_sqlite)?;
            if let Some(other_id) = conflict {
                if !batch_ids.contains(&other_id) {
                    return Err(Error::Catalog(format!(
                        "path {} is already catalogued under photo {other_id}",
                        new_path.display()
                    )));
                }
            }
        }

        // Phase 1: park every updated row at a unique temporary sentinel path so in-batch
        // swaps/shifts do not collide with the unique index on `file_path`.
        for (idx, (id, _)) in updates.iter().enumerate() {
            let sentinel = format!("__latent_rename_tmp__{idx}__{}", id.to_hex());
            tx.execute(
                "UPDATE photos SET file_path = ?1 WHERE photo_id = ?2",
                params![sentinel, id.to_hex()],
            )
            .map_err(map_sqlite)?;
        }

        // Phase 2: write final paths and file names.
        for (id, new_path) in updates {
            let path_text = new_path.display().to_string();
            let file_name = new_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path_text.clone());
            tx.execute(
                "UPDATE photos SET file_path = ?1, file_name = ?2, online = 1, last_checked_unix = ?3 WHERE photo_id = ?4",
                params![path_text, file_name, now, id.to_hex()],
            )
            .map_err(map_sqlite)?;
            // Keep virtual copies of this master on the same original file. Copy display
            // names stay independent so the grid can still tell them apart.
            tx.execute(
                "UPDATE photos SET file_path = ?1, online = 1, last_checked_unix = ?2
                 WHERE copy_of = ?3 AND copy_index > 0",
                params![path_text, now, id.to_hex()],
            )
            .map_err(map_sqlite)?;
        }

        tx.commit().map_err(map_sqlite)?;
        Ok(())
    }

    /// Root photo for a virtual copy, or `id` itself when `id` is already a master.
    pub fn master_id(&self, id: &PhotoId) -> Result<PhotoId> {
        let row: Option<(Option<String>, i64)> = self
            .conn
            .query_row(
                "SELECT copy_of, copy_index FROM photos WHERE photo_id = ?1",
                params![id.to_hex()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(map_sqlite)?;
        match row {
            None => Err(Error::NotFound(format!("no photo with id {id}"))),
            Some((Some(master), n)) if n > 0 => PhotoId::parse(&master)
                .ok_or_else(|| Error::Catalog(format!("stored copy_of {master:?} is not valid hex"))),
            Some(_) => Ok(*id),
        }
    }

    /// Create a virtual copy of `source` that shares the same original file and preview
    /// payload, with independent ratings/keywords/edits owned by the new photo id.
    pub fn insert_virtual_copy(&mut self, source: &PhotoId) -> Result<PhotoId> {
        let record = self
            .photo(source)?
            .ok_or_else(|| Error::NotFound(format!("no photo with id {source}")))?;
        let master = self.master_id(source)?;
        let next: i64 = self
            .conn
            .query_row(
                "SELECT COALESCE(MAX(copy_index), 0) + 1 FROM photos WHERE file_path = ?1",
                params![record.file_path.display().to_string()],
                |r| r.get(0),
            )
            .map_err(map_sqlite)?;
        let copy_index = next.max(1) as u32;
        let mut copy_id = PhotoId::derive_virtual_copy(&master, copy_index);
        let mut bump = copy_index;
        while self.photo(&copy_id)?.is_some() {
            bump += 1;
            copy_id = PhotoId::derive_virtual_copy(&master, bump);
        }

        let stem = Path::new(&record.file_name)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("photo");
        let ext = Path::new(&record.file_name)
            .extension()
            .and_then(|s| s.to_str())
            .map(|e| format!(".{e}"))
            .unwrap_or_default();
        let display_name = format!("{stem} — Copy {copy_index}{ext}");

        let tx = self.conn.transaction().map_err(map_sqlite)?;
        tx.execute(
            "INSERT INTO photos (
                photo_id, content_hash, file_path, file_name, file_size, file_mtime_unix,
                import_mode, imported_at_unix, online, last_checked_unix,
                make, model, normalized_make, normalized_model, software, lens,
                iso_speed, shutter_seconds, aperture, focal_length_mm, captured_at_unix,
                width, height, raw_width, raw_height, colors, raw_bits, black_level, white_level,
                data_maximum, flip, dng_version, decoder, filters, colour_order, raw_count,
                is_foveon, cam_xyz, engine_version, rating, color_label, pick_flag,
                copy_of, copy_index
             )
             SELECT
                ?1, content_hash, file_path, ?2, file_size, file_mtime_unix,
                import_mode, ?3, online, last_checked_unix,
                make, model, normalized_make, normalized_model, software, lens,
                iso_speed, shutter_seconds, aperture, focal_length_mm, captured_at_unix,
                width, height, raw_width, raw_height, colors, raw_bits, black_level, white_level,
                data_maximum, flip, dng_version, decoder, filters, colour_order, raw_count,
                is_foveon, cam_xyz, engine_version, rating, color_label, pick_flag,
                ?4, ?5
             FROM photos WHERE photo_id = ?6",
            params![
                copy_id.to_hex(),
                display_name,
                now_unix(),
                master.to_hex(),
                copy_index as i64,
                source.to_hex()
            ],
        )
        .map_err(map_sqlite)?;
        tx.execute(
            "INSERT INTO previews (
                photo_id, kind, format, width, height, relative_path, byte_size,
                content_hash, created_at_unix, accessed_at_unix, engine_version
             )
             SELECT ?1, kind, format, width, height, relative_path, byte_size,
                    content_hash, created_at_unix, accessed_at_unix, engine_version
               FROM previews WHERE photo_id = ?2",
            params![copy_id.to_hex(), source.to_hex()],
        )
        .map_err(map_sqlite)?;
        tx.execute(
            "INSERT OR IGNORE INTO photo_keywords (photo_id, keyword_id, added_at_unix)
             SELECT ?1, keyword_id, added_at_unix FROM photo_keywords WHERE photo_id = ?2",
            params![copy_id.to_hex(), source.to_hex()],
        )
        .map_err(map_sqlite)?;
        tx.commit().map_err(map_sqlite)?;
        Ok(copy_id)
    }

    /// Assigned LUT for a photo, if any.
    pub fn photo_lut(&self, id: &PhotoId) -> Result<Option<PhotoLut>> {
        self.conn
            .query_row(
                "SELECT lut_path, intensity, color_space FROM photo_luts WHERE photo_id = ?1",
                params![id.to_hex()],
                |r| {
                    Ok(PhotoLut {
                        path: PathBuf::from(r.get::<_, String>(0)?),
                        intensity: r.get::<_, f64>(1)? as f32,
                        color_space: r.get(2)?,
                    })
                },
            )
            .optional()
            .map_err(map_sqlite)
    }

    /// Bind a LUT file to a photo. Intensity is clamped to `0..=1`.
    pub fn set_photo_lut(&mut self, id: &PhotoId, lut: &PhotoLut) -> Result<()> {
        if self.photo(id)?.is_none() {
            return Err(Error::NotFound(format!("no photo with id {id}")));
        }
        let intensity = lut.intensity.clamp(0.0, 1.0);
        self.conn
            .execute(
                "INSERT INTO photo_luts (photo_id, lut_path, intensity, color_space)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(photo_id) DO UPDATE SET
                    lut_path = excluded.lut_path,
                    intensity = excluded.intensity,
                    color_space = excluded.color_space",
                params![
                    id.to_hex(),
                    lut.path.display().to_string(),
                    f64::from(intensity),
                    lut.color_space
                ],
            )
            .map_err(map_sqlite)?;
        Ok(())
    }

    /// Remove a photo's LUT assignment.
    pub fn clear_photo_lut(&mut self, id: &PhotoId) -> Result<()> {
        self.conn
            .execute(
                "DELETE FROM photo_luts WHERE photo_id = ?1",
                params![id.to_hex()],
            )
            .map_err(map_sqlite)?;
        Ok(())
    }

    /// Persist a named snapshot of the current edit document and optional LUT.
    pub fn save_snapshot(&mut self, photo_id: &PhotoId, name: &str, params_json: &str) -> Result<PhotoSnapshot> {
        if name.trim().is_empty() {
            return Err(Error::InvalidArgument("snapshot name is empty".into()));
        }
        if self.photo(photo_id)?.is_none() {
            return Err(Error::NotFound(format!("no photo with id {photo_id}")));
        }
        let lut = self.photo_lut(photo_id)?;
        let snapshot_id = {
            let mut hasher = blake3::Hasher::new();
            hasher.update(photo_id.as_bytes());
            hasher.update(name.as_bytes());
            hasher.update(&now_unix().to_le_bytes());
            hasher.update(params_json.as_bytes());
            hasher.finalize().to_hex()[..32].to_string()
        };
        let created = now_unix();
        self.conn
            .execute(
                "INSERT INTO photo_snapshots (
                    snapshot_id, photo_id, name, created_at_unix, params_json,
                    lut_path, lut_intensity, lut_color_space
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    snapshot_id,
                    photo_id.to_hex(),
                    name.trim(),
                    created,
                    params_json,
                    lut.as_ref().map(|l| l.path.display().to_string()),
                    lut.as_ref().map(|l| f64::from(l.intensity)),
                    lut.as_ref().map(|l| l.color_space.clone()),
                ],
            )
            .map_err(map_sqlite)?;
        Ok(PhotoSnapshot {
            snapshot_id,
            photo_id: *photo_id,
            name: name.trim().to_string(),
            created_at_unix: created,
            params_json: params_json.to_string(),
            lut,
        })
    }

    /// Snapshots for a photo, newest first.
    pub fn snapshots(&self, photo_id: &PhotoId) -> Result<Vec<PhotoSnapshot>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT snapshot_id, photo_id, name, created_at_unix, params_json,
                        lut_path, lut_intensity, lut_color_space
                   FROM photo_snapshots WHERE photo_id = ?1
                   ORDER BY created_at_unix DESC, snapshot_id DESC",
            )
            .map_err(map_sqlite)?;
        let rows = stmt
            .query_map(params![photo_id.to_hex()], |r| {
                let lut_path: Option<String> = r.get(5)?;
                let lut = lut_path.map(|path| PhotoLut {
                    path: PathBuf::from(path),
                    intensity: r.get::<_, Option<f64>>(6).ok().flatten().unwrap_or(1.0) as f32,
                    color_space: r
                        .get::<_, Option<String>>(7)
                        .ok()
                        .flatten()
                        .unwrap_or_else(|| "srgb".into()),
                });
                Ok(PhotoSnapshot {
                    snapshot_id: r.get(0)?,
                    photo_id: parse_id(r.get::<_, String>(1)?)?,
                    name: r.get(2)?,
                    created_at_unix: r.get(3)?,
                    params_json: r.get(4)?,
                    lut,
                })
            })
            .map_err(map_sqlite)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(map_sqlite)?);
        }
        Ok(out)
    }

    /// One snapshot by id.
    pub fn snapshot(&self, snapshot_id: &str) -> Result<Option<PhotoSnapshot>> {
        self.conn
            .query_row(
                "SELECT snapshot_id, photo_id, name, created_at_unix, params_json,
                        lut_path, lut_intensity, lut_color_space
                   FROM photo_snapshots WHERE snapshot_id = ?1",
                params![snapshot_id],
                |r| {
                    let lut_path: Option<String> = r.get(5)?;
                    let lut = lut_path.map(|path| PhotoLut {
                        path: PathBuf::from(path),
                        intensity: r.get::<_, Option<f64>>(6).ok().flatten().unwrap_or(1.0) as f32,
                        color_space: r
                            .get::<_, Option<String>>(7)
                            .ok()
                            .flatten()
                            .unwrap_or_else(|| "srgb".into()),
                    });
                    Ok(PhotoSnapshot {
                        snapshot_id: r.get(0)?,
                        photo_id: parse_id(r.get::<_, String>(1)?)?,
                        name: r.get(2)?,
                        created_at_unix: r.get(3)?,
                        params_json: r.get(4)?,
                        lut,
                    })
                },
            )
            .optional()
            .map_err(map_sqlite)
    }

    /// Delete a named snapshot.
    pub fn delete_snapshot(&mut self, snapshot_id: &str) -> Result<()> {
        let n = self
            .conn
            .execute(
                "DELETE FROM photo_snapshots WHERE snapshot_id = ?1",
                params![snapshot_id],
            )
            .map_err(map_sqlite)?;
        if n == 0 {
            return Err(Error::NotFound(format!("no snapshot {snapshot_id}")));
        }
        Ok(())
    }

    /// Number of photos in the catalog.
    pub fn photo_count(&self) -> Result<usize> {
        let n: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM photos", [], |r| r.get(0))
            .map_err(map_sqlite)?;
        Ok(n.max(0) as usize)
    }

    /// Mark a photo as present or missing. A missing original is a normal state for an
    /// unmounted drive, so it is recorded rather than treated as an error.
    pub fn set_online(&mut self, id: &PhotoId, online: bool) -> Result<()> {
        self.conn
            .execute(
                "UPDATE photos SET online = ?1, last_checked_unix = ?2 WHERE photo_id = ?3",
                params![i64::from(online), now_unix(), id.to_hex()],
            )
            .map_err(map_sqlite)?;
        Ok(())
    }

    /// Set the star rating (0-5, where 0 means unrated).
    pub fn set_rating(&mut self, id: &PhotoId, rating: u8) -> Result<()> {
        if rating > 5 {
            return Err(Error::InvalidArgument(format!(
                "rating must be 0-5, got {rating}"
            )));
        }
        let changed = self.conn
            .execute(
                "UPDATE photos SET rating = ?1 WHERE photo_id = ?2",
                params![rating as i64, id.to_hex()],
            )
            .map_err(map_sqlite)?;
        if changed == 0 {
            return Err(Error::NotFound(format!("no photo with id {}", id.to_hex())));
        }
        Ok(())
    }

    /// Set the color label (0 = none, 1-5 = red/orange/yellow/green/blue).
    pub fn set_color_label(&mut self, id: &PhotoId, label: u8) -> Result<()> {
        if label > 5 {
            return Err(Error::InvalidArgument(format!(
                "color_label must be 0-5, got {label}"
            )));
        }
        let changed = self.conn
            .execute(
                "UPDATE photos SET color_label = ?1 WHERE photo_id = ?2",
                params![label as i64, id.to_hex()],
            )
            .map_err(map_sqlite)?;
        if changed == 0 {
            return Err(Error::NotFound(format!("no photo with id {}", id.to_hex())));
        }
        Ok(())
    }

    /// Set the pick flag (-1 = reject, 0 = unflagged, 1 = pick).
    pub fn set_pick_flag(&mut self, id: &PhotoId, flag: i8) -> Result<()> {
        if flag < -1 || flag > 1 {
            return Err(Error::InvalidArgument(format!(
                "pick_flag must be -1, 0, or 1, got {flag}"
            )));
        }
        let changed = self.conn
            .execute(
                "UPDATE photos SET pick_flag = ?1 WHERE photo_id = ?2",
                params![flag as i64, id.to_hex()],
            )
            .map_err(map_sqlite)?;
        if changed == 0 {
            return Err(Error::NotFound(format!("no photo with id {}", id.to_hex())));
        }
        Ok(())
    }

    /// Add a keyword to a photo. Creates the keyword if it doesn't exist.
    pub fn add_keyword(&mut self, id: &PhotoId, keyword: &str) -> Result<()> {
        let keyword = keyword.trim();
        if keyword.is_empty() {
            return Err(Error::InvalidArgument("keyword is empty".into()));
        }
        let normalized = keyword.to_lowercase();
        let now = now_unix();
        let tx = self.conn.transaction().map_err(map_sqlite)?;

        // Insert keyword if it doesn't exist
        tx.execute(
            "INSERT OR IGNORE INTO keywords (name, normalized_name, created_at_unix)
             VALUES (?1, ?2, ?3)",
            params![keyword, normalized, now],
        )
        .map_err(map_sqlite)?;

        // Get keyword_id
        let keyword_id: i64 = tx
            .query_row(
                "SELECT keyword_id FROM keywords WHERE normalized_name = ?1",
                params![normalized],
                |r| r.get(0),
            )
            .map_err(map_sqlite)?;

        // Link photo to keyword. The foreign key also rejects an unknown photo, and because
        // the keyword insert is in the same transaction it cannot be left orphaned.
        tx.execute(
            "INSERT OR IGNORE INTO photo_keywords (photo_id, keyword_id, added_at_unix)
             VALUES (?1, ?2, ?3)",
            params![id.to_hex(), keyword_id, now],
        )
        .map_err(map_sqlite)?;
        tx.commit().map_err(map_sqlite)?;

        Ok(())
    }

    /// Remove a keyword from a photo.
    pub fn remove_keyword(&mut self, id: &PhotoId, keyword: &str) -> Result<()> {
        let normalized = keyword.to_lowercase();
        self.conn
            .execute(
                "DELETE FROM photo_keywords
                 WHERE photo_id = ?1
                   AND keyword_id IN (SELECT keyword_id FROM keywords WHERE normalized_name = ?2)",
                params![id.to_hex(), normalized],
            )
            .map_err(map_sqlite)?;
        Ok(())
    }

    /// Get all keywords for a photo.
    pub fn keywords(&self, id: &PhotoId) -> Result<Vec<String>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT k.name FROM keywords k
                 JOIN photo_keywords pk ON k.keyword_id = pk.keyword_id
                 WHERE pk.photo_id = ?1
                 ORDER BY k.name",
            )
            .map_err(map_sqlite)?;
        let rows = stmt
            .query_map(params![id.to_hex()], |r| r.get(0))
            .map_err(map_sqlite)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(map_sqlite)?);
        }
        Ok(out)
    }

    /// Store or replace the full metadata row (EXIF/GPS + editable IPTC/rights + optional
    /// sidecar tracking) for a photo.
    pub fn set_photo_metadata(
        &mut self,
        id: &PhotoId,
        meta: &PhotoMetadata,
        sidecar_path: Option<&str>,
        sidecar_hash: Option<&str>,
    ) -> Result<()> {
        let mut iptc = meta.iptc.clone();
        iptc.sanitize();
        let exif_json = serde_json::to_string(&meta.exif)
            .map_err(|e| Error::Catalog(format!("cannot serialize EXIF metadata: {e}")))?;
        let gps_pos = meta.exif.gps.as_ref().and_then(|g| g.position);
        let lat = gps_pos.map(|p| p.latitude);
        let lon = gps_pos.map(|p| p.longitude);
        let alt = gps_pos.and_then(|p| p.altitude_m);
        let marked: Option<i64> = iptc.copyright_marked.map(|b| if b { 1 } else { 0 });

        fn s(o: &Option<String>) -> &str {
            o.as_deref().unwrap_or("")
        }
        self.conn
            .execute(
                "INSERT INTO photo_metadata (
                    photo_id, exif_json,
                    title, caption, headline, creator, creator_title,
                    copyright, copyright_marked, copyright_url, usage_terms,
                    credit, source, instructions, job_id, caption_writer,
                    sublocation, city, state, country, country_code,
                    gps_latitude, gps_longitude, gps_altitude_m,
                    sidecar_path, sidecar_hash, updated_at_unix
                ) VALUES (
                    ?1, ?2,
                    ?3, ?4, ?5, ?6, ?7,
                    ?8, ?9, ?10, ?11,
                    ?12, ?13, ?14, ?15, ?16,
                    ?17, ?18, ?19, ?20, ?21,
                    ?22, ?23, ?24,
                    ?25, ?26, ?27
                )
                ON CONFLICT(photo_id) DO UPDATE SET
                    exif_json = excluded.exif_json,
                    title = excluded.title,
                    caption = excluded.caption,
                    headline = excluded.headline,
                    creator = excluded.creator,
                    creator_title = excluded.creator_title,
                    copyright = excluded.copyright,
                    copyright_marked = excluded.copyright_marked,
                    copyright_url = excluded.copyright_url,
                    usage_terms = excluded.usage_terms,
                    credit = excluded.credit,
                    source = excluded.source,
                    instructions = excluded.instructions,
                    job_id = excluded.job_id,
                    caption_writer = excluded.caption_writer,
                    sublocation = excluded.sublocation,
                    city = excluded.city,
                    state = excluded.state,
                    country = excluded.country,
                    country_code = excluded.country_code,
                    gps_latitude = excluded.gps_latitude,
                    gps_longitude = excluded.gps_longitude,
                    gps_altitude_m = excluded.gps_altitude_m,
                    sidecar_path = CASE WHEN excluded.sidecar_path != '' THEN excluded.sidecar_path ELSE photo_metadata.sidecar_path END,
                    sidecar_hash = CASE WHEN excluded.sidecar_hash != '' THEN excluded.sidecar_hash ELSE photo_metadata.sidecar_hash END,
                    updated_at_unix = excluded.updated_at_unix",
                params![
                    id.to_hex(),
                    exif_json,
                    s(&iptc.title),
                    s(&iptc.caption),
                    s(&iptc.headline),
                    s(&iptc.creator),
                    s(&iptc.creator_title),
                    s(&iptc.copyright),
                    marked,
                    s(&iptc.copyright_url),
                    s(&iptc.usage_terms),
                    s(&iptc.credit),
                    s(&iptc.source),
                    s(&iptc.instructions),
                    s(&iptc.job_id),
                    s(&iptc.caption_writer),
                    s(&iptc.sublocation),
                    s(&iptc.city),
                    s(&iptc.state),
                    s(&iptc.country),
                    s(&iptc.country_code),
                    lat,
                    lon,
                    alt,
                    sidecar_path.unwrap_or(""),
                    sidecar_hash.unwrap_or(""),
                    now_unix(),
                ],
            )
            .map_err(map_sqlite)?;
        Ok(())
    }

    /// Update only the user-editable IPTC/rights/location metadata for a photo, leaving its
    /// source EXIF/GPS facts and sidecar tracking untouched.
    pub fn set_descriptive_metadata(
        &mut self,
        id: &PhotoId,
        iptc: &DescriptiveMetadata,
    ) -> Result<()> {
        if self.photo(id)?.is_none() {
            return Err(Error::NotFound(format!("no photo with id {id} in this catalog")));
        }
        let mut iptc = iptc.clone();
        iptc.sanitize();
        let marked: Option<i64> = iptc.copyright_marked.map(|b| if b { 1 } else { 0 });
        fn s(o: &Option<String>) -> &str {
            o.as_deref().unwrap_or("")
        }
        self.conn
            .execute(
                "INSERT INTO photo_metadata (
                    photo_id,
                    title, caption, headline, creator, creator_title,
                    copyright, copyright_marked, copyright_url, usage_terms,
                    credit, source, instructions, job_id, caption_writer,
                    sublocation, city, state, country, country_code,
                    updated_at_unix
                ) VALUES (
                    ?1,
                    ?2, ?3, ?4, ?5, ?6,
                    ?7, ?8, ?9, ?10,
                    ?11, ?12, ?13, ?14, ?15,
                    ?16, ?17, ?18, ?19, ?20,
                    ?21
                )
                ON CONFLICT(photo_id) DO UPDATE SET
                    title = excluded.title,
                    caption = excluded.caption,
                    headline = excluded.headline,
                    creator = excluded.creator,
                    creator_title = excluded.creator_title,
                    copyright = excluded.copyright,
                    copyright_marked = excluded.copyright_marked,
                    copyright_url = excluded.copyright_url,
                    usage_terms = excluded.usage_terms,
                    credit = excluded.credit,
                    source = excluded.source,
                    instructions = excluded.instructions,
                    job_id = excluded.job_id,
                    caption_writer = excluded.caption_writer,
                    sublocation = excluded.sublocation,
                    city = excluded.city,
                    state = excluded.state,
                    country = excluded.country,
                    country_code = excluded.country_code,
                    updated_at_unix = excluded.updated_at_unix",
                params![
                    id.to_hex(),
                    s(&iptc.title),
                    s(&iptc.caption),
                    s(&iptc.headline),
                    s(&iptc.creator),
                    s(&iptc.creator_title),
                    s(&iptc.copyright),
                    marked,
                    s(&iptc.copyright_url),
                    s(&iptc.usage_terms),
                    s(&iptc.credit),
                    s(&iptc.source),
                    s(&iptc.instructions),
                    s(&iptc.job_id),
                    s(&iptc.caption_writer),
                    s(&iptc.sublocation),
                    s(&iptc.city),
                    s(&iptc.state),
                    s(&iptc.country),
                    s(&iptc.country_code),
                    now_unix(),
                ],
            )
            .map_err(map_sqlite)?;
        Ok(())
    }

    /// Read full metadata (EXIF/GPS, IPTC/rights/location, and authoritative culling state)
    /// for a photo. Falls back to the basic `photos` row EXIF fields when no `photo_metadata`
    /// row exists yet (e.g. a catalog upgraded from schema v5).
    pub fn photo_metadata(&self, id: &PhotoId) -> Result<PhotoMetadata> {
        let record = self
            .photo(id)?
            .ok_or_else(|| Error::NotFound(format!("no photo with id {id} in this catalog")))?;

        let keywords = self.keywords(id)?;
        let culling = XmpCulling {
            rating: Some(record.rating),
            color_label: Some(record.color_label),
            pick_flag: Some(record.pick_flag),
            keywords,
        };

        let row_opt: Option<(String, DescriptiveMetadata)> = self
            .conn
            .query_row(
                "SELECT exif_json,
                        title, caption, headline, creator, creator_title,
                        copyright, copyright_marked, copyright_url, usage_terms,
                        credit, source, instructions, job_id, caption_writer,
                        sublocation, city, state, country, country_code
                   FROM photo_metadata WHERE photo_id = ?1",
                params![id.to_hex()],
                |r| {
                    let opt = |idx: usize| -> rusqlite::Result<Option<String>> {
                        let s: String = r.get(idx)?;
                        Ok(if s.is_empty() { None } else { Some(s) })
                    };
                    let marked: Option<i64> = r.get(7)?;
                    let iptc = DescriptiveMetadata {
                        title: opt(1)?,
                        caption: opt(2)?,
                        headline: opt(3)?,
                        creator: opt(4)?,
                        creator_title: opt(5)?,
                        copyright: opt(6)?,
                        copyright_marked: marked.map(|v| v != 0),
                        copyright_url: opt(8)?,
                        usage_terms: opt(9)?,
                        credit: opt(10)?,
                        source: opt(11)?,
                        instructions: opt(12)?,
                        job_id: opt(13)?,
                        caption_writer: opt(14)?,
                        sublocation: opt(15)?,
                        city: opt(16)?,
                        state: opt(17)?,
                        country: opt(18)?,
                        country_code: opt(19)?,
                    };
                    Ok((r.get::<_, String>(0)?, iptc))
                },
            )
            .optional()
            .map_err(map_sqlite)?;

        let (mut exif, iptc) = match row_opt {
            Some((exif_json, iptc)) => {
                let exif: Exif = serde_json::from_str(&exif_json).unwrap_or_default();
                (exif, iptc)
            }
            None => (Exif::default(), DescriptiveMetadata::default()),
        };

        // Fill any missing basic camera fields from the `photos` row (important for
        // pre-v6 catalogs or synthetic fixtures that only set basic TIFF tags).
        let m = &record.metadata;
        if exif.make.is_none() && !m.make.is_empty() {
            exif.make = Some(m.make.clone());
        }
        if exif.model.is_none() && !m.model.is_empty() {
            exif.model = Some(m.model.clone());
        }
        if exif.software.is_none() && !m.software.is_empty() {
            exif.software = Some(m.software.clone());
        }
        if exif.lens_model.is_none() && !m.lens.is_empty() {
            exif.lens_model = Some(m.lens.clone());
        }
        if exif.iso.is_none() && m.iso_speed > 0.0 {
            exif.iso = Some(m.iso_speed.round() as u32);
        }
        if exif.f_number.is_none() && m.aperture > 0.0 {
            exif.f_number = Some(f64::from(m.aperture));
        }
        if exif.focal_length.is_none() && m.focal_length_mm > 0.0 {
            exif.focal_length = Some(f64::from(m.focal_length_mm));
        }

        Ok(PhotoMetadata {
            exif,
            iptc,
            culling,
        })
    }

    /// Recorded companion XMP sidecar path and BLAKE3 hash, if any.
    pub fn sidecar_info(&self, id: &PhotoId) -> Result<Option<(String, String)>> {
        let row: Option<(String, String)> = self
            .conn
            .query_row(
                "SELECT sidecar_path, sidecar_hash FROM photo_metadata WHERE photo_id = ?1",
                params![id.to_hex()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(map_sqlite)?;
        Ok(row.filter(|(p, _)| !p.is_empty()))
    }

    /// Update the recorded companion XMP sidecar path and BLAKE3 hash.
    pub fn set_sidecar_info(
        &mut self,
        id: &PhotoId,
        sidecar_path: &str,
        sidecar_hash: &str,
    ) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO photo_metadata (photo_id, sidecar_path, sidecar_hash, updated_at_unix)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(photo_id) DO UPDATE SET
                    sidecar_path = excluded.sidecar_path,
                    sidecar_hash = excluded.sidecar_hash,
                    updated_at_unix = excluded.updated_at_unix",
                params![id.to_hex(), sidecar_path, sidecar_hash, now_unix()],
            )
            .map_err(map_sqlite)?;
        Ok(())
    }

    /// List all smart collections, ordered by name.
    pub fn collections(&self) -> Result<Vec<Collection>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT collection_id, name, filter_json, sort_order, created_at_unix, updated_at_unix
                 FROM collections ORDER BY name",
            )
            .map_err(map_sqlite)?;
        let rows = stmt
            .query_map([], |r| {
                let id: i64 = r.get(0)?;
                let name: String = r.get(1)?;
                let filter_json: String = r.get(2)?;
                let sort_order: i64 = r.get(3)?;
                let created: i64 = r.get(4)?;
                let updated: i64 = r.get(5)?;
                Ok((id, name, filter_json, sort_order, created, updated))
            })
            .map_err(map_sqlite)?;
        let mut out = Vec::new();
        for r in rows {
            let (id, name, filter_json, sort_order, created, updated) = r.map_err(map_sqlite)?;
            let filter: PhotoFilter = serde_json::from_str(&filter_json).map_err(|e| {
                Error::Catalog(format!("collection {id} ({name:?}) has invalid filter JSON: {e}"))
            })?;
            let sort = match sort_order {
                0 => SortOrder::CaptureDateDesc,
                1 => SortOrder::CaptureDateAsc,
                2 => SortOrder::FileNameAsc,
                3 => SortOrder::ImportOrderAsc,
                4 => SortOrder::CameraAsc,
                5 => SortOrder::RatingDesc,
                6 => SortOrder::RatingAsc,
                7 => SortOrder::ColorLabelAsc,
                _ => SortOrder::CaptureDateDesc,
            };
            out.push(Collection {
                id,
                name,
                filter,
                sort,
                created_at_unix: created,
                updated_at_unix: updated,
            });
        }
        Ok(out)
    }

    fn validate_collection<'a>(name: &'a str, filter: &PhotoFilter) -> Result<&'a str> {
        let name = name.trim();
        if name.is_empty() || name.len() > 255 || name.contains(char::is_control) {
            return Err(Error::InvalidArgument("use a collection name of 1–255 UTF-8 bytes without control characters".into()));
        }
        if filter.min_rating.is_some_and(|n| n > 5) || filter.color_label.is_some_and(|n| n > 5)
            || filter.pick_flag.is_some_and(|n| !(-1..=1).contains(&n)) {
            return Err(Error::InvalidArgument("invalid collection rating, label or pick flag".into()));
        }
        Ok(name)
    }

    /// Create a new smart collection. Returns the new collection's ID.
    pub fn create_collection(&mut self, name: &str, filter: &PhotoFilter, sort: SortOrder) -> Result<i64> {
        let name = Self::validate_collection(name, filter)?;
        let filter_json = serde_json::to_string(filter).map_err(|e| Error::Catalog(e.to_string()))?;
        let sort_order = match sort {
            SortOrder::CaptureDateDesc => 0,
            SortOrder::CaptureDateAsc => 1,
            SortOrder::FileNameAsc => 2,
            SortOrder::ImportOrderAsc => 3,
            SortOrder::CameraAsc => 4,
            SortOrder::RatingDesc => 5,
            SortOrder::RatingAsc => 6,
            SortOrder::ColorLabelAsc => 7,
        };
        let now = now_unix();
        self.conn
            .execute(
                "INSERT INTO collections (name, filter_json, sort_order, created_at_unix, updated_at_unix)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![name, filter_json, sort_order, now, now],
            )
            .map_err(map_sqlite)?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Update an existing smart collection.
    pub fn update_collection(&mut self, id: i64, name: &str, filter: &PhotoFilter, sort: SortOrder) -> Result<()> {
        let name = Self::validate_collection(name, filter)?;
        let filter_json = serde_json::to_string(filter).map_err(|e| Error::Catalog(e.to_string()))?;
        let sort_order = match sort {
            SortOrder::CaptureDateDesc => 0,
            SortOrder::CaptureDateAsc => 1,
            SortOrder::FileNameAsc => 2,
            SortOrder::ImportOrderAsc => 3,
            SortOrder::CameraAsc => 4,
            SortOrder::RatingDesc => 5,
            SortOrder::RatingAsc => 6,
            SortOrder::ColorLabelAsc => 7,
        };
        let now = now_unix();
        let changed = self.conn
            .execute(
                "UPDATE collections SET name = ?1, filter_json = ?2, sort_order = ?3, updated_at_unix = ?4
                 WHERE collection_id = ?5",
                params![name, filter_json, sort_order, now, id],
            )
            .map_err(map_sqlite)?;
        if changed == 0 {
            return Err(Error::NotFound(format!("no collection with id {id}")));
        }
        Ok(())
    }

    /// Delete a smart collection.
    pub fn delete_collection(&mut self, id: i64) -> Result<()> {
        let changed = self.conn
            .execute("DELETE FROM collections WHERE collection_id = ?1", params![id])
            .map_err(map_sqlite)?;
        if changed == 0 {
            return Err(Error::NotFound(format!("no collection with id {id}")));
        }
        Ok(())
    }

    /// Remove a photo and, because of the `ON DELETE CASCADE`, its preview row. The
    /// preview payload is deleted from the asset directory too, so removing a photo does
    /// not leave orphaned bytes behind.
    pub fn delete_photo(&mut self, id: &PhotoId) -> Result<()> {
        let rel: Option<String> = self
            .conn
            .query_row(
                "SELECT relative_path FROM previews WHERE photo_id = ?1",
                params![id.to_hex()],
                |r| r.get(0),
            )
            .optional()
            .map_err(map_sqlite)?;
        let tx = self.conn.transaction().map_err(map_sqlite)?;
        tx.execute("DELETE FROM photos WHERE photo_id = ?1", params![id.to_hex()])
            .map_err(map_sqlite)?;
        tx.commit().map_err(map_sqlite)?;
        if let Some(rel) = rel {
            let p = self.asset_dir.join(rel);
            // A failure here is not fatal: the row is gone, so the bytes are unreachable
            // cache. Report it by leaving the file; a later sweep can collect it.
            let _ = fs::remove_file(p);
        }
        Ok(())
    }

    /// Store a preview payload in the asset directory and record it.
    ///
    /// The file is written first and the row second, inside a transaction: if the row
    /// cannot be written the payload is removed, so the asset directory never accumulates
    /// bytes the catalog does not know about.
    pub fn save_preview(
        &mut self,
        photo_id: &PhotoId,
        kind: &str,
        format: &str,
        width: u32,
        height: u32,
        bytes: &[u8],
        engine_version: &str,
    ) -> Result<PreviewRecord> {
        let hash = latent_core::hash_bytes(bytes);
        let extension = match format {
            "JPEG" => "jpg",
            _ => "bin",
        };
        let relative = format!("{photo_id}.{extension}");
        let absolute = self.asset_dir.join(&relative);

        fs::write(&absolute, bytes)
            .map_err(|e| Error::io(&absolute, format!("cannot write preview payload: {e}")))?;

        let now = now_unix();
        let record = PreviewRecord {
            photo_id: *photo_id,
            kind: kind.to_string(),
            format: format.to_string(),
            width,
            height,
            relative_path: relative.clone(),
            byte_size: bytes.len() as u64,
            content_hash: hash.as_hex().to_string(),
            created_at_unix: now,
            accessed_at_unix: now,
            engine_version: engine_version.to_string(),
        };

        let result = self.conn.execute(
            "INSERT INTO previews (photo_id, kind, format, width, height, relative_path,
                                    byte_size, content_hash, created_at_unix, accessed_at_unix,
                                    engine_version)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT(photo_id) DO UPDATE SET
                kind = excluded.kind, format = excluded.format, width = excluded.width,
                height = excluded.height, relative_path = excluded.relative_path,
                byte_size = excluded.byte_size, content_hash = excluded.content_hash,
                created_at_unix = excluded.created_at_unix,
                accessed_at_unix = excluded.accessed_at_unix,
                engine_version = excluded.engine_version",
            params![
                photo_id.to_hex(),
                record.kind,
                record.format,
                record.width as i64,
                record.height as i64,
                record.relative_path,
                record.byte_size as i64,
                record.content_hash,
                record.created_at_unix,
                record.accessed_at_unix,
                record.engine_version,
            ],
        );
        if let Err(e) = result {
            let _ = fs::remove_file(&absolute);
            return Err(map_sqlite(e));
        }
        Ok(record)
    }

    /// Preview metadata, if one is stored.
    pub fn preview(&self, photo_id: &PhotoId) -> Result<Option<PreviewRecord>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT photo_id, kind, format, width, height, relative_path, byte_size,
                        content_hash, created_at_unix, accessed_at_unix, engine_version
                   FROM previews WHERE photo_id = ?1",
            )
            .map_err(map_sqlite)?;
        stmt.query_row(params![photo_id.to_hex()], |row| {
            Ok(PreviewRecord {
                photo_id: parse_id(row.get::<_, String>(0)?)?,
                kind: row.get(1)?,
                format: row.get(2)?,
                width: row.get::<_, i64>(3)? as u32,
                height: row.get::<_, i64>(4)? as u32,
                relative_path: row.get(5)?,
                byte_size: row.get::<_, i64>(6)? as u64,
                content_hash: row.get(7)?,
                created_at_unix: row.get(8)?,
                accessed_at_unix: row.get(9)?,
                engine_version: row.get(10)?,
            })
        })
        .optional()
        .map_err(map_sqlite)
    }

    /// Load a preview payload. Returns `Ok(None)` when no row exists, and also when the
    /// row exists but the payload has gone missing from the asset directory — a cache miss
    /// is recoverable by re-extracting, and must not look like a catalog failure.
    ///
    /// Successful reads refresh `accessed_at_unix` so disk-cache eviction is LRU.
    pub fn load_preview(&self, photo_id: &PhotoId) -> Result<Option<Vec<u8>>> {
        let Some(record) = self.preview(photo_id)? else {
            return Ok(None);
        };
        let absolute = self.asset_dir.join(&record.relative_path);
        match fs::read(&absolute) {
            Ok(bytes) => {
                let actual = latent_core::hash_bytes(&bytes);
                if actual.as_hex() != record.content_hash {
                    return Err(Error::Catalog(format!(
                        "cached preview for {photo_id} does not match its recorded hash; \
                         the cache is corrupt and should be rebuilt"
                    )));
                }
                let _ = self.conn.execute(
                    "UPDATE previews SET accessed_at_unix = ?1 WHERE photo_id = ?2",
                    params![now_unix(), photo_id.to_hex()],
                );
                Ok(Some(bytes))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(Error::io(&absolute, e)),
        }
    }

    /// Remove one preview row and its payload. Missing payloads are ignored.
    pub fn delete_preview(&mut self, photo_id: &PhotoId) -> Result<()> {
        let rel: Option<String> = self
            .conn
            .query_row(
                "SELECT relative_path FROM previews WHERE photo_id = ?1",
                params![photo_id.to_hex()],
                |r| r.get(0),
            )
            .optional()
            .map_err(map_sqlite)?;
        self.conn
            .execute(
                "DELETE FROM previews WHERE photo_id = ?1",
                params![photo_id.to_hex()],
            )
            .map_err(map_sqlite)?;
        if let Some(rel) = rel {
            let _ = fs::remove_file(self.asset_dir.join(rel));
        }
        Ok(())
    }

    /// Evict least-recently-accessed preview payloads until the cache is at or under
    /// `max_bytes`. Returns how many previews were removed. Best-effort: a single payload
    /// larger than the limit is left in place rather than leaving the cache empty.
    pub fn enforce_disk_cache_limit(&mut self, max_bytes: u64) -> Result<usize> {
        if max_bytes == 0 {
            return Ok(0);
        }
        let mut evicted = 0usize;
        loop {
            let stats = self.cache_stats()?;
            if stats.bytes <= max_bytes {
                break;
            }
            if stats.rows <= 1 {
                // Keep the sole remaining entry even if it alone exceeds the limit.
                break;
            }
            let victim: Option<String> = self
                .conn
                .query_row(
                    "SELECT photo_id FROM previews
                      ORDER BY accessed_at_unix ASC, created_at_unix ASC, photo_id ASC
                      LIMIT 1",
                    [],
                    |r| r.get(0),
                )
                .optional()
                .map_err(map_sqlite)?;
            let Some(id_hex) = victim else {
                break;
            };
            let id = parse_id(id_hex).map_err(map_sqlite)?;
            self.delete_preview(&id)?;
            evicted += 1;
        }
        Ok(evicted)
    }

    /// Number of preview rows.
    pub fn preview_count(&self) -> Result<usize> {
        let n: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM previews", [], |r| r.get(0))
            .map_err(map_sqlite)?;
        Ok(n.max(0) as usize)
    }

    /// Most recent import-log entries, newest first.
    pub fn recent_imports(&self, limit: usize) -> Result<Vec<ImportLogEntry>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT file_path, outcome, photo_id, reason, imported_at_unix
                   FROM import_log ORDER BY id DESC LIMIT ?1",
            )
            .map_err(map_sqlite)?;
        let rows = stmt
            .query_map(params![limit as i64], |row| {
                Ok(ImportLogEntry {
                    file_path: PathBuf::from(row.get::<_, String>(0)?),
                    outcome: row.get(1)?,
                    photo_id: row.get(2)?,
                    reason: row.get(3)?,
                    imported_at_unix: row.get(4)?,
                })
            })
            .map_err(map_sqlite)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(map_sqlite)?);
        }
        Ok(out)
    }

    /// Migrations recorded in this database.
    pub fn applied_migrations(&self) -> Result<Vec<AppliedMigration>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT version, description, checksum, applied_at_unix
                   FROM schema_migrations ORDER BY version",
            )
            .map_err(map_sqlite)?;
        let rows = stmt
            .query_map([], |row| {
                Ok(AppliedMigration {
                    version: row.get(0)?,
                    description: row.get(1)?,
                    checksum: row.get(2)?,
                    applied_at_unix: row.get(3)?,
                })
            })
            .map_err(map_sqlite)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(map_sqlite)?);
        }
        Ok(out)
    }

    // ------------------------------------------------------------------
    // Legacy (phase 2) edits
    // ------------------------------------------------------------------
    //
    // Edits no longer live in the catalog. A photo's edit state and its undo timeline are
    // kept in the edit store (`sync.sqlite`, `latent_sync::ServerStore`) shared with the
    // sync endpoint, so the desktop, the CLI and the iPhone see one record
    // (docs/decisions/0006-one-edit-store.md). A catalog written by the phase-2 build still
    // holds its edits here (converted to `latent-edit/v1` documents by migration 3);
    // `latent_app::Library::open` imports them into the edit store once and then clears
    // them, so these two calls are the only edit access the catalog keeps.

    /// Phase-2 edit histories still held in this catalog, one per photo: every committed
    /// state oldest first, and the cursor (how many of them were applied, so an undone
    /// state stays redoable after the import).
    pub fn legacy_edit_histories(&self) -> Result<Vec<LegacyEditHistory>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT h.photo_id, h.revision, h.doc, COALESCE(e.revision, 0)
                   FROM edit_history h LEFT JOIN edits e ON e.photo_id = h.photo_id
                  ORDER BY h.photo_id, h.revision ASC",
            )
            .map_err(map_sqlite)?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?, row.get::<_, String>(2)?, row.get::<_, i64>(3)?))
            })
            .map_err(map_sqlite)?;
        let mut out: Vec<LegacyEditHistory> = Vec::new();
        for r in rows {
            let (photo, revision, doc, current_revision) = r.map_err(map_sqlite)?;
            let photo_id = PhotoId::parse(&photo)
                .ok_or_else(|| Error::UnreadableEdit(format!("edit history row for malformed photo id {photo}")))?;
            if out.last().map(|h| h.photo_id) != Some(photo_id) {
                out.push(LegacyEditHistory { photo_id, states: Vec::new(), cursor: 0 });
            }
            let h = out.last_mut().expect("just pushed");
            h.states.push(parse_edit_doc(&doc)?);
            if revision <= current_revision {
                h.cursor = h.states.len();
            }
        }
        Ok(out)
    }

    /// Remove a photo's phase-2 edit rows once the edit store holds them.
    pub fn clear_legacy_edits(&mut self, photo_id: &PhotoId) -> Result<()> {
        let tx = self.conn.transaction().map_err(map_sqlite)?;
        tx.execute("DELETE FROM edit_history WHERE photo_id = ?1", params![photo_id.to_hex()])
            .map_err(map_sqlite)?;
        tx.execute("DELETE FROM edits WHERE photo_id = ?1", params![photo_id.to_hex()])
            .map_err(map_sqlite)?;
        tx.commit().map_err(map_sqlite)?;
        Ok(())
    }

    // ------------------------------------------------------------------
    // Preferences and cache
    // ------------------------------------------------------------------

    /// Store a preference value. Keys are documented on `latent_app::Preferences`.
    pub fn set_preference(&mut self, key: &str, value: &str) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO preferences (key, value, updated_at_unix) VALUES (?1, ?2, ?3)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value,
                                                updated_at_unix = excluded.updated_at_unix",
                params![key, value, now_unix()],
            )
            .map_err(map_sqlite)?;
        Ok(())
    }

    /// Read a preference value.
    pub fn preference(&self, key: &str) -> Result<Option<String>> {
        self.conn
            .query_row("SELECT value FROM preferences WHERE key = ?1", params![key], |r| {
                r.get(0)
            })
            .optional()
            .map_err(map_sqlite)
    }

    /// All preferences, sorted by key, for the diagnostics panel.
    pub fn preferences(&self) -> Result<Vec<(String, String)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT key, value FROM preferences ORDER BY key")
            .map_err(map_sqlite)?;
        let rows = stmt
            .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))
            .map_err(map_sqlite)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(map_sqlite)?);
        }
        Ok(out)
    }

    /// Size of the disposable preview cache on disk.
    pub fn cache_stats(&self) -> Result<CacheStats> {
        let mut stats = CacheStats::default();
        let entries = std::fs::read_dir(&self.asset_dir).map_err(|e| {
            Error::io(&self.asset_dir, format!("cannot read the preview cache: {e}"))
        })?;
        for entry in entries {
            let entry = entry.map_err(|e| Error::io(&self.asset_dir, e))?;
            if let Ok(meta) = entry.metadata() {
                if meta.is_file() {
                    stats.files += 1;
                    stats.bytes += meta.len();
                }
            }
        }
        stats.rows = self.preview_count()?;
        Ok(stats)
    }

    /// Empty the disposable preview cache: rows and payloads together, in one transaction
    /// for the rows. A payload that cannot be removed is left for a later sweep; the row is
    /// gone either way, so the cache can never claim bytes it does not describe.
    pub fn clear_cache(&mut self) -> Result<CacheStats> {
        let before = self.cache_stats()?;
        let paths: Vec<PathBuf> = {
            let mut stmt = self
                .conn
                .prepare("SELECT relative_path FROM previews")
                .map_err(map_sqlite)?;
            let rows = stmt
                .query_map([], |row| Ok(PathBuf::from(row.get::<_, String>(0)?)))
                .map_err(map_sqlite)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r.map_err(map_sqlite)?);
            }
            out
        };
        let tx = self.conn.transaction().map_err(map_sqlite)?;
        tx.execute("DELETE FROM previews", []).map_err(map_sqlite)?;
        tx.commit().map_err(map_sqlite)?;
        for rel in paths {
            let _ = std::fs::remove_file(self.asset_dir.join(rel));
        }
        Ok(before)
    }

    /// Check the database and the migration history for damage.
    pub fn integrity_check(&self) -> Result<IntegrityReport> {
        let integrity_check: String = self
            .conn
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .map_err(map_sqlite)?;

        let mut fk_stmt = self
            .conn
            .prepare("PRAGMA foreign_key_check")
            .map_err(map_sqlite)?;
        let fk_rows = fk_stmt.query_map([], |_| Ok(())).map_err(map_sqlite)?;
        let foreign_key_violations = fk_rows.count();

        let applied = self.applied_migrations()?;
        let mut checksum_mismatches = Vec::new();
        for a in &applied {
            if let Some(m) = schema::MIGRATIONS.iter().find(|m| m.version == a.version) {
                if schema::checksum(m.sql) != a.checksum {
                    checksum_mismatches.push(a.version);
                }
            }
        }

        Ok(IntegrityReport {
            integrity_check,
            foreign_key_violations,
            checksum_mismatches,
            schema_version: self.schema_version,
            photo_count: self.photo_count()?,
            preview_count: self.preview_count()?,
        })
    }

    /// Write a transactionally consistent, self-contained SQLite snapshot of the catalog
    /// to `dest` using `VACUUM INTO`.
    ///
    /// Safe while the catalog is open in WAL mode: the resulting file needs no `-wal` or
    /// `-shm` sidecars and never overwrites an existing file.
    pub fn snapshot_to(&self, dest: &Path) -> Result<()> {
        if dest.exists() {
            return Err(Error::Io {
                path: dest.to_path_buf(),
                detail: "snapshot destination already exists; refusing to overwrite".into(),
            });
        }
        if let Some(parent) = dest.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|e| Error::io(parent, e))?;
            }
        }
        let dest_str = dest.to_str().ok_or_else(|| {
            Error::InvalidArgument(format!("snapshot path {} is not valid UTF-8", dest.display()))
        })?;
        self.conn
            .execute("VACUUM INTO ?1", params![dest_str])
            .map_err(map_sqlite)?;
        Ok(())
    }

    /// Verify a catalog SQLite file on disk read-only (without running migrations or
    /// modifying the file). Used to validate backups before accepting or restoring them.
    pub fn verify_file_integrity(path: &Path) -> Result<IntegrityReport> {
        if !path.is_file() {
            return Err(Error::io(path, "catalog file does not exist"));
        }
        let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
            | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(path, flags).map_err(map_sqlite)?;

        let integrity_check: String = conn
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .map_err(map_sqlite)?;

        let mut fk_stmt = conn
            .prepare("PRAGMA foreign_key_check")
            .map_err(map_sqlite)?;
        let fk_rows = fk_stmt.query_map([], |_| Ok(())).map_err(map_sqlite)?;
        let foreign_key_violations = fk_rows.count();

        let schema_version: i64 = conn
            .query_row(
                "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
                [],
                |r| r.get(0),
            )
            .map_err(map_sqlite)?;

        let mut mig_stmt = conn
            .prepare("SELECT version, checksum FROM schema_migrations ORDER BY version ASC")
            .map_err(map_sqlite)?;
        let mig_rows = mig_stmt
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
            .map_err(map_sqlite)?;
        let mut checksum_mismatches = Vec::new();
        for row in mig_rows {
            let (version, checksum) = row.map_err(map_sqlite)?;
            if let Some(m) = schema::MIGRATIONS.iter().find(|m| m.version == version) {
                if schema::checksum(m.sql) != checksum {
                    checksum_mismatches.push(version);
                }
            }
        }

        let photo_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM photos", [], |r| r.get(0))
            .map_err(map_sqlite)?;
        let preview_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM previews", [], |r| r.get(0))
            .map_err(map_sqlite)?;

        Ok(IntegrityReport {
            integrity_check,
            foreign_key_violations,
            checksum_mismatches,
            schema_version,
            photo_count: photo_count.max(0) as usize,
            preview_count: preview_count.max(0) as usize,
        })
    }
}

/// Deterministically derive a catalog key from its path, so photo ids stay stable across
/// reopens but differ between two catalogs.
fn catalog_key_for(path: &Path) -> String {
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let hex = blake3::hash(canonical.to_string_lossy().as_bytes())
        .to_hex()
        .to_string();
    hex[..16].to_string()
}

// A symlink or another spelling of the same path is not a distinct copy.
fn matching_alias(conn: &Connection, path: &Path, hash: &str, exclude: &str) -> Result<Option<String>> {
    let mut stmt = conn.prepare(
        "SELECT photo_id, file_path FROM photos WHERE content_hash=?1 AND photo_id!=?2 AND copy_index=0"
    ).map_err(map_sqlite)?;
    let mut rows = stmt.query(params![hash, exclude]).map_err(map_sqlite)?;
    let target = std::cell::LazyCell::new(|| path.canonicalize().ok());
    while let Some(row) = rows.next().map_err(map_sqlite)? {
        let stored: String = row.get(1).map_err(map_sqlite)?;
        if target.is_some() && Path::new(&stored).canonicalize().ok() == *target {
            return row.get(0).map(Some).map_err(map_sqlite);
        }
    }
    Ok(None)
}

fn log_import_tx(
    tx: &Transaction<'_>,
    path: &str,
    outcome: &str,
    photo_id: Option<&str>,
    reason: &str,
) -> Result<()> {
    tx.execute(
        "INSERT INTO import_log (file_path, outcome, photo_id, reason, imported_at_unix)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![path, outcome, photo_id, reason, now_unix()],
    )
    .map_err(map_sqlite)?;
    Ok(())
}

fn map_sqlite(e: rusqlite::Error) -> Error {
    Error::Catalog(e.to_string())
}

fn parse_id(s: String) -> rusqlite::Result<PhotoId> {
    PhotoId::parse(&s).ok_or_else(|| {
        rusqlite::Error::FromSqlConversionFailure(
            0,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("{s:?} is not a valid photo id"),
            )),
        )
    })
}

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Store a float only when it carries information. LibRaw reports 0.0 for "not recorded",
/// and writing that as a real ISO of 0 would be a lie the UI would then display.
fn positive_f64(v: f32) -> Option<f64> {
    if v.is_finite() && v > 0.0 {
        Some(f64::from(v))
    } else {
        None
    }
}

/// Parse a stored `latent-edit/v1` document. A document this build cannot read is a hard
/// error rather than a silent identity edit: rendering "no adjustments" over a photograph
/// someone adjusted would destroy work without saying so.
fn parse_edit_doc(doc: &str) -> Result<EditParams> {
    EditParams::from_json(doc).map_err(|e| Error::UnreadableEdit(e.to_string()))
}

fn row_to_photo(row: &Row<'_>) -> rusqlite::Result<PhotoRecord> {
    let import_mode_raw: String = row.get(6)?;
    let import_mode = ImportMode::parse(&import_mode_raw).ok_or_else(|| {
        rusqlite::Error::FromSqlConversionFailure(
            6,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("unknown import mode {import_mode_raw:?}"),
            )),
        )
    })?;
    let i = |idx: usize| -> rusqlite::Result<i64> { row.get(idx) };
    let u = |idx: usize| -> rusqlite::Result<u32> { Ok(row.get::<_, i64>(idx)? as u32) };
    let optf = |idx: usize| -> rusqlite::Result<f32> {
        Ok(row.get::<_, Option<f64>>(idx)?.map(|v| v as f32).unwrap_or(0.0))
    };

    Ok(PhotoRecord {
        photo_id: parse_id(row.get(0)?)?,
        content_hash: row.get(1)?,
        file_path: PathBuf::from(row.get::<_, String>(2)?),
        file_name: row.get(3)?,
        file_size: i(4)? as u64,
        file_mtime_unix: row.get(5)?,
        import_mode,
        imported_at_unix: i(7)?,
        online: i(8)? != 0,
        last_checked_unix: row.get(9)?,
        metadata: SourceMetadata {
            make: row.get(10)?,
            model: row.get(11)?,
            normalized_make: row.get(12)?,
            normalized_model: row.get(13)?,
            software: row.get(14)?,
            lens: row.get(15)?,
            iso_speed: optf(16)?,
            shutter_seconds: optf(17)?,
            aperture: optf(18)?,
            focal_length_mm: optf(19)?,
            timestamp_unix: row.get(20)?,
            width: u(21)?,
            height: u(22)?,
            raw_width: u(23)?,
            raw_height: u(24)?,
            colors: u(25)?,
            raw_bits: u(26)?,
            black_level: u(27)?,
            white_level: u(28)?,
            flip: u(30)?,
            dng_version: u(31)?,
            decoder: row.get(32)?,
            filters: u(33)?,
            colour_order: row.get(34)?,
        },
        data_maximum: u(29)?,
        raw_count: u(35)?,
        is_foveon: i(36)? != 0,
        cam_xyz: row.get(37)?,
        engine_version: row.get(38)?,
        rating: u(39)? as u8,
        color_label: u(40)? as u8,
        pick_flag: i(41)? as i8,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A catalog in a throwaway directory, removed when the guard drops.
    struct TempCatalog {
        dir: PathBuf,
        catalog: Catalog,
    }

    impl TempCatalog {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "latent-catalog-test-{}-{tag}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            let catalog = Catalog::open(&dir.join("test.latent"), &dir.join("assets"))
                .expect("catalog opens");
            TempCatalog { dir, catalog }
        }

        fn memory(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "latent-catalog-mem-{}-{tag}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            let catalog = Catalog::open_in_memory(&dir.join("assets")).expect("catalog opens");
            TempCatalog { dir, catalog }
        }
    }

    impl Drop for TempCatalog {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn input<'a>(
        path: &'a Path,
        hash: &'a ContentHash,
        metadata: &'a SourceMetadata,
    ) -> PhotoInput<'a> {
        PhotoInput {
            path,
            file_size: 1234,
            file_mtime_unix: Some(1_700_000_000),
            import_mode: ImportMode::AddInPlace,
            content_hash: hash,
            metadata,
            data_maximum: 16000,
            raw_count: 1,
            is_foveon: false,
            cam_xyz: "1 0 0 0 1 0 0 0 1".to_string(),
            engine_version: ENGINE_VERSION,
        }
    }

    fn meta(model: &str) -> SourceMetadata {
        SourceMetadata {
            make: "Latent".into(),
            model: model.into(),
            width: 100,
            height: 50,
            iso_speed: 200.0,
            ..Default::default()
        }
    }

    #[test]
    fn opening_a_new_catalog_runs_the_migrations() {
        let t = TempCatalog::new("fresh");
        assert_eq!(t.catalog.schema_version(), CURRENT_SCHEMA_VERSION);
        let applied = t.catalog.applied_migrations().unwrap();
        assert_eq!(applied.len(), schema::MIGRATIONS.len());
        assert_eq!(applied[0].version, 1);
        assert_eq!(applied[0].checksum, schema::checksum(schema::MIGRATIONS[0].sql));
        assert_eq!(t.catalog.photo_count().unwrap(), 0);
    }

    #[test]
    fn reopening_is_idempotent_and_does_not_reapply_migrations() {
        let dir = std::env::temp_dir().join(format!("latent-catalog-reopen-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let db = dir.join("test.latent");
        let assets = dir.join("assets");

        {
            let mut c = Catalog::open(&db, &assets).unwrap();
            let hash = ContentHash::from_hex("aa".repeat(32));
            c.insert_photo(&input(Path::new("/photos/a.dng"), &hash, &meta("A")))
                .unwrap();
            assert_eq!(c.photo_count().unwrap(), 1);
        }
        {
            let c = Catalog::open(&db, &assets).unwrap();
            assert_eq!(c.schema_version(), CURRENT_SCHEMA_VERSION);
            assert_eq!(c.photo_count().unwrap(), 1, "the photo must survive a reopen");
            assert_eq!(c.applied_migrations().unwrap().len(), schema::MIGRATIONS.len());
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn inserting_a_photo_round_trips_every_field() {
        let mut t = TempCatalog::memory("roundtrip");
        let path = Path::new("/Volumes/Photos/2026/IMG_0001.DNG");
        let hash = ContentHash::from_hex("bb".repeat(32));
        let m = meta("Synthetic Test Camera");
        let decision = t.catalog.insert_photo(&input(path, &hash, &m)).unwrap();
        let ImportDecision::Inserted(id) = decision else {
            panic!("expected an insert, got {decision:?}");
        };

        let got = t.catalog.photo(&id).unwrap().expect("row exists");
        assert_eq!(got.photo_id, id);
        assert_eq!(got.content_hash, hash.as_hex());
        assert_eq!(got.file_path, path);
        assert_eq!(got.file_name, "IMG_0001.DNG");
        assert_eq!(got.file_size, 1234);
        assert_eq!(got.file_mtime_unix, Some(1_700_000_000));
        assert_eq!(got.import_mode, ImportMode::AddInPlace);
        assert!(got.online);
        assert_eq!(got.metadata.model, "Synthetic Test Camera");
        assert_eq!(got.metadata.width, 100);
        assert_eq!(got.metadata.height, 50);
        assert_eq!(got.metadata.iso_speed, 200.0);
        assert_eq!(got.data_maximum, 16000);
        assert_eq!(got.cam_xyz, "1 0 0 0 1 0 0 0 1");
        assert_eq!(got.engine_version, ENGINE_VERSION);
        assert!(got.imported_at_unix > 1_600_000_000);

        let by_path = t.catalog.photo_by_path(path).unwrap().expect("found by path");
        assert_eq!(by_path.photo_id, id);
    }

    #[test]
    fn zero_valued_exif_is_stored_as_null_not_as_a_real_zero() {
        let mut t = TempCatalog::memory("nulls");
        let hash = ContentHash::from_hex("cc".repeat(32));
        let m = SourceMetadata {
            model: "NoExif".into(),
            ..Default::default()
        };
        let decision = t
            .catalog
            .insert_photo(&input(Path::new("/a.dng"), &hash, &m))
            .unwrap();
        let ImportDecision::Inserted(id) = decision else {
            panic!("expected insert");
        };
        let got = t.catalog.photo(&id).unwrap().unwrap();
        // A shutter speed of 0 is not a thing; it must come back as 0.0 via NULL, and the
        // column must genuinely be NULL so a future query can distinguish "unknown".
        assert_eq!(got.metadata.shutter_seconds, 0.0);
        assert_eq!(got.metadata.timestamp_unix, None);
        let null_count: i64 = t
            .catalog
            .conn
            .query_row(
                "SELECT COUNT(*) FROM photos WHERE shutter_seconds IS NULL AND captured_at_unix IS NULL",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(null_count, 1);
    }

    #[test]
    fn the_same_path_twice_is_a_duplicate_and_writes_nothing() {
        let mut t = TempCatalog::memory("dup-path");
        let path = Path::new("/photos/a.dng");
        let hash = ContentHash::from_hex("dd".repeat(32));
        let m = meta("A");
        t.catalog.insert_photo(&input(path, &hash, &m)).unwrap();
        let second = t.catalog.insert_photo(&input(path, &hash, &m)).unwrap();
        match second {
            ImportDecision::DuplicatePath { photo_id } => {
                assert_eq!(photo_id, t.catalog.photo_id_for(&hash, path));
            }
            other => panic!("expected DuplicatePath, got {other:?}"),
        }
        assert_eq!(t.catalog.photo_count().unwrap(), 1);
    }

    #[test]
    fn identical_bytes_at_a_different_path_are_detected_not_duplicated() {
        let mut t = TempCatalog::memory("dup-content");
        let hash = ContentHash::from_hex("ee".repeat(32));
        let m = meta("A");
        let first = Path::new("/drive1/a.dng");
        let second = Path::new("/drive2/backup/a.dng");
        t.catalog.insert_photo(&input(first, &hash, &m)).unwrap();
        match t.catalog.insert_photo(&input(second, &hash, &m)).unwrap() {
            ImportDecision::DuplicateContent { existing_path, .. } => {
                assert_eq!(existing_path, first);
            }
            other => panic!("expected DuplicateContent, got {other:?}"),
        }
        assert_eq!(t.catalog.photo_count().unwrap(), 1, "a copy must not add a row");
    }

    #[test]
    fn photo_ids_are_namespaced_by_catalog() {
        let a = TempCatalog::memory("ns-a");
        let b = TempCatalog::memory("ns-b");
        let hash = ContentHash::from_hex("11".repeat(32));
        let path = Path::new("/same/path.dng");
        assert_ne!(
            a.catalog.photo_id_for(&hash, path),
            b.catalog.photo_id_for(&hash, path),
            "two catalogs must not share ids, or a merge would collide"
        );
        // And a single catalog is stable.
        assert_eq!(
            a.catalog.photo_id_for(&hash, path),
            a.catalog.photo_id_for(&hash, path)
        );
    }

    #[test]
    fn a_failure_is_logged_with_the_reason() {
        let mut t = TempCatalog::memory("failure-log");
        t.catalog
            .log_import_failure(Path::new("/photos/notes.txt"), "not a RAW file")
            .unwrap();
        let log = t.catalog.recent_imports(10).unwrap();
        assert_eq!(log.len(), 1);
        assert_eq!(log[0].outcome, "failed");
        assert_eq!(log[0].reason, "not a RAW file");
        assert_eq!(log[0].photo_id, None);
        assert_eq!(t.catalog.photo_count().unwrap(), 0);
    }

    #[test]
    fn a_successful_insert_is_logged_in_the_same_transaction() {
        let mut t = TempCatalog::memory("insert-log");
        let hash = ContentHash::from_hex("22".repeat(32));
        let path = Path::new("/photos/a.dng");
        t.catalog
            .insert_photo(&input(path, &hash, &meta("A")))
            .unwrap();
        let log = t.catalog.recent_imports(10).unwrap();
        assert_eq!(log.len(), 1);
        assert_eq!(log[0].outcome, "imported");
        let expected_id = t.catalog.photo_id_for(&hash, path).to_hex();
        assert_eq!(log[0].photo_id.as_deref(), Some(expected_id.as_str()));
    }

    #[test]
    fn previews_are_written_to_the_asset_directory_not_the_database() {
        let mut t = TempCatalog::memory("preview");
        let hash = ContentHash::from_hex("33".repeat(32));
        let path = Path::new("/photos/a.dng");
        let ImportDecision::Inserted(id) = t
            .catalog
            .insert_photo(&input(path, &hash, &meta("A")))
            .unwrap()
        else {
            panic!("expected insert");
        };

        let payload = b"\xff\xd8\xff\xe0fakejpegpayload".to_vec();
        let rec = t
            .catalog
            .save_preview(&id, "embedded-camera-preview", "JPEG", 160, 120, &payload, ENGINE_VERSION)
            .unwrap();
        assert_eq!(rec.width, 160);
        assert!(rec.relative_path.ends_with(".jpg"));

        let on_disk = t.catalog.asset_dir().join(&rec.relative_path);
        assert!(on_disk.exists(), "payload must be a real file in the asset dir");
        assert_eq!(fs::read(&on_disk).unwrap(), payload);

        let loaded = t.catalog.load_preview(&id).unwrap().expect("preview loads");
        assert_eq!(loaded, payload);
        assert_eq!(t.catalog.preview_count().unwrap(), 1);
    }

    #[test]
    fn a_preview_of_an_unknown_photo_is_rejected_by_the_foreign_key() {
        let mut t = TempCatalog::memory("preview-fk");
        let orphan = PhotoId::derive("x", "y", Path::new("/z"));
        let err = t
            .catalog
            .save_preview(&orphan, "embedded-camera-preview", "JPEG", 1, 1, b"x", ENGINE_VERSION)
            .unwrap_err();
        assert!(
            err.to_string().contains("FOREIGN KEY"),
            "expected a foreign-key failure, got: {err}"
        );
        // And the payload must not be left behind in the asset directory.
        assert!(
            !t.catalog.asset_dir().join(format!("{orphan}.jpg")).exists(),
            "a failed preview write left an orphaned file"
        );
    }

    #[test]
    fn a_missing_preview_payload_is_a_cache_miss_not_an_error() {
        let mut t = TempCatalog::memory("preview-missing");
        let hash = ContentHash::from_hex("44".repeat(32));
        let ImportDecision::Inserted(id) = t
            .catalog
            .insert_photo(&input(Path::new("/a.dng"), &hash, &meta("A")))
            .unwrap()
        else {
            panic!("expected insert");
        };
        let rec = t
            .catalog
            .save_preview(&id, "embedded-camera-preview", "JPEG", 4, 4, b"data", ENGINE_VERSION)
            .unwrap();
        fs::remove_file(t.catalog.asset_dir().join(&rec.relative_path)).unwrap();
        assert_eq!(
            t.catalog.load_preview(&id).unwrap(),
            None,
            "a deleted cache file must be reported as a miss so it can be rebuilt"
        );
        // The photo itself is unaffected.
        assert_eq!(t.catalog.photo_count().unwrap(), 1);
    }

    #[test]
    fn deleting_a_photo_cascades_to_its_preview_row_and_payload() {
        let mut t = TempCatalog::memory("delete");
        let hash = ContentHash::from_hex("55".repeat(32));
        let ImportDecision::Inserted(id) = t
            .catalog
            .insert_photo(&input(Path::new("/a.dng"), &hash, &meta("A")))
            .unwrap()
        else {
            panic!("expected insert");
        };
        let rec = t
            .catalog
            .save_preview(&id, "embedded-camera-preview", "JPEG", 4, 4, b"data", ENGINE_VERSION)
            .unwrap();
        let payload = t.catalog.asset_dir().join(&rec.relative_path);
        assert!(payload.exists());

        t.catalog.delete_photo(&id).unwrap();
        assert_eq!(t.catalog.photo_count().unwrap(), 0);
        assert_eq!(t.catalog.preview_count().unwrap(), 0);
        assert!(!payload.exists(), "the payload must be removed too");
    }

    #[test]
    fn sorting_orders_are_all_distinct_and_stable() {
        let mut t = TempCatalog::memory("sort");
        let specs = [
            ("/a.dng", "B-camera", Some(1_000i64), "aaa.dng"),
            ("/b.dng", "A-camera", Some(3_000), "bbb.dng"),
            ("/c.dng", "A-camera", None, "ccc.dng"),
        ];
        for (i, (path, model, captured, _)) in specs.iter().enumerate() {
            let hash = ContentHash::from_hex(format!("{:0>64}", i));
            let mut m = meta(model);
            m.timestamp_unix = *captured;
            t.catalog
                .insert_photo(&input(Path::new(path), &hash, &m))
                .unwrap();
        }

        let names = |sort: SortOrder| -> Vec<String> {
            t.catalog
                .photos(sort)
                .unwrap()
                .into_iter()
                .map(|p| p.file_name)
                .collect()
        };

        assert_eq!(
            names(SortOrder::CaptureDateDesc),
            vec!["b.dng", "a.dng", "c.dng"],
            "newest capture first, and a photo with no capture time sorts last"
        );
        assert_eq!(
            names(SortOrder::CaptureDateAsc),
            vec!["a.dng", "b.dng", "c.dng"]
        );
        assert_eq!(
            names(SortOrder::FileNameAsc),
            vec!["a.dng", "b.dng", "c.dng"]
        );
        assert_eq!(
            names(SortOrder::ImportOrderAsc),
            vec!["a.dng", "b.dng", "c.dng"]
        );
        // /a.dng is the B-camera shot; /b.dng and /c.dng are A-camera. Within A-camera,
        // b.dng has a capture time and c.dng does not, so c.dng sorts last.
        assert_eq!(
            names(SortOrder::CameraAsc),
            vec!["b.dng", "c.dng", "a.dng"],
            "A-camera first (capture time before unknown), then B-camera"
        );
    }

    #[test]
    fn filtering_by_rating_label_and_pick_flag() {
        let mut t = TempCatalog::memory("filter");
        let mut ids = Vec::new();
        for i in 0..5 {
            let hash = ContentHash::from_hex(format!("{:0>64}", i));
            let ImportDecision::Inserted(id) = t
                .catalog
                .insert_photo(&input(Path::new(&format!("/{}.dng", i)), &hash, &meta("A")))
                .unwrap()
            else {
                panic!("expected insert");
            };
            ids.push(id);
        }
        // Set up varied metadata
        t.catalog.set_rating(&ids[0], 5).unwrap();
        t.catalog.set_rating(&ids[1], 3).unwrap();
        t.catalog.set_rating(&ids[2], 1).unwrap();
        t.catalog.set_color_label(&ids[0], 2).unwrap(); // orange
        t.catalog.set_color_label(&ids[3], 4).unwrap(); // green
        t.catalog.set_pick_flag(&ids[4], -1).unwrap(); // reject
        t.catalog.set_pick_flag(&ids[1], 1).unwrap(); // pick

        // Filter by min rating
        let f = PhotoFilter { min_rating: Some(3), ..Default::default() };
        let result = t.catalog.photos_filtered(SortOrder::RatingDesc, &f).unwrap();
        assert_eq!(result.len(), 2);
        assert_eq!(result[0].rating, 5);
        assert_eq!(result[1].rating, 3);

        // Filter by color label
        let f = PhotoFilter { color_label: Some(2), ..Default::default() };
        let result = t.catalog.photos_filtered(SortOrder::FileNameAsc, &f).unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].file_name, "0.dng");

        // Filter by pick flag
        let f = PhotoFilter { pick_flag: Some(1), ..Default::default() };
        let result = t.catalog.photos_filtered(SortOrder::FileNameAsc, &f).unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].file_name, "1.dng");

        // Exclude rejected
        let f = PhotoFilter { exclude_rejected: true, ..Default::default() };
        let result = t.catalog.photos_filtered(SortOrder::FileNameAsc, &f).unwrap();
        assert_eq!(result.len(), 4);
        assert!(result.iter().all(|p| p.pick_flag != -1));

        // Combined filters
        let f = PhotoFilter { min_rating: Some(1), exclude_rejected: true, ..Default::default() };
        let result = t.catalog.photos_filtered(SortOrder::RatingDesc, &f).unwrap();
        assert_eq!(result.len(), 3); // ids[0], ids[1], ids[2] — not ids[3] (unrated) or ids[4] (rejected)

        // Empty filter returns all
        let f = PhotoFilter::default();
        let result = t.catalog.photos_filtered(SortOrder::FileNameAsc, &f).unwrap();
        assert_eq!(result.len(), 5);
    }

    #[test]
    fn filtering_by_keywords() {
        let mut t = TempCatalog::memory("filter-kw");
        let mut ids = Vec::new();
        for i in 0..3 {
            let hash = ContentHash::from_hex(format!("{:0>64}", i));
            let ImportDecision::Inserted(id) = t
                .catalog
                .insert_photo(&input(Path::new(&format!("/{}.dng", i)), &hash, &meta("A")))
                .unwrap()
            else {
                panic!("expected insert");
            };
            ids.push(id);
        }
        t.catalog.add_keyword(&ids[0], "landscape").unwrap();
        t.catalog.add_keyword(&ids[0], "sunset").unwrap();
        t.catalog.add_keyword(&ids[1], "portrait").unwrap();
        t.catalog.add_keyword(&ids[2], "landscape").unwrap();

        // Filter by single keyword
        let f = PhotoFilter { any_keyword: vec!["landscape".to_string()], ..Default::default() };
        let result = t.catalog.photos_filtered(SortOrder::FileNameAsc, &f).unwrap();
        assert_eq!(result.len(), 2);
        assert_eq!(result[0].file_name, "0.dng");
        assert_eq!(result[1].file_name, "2.dng");

        // Filter by multiple keywords (OR)
        let f = PhotoFilter { any_keyword: vec!["sunset".to_string(), "portrait".to_string()], ..Default::default() };
        let result = t.catalog.photos_filtered(SortOrder::FileNameAsc, &f).unwrap();
        assert_eq!(result.len(), 2);
        assert_eq!(result[0].file_name, "0.dng");
        assert_eq!(result[1].file_name, "1.dng");

        // Case-insensitive
        let f = PhotoFilter { any_keyword: vec!["LANDSCAPE".to_string()], ..Default::default() };
        let result = t.catalog.photos_filtered(SortOrder::FileNameAsc, &f).unwrap();
        assert_eq!(result.len(), 2);
    }

    #[test]
    fn filtering_by_search_text() {
        let mut t = TempCatalog::memory("filter-search");
        let mut ids = Vec::new();
        for i in 0..4 {
            let hash = ContentHash::from_hex(format!("{:0>64}", i));
            let mut m = meta(if i < 2 { "Canon" } else { "Nikon" });
            m.make = if i < 2 { "Canon".to_string() } else { "Nikon".to_string() };
            m.model = if i < 2 { "EOS R5".to_string() } else { "Z9".to_string() };
            let ImportDecision::Inserted(id) = t
                .catalog
                .insert_photo(&input(Path::new(&format!("/photo_{}.dng", i)), &hash, &m))
                .unwrap()
            else {
                panic!("expected insert");
            };
            ids.push(id);
        }
        t.catalog.add_keyword(&ids[0], "vacation").unwrap();
        t.catalog.add_keyword(&ids[2], "studio").unwrap();

        // Search by filename
        let f = PhotoFilter { search_text: Some("photo_1".to_string()), ..Default::default() };
        let result = t.catalog.photos_filtered(SortOrder::FileNameAsc, &f).unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].file_name, "photo_1.dng");

        // Search by camera make even when the model string does not contain it
        let f = PhotoFilter { search_text: Some("Canon".to_string()), ..Default::default() };
        let result = t.catalog.photos_filtered(SortOrder::FileNameAsc, &f).unwrap();
        assert_eq!(result.len(), 2);
        assert_eq!(result[0].file_name, "photo_0.dng");
        assert_eq!(result[1].file_name, "photo_1.dng");

        // A literal % is not a wildcard.
        let f = PhotoFilter { search_text: Some("%".to_string()), ..Default::default() };
        assert!(t.catalog.photos_filtered(SortOrder::FileNameAsc, &f).unwrap().is_empty());

        // Search by keyword
        let f = PhotoFilter { search_text: Some("vacation".to_string()), ..Default::default() };
        let result = t.catalog.photos_filtered(SortOrder::FileNameAsc, &f).unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].file_name, "photo_0.dng");

        // Case-insensitive search
        let f = PhotoFilter { search_text: Some("NIKON".to_string()), ..Default::default() };
        let result = t.catalog.photos_filtered(SortOrder::FileNameAsc, &f).unwrap();
        assert_eq!(result.len(), 2);

        // Partial match
        let f = PhotoFilter { search_text: Some("oto_2".to_string()), ..Default::default() };
        let result = t.catalog.photos_filtered(SortOrder::FileNameAsc, &f).unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].file_name, "photo_2.dng");

        // Empty search returns all
        let f = PhotoFilter { search_text: Some("".to_string()), ..Default::default() };
        let result = t.catalog.photos_filtered(SortOrder::FileNameAsc, &f).unwrap();
        assert_eq!(result.len(), 4);

        // No match
        let f = PhotoFilter { search_text: Some("nonexistent".to_string()), ..Default::default() };
        let result = t.catalog.photos_filtered(SortOrder::FileNameAsc, &f).unwrap();
        assert_eq!(result.len(), 0);
    }

    #[test]
    fn partial_filters_and_unknown_library_ids() {
        let mut t = TempCatalog::memory("partial-filter");
        let filter: PhotoFilter = serde_json::from_str(r#"{"min_rating":3}"#).unwrap();
        assert_eq!(filter.min_rating, Some(3));
        assert!(filter.any_keyword.is_empty() && !filter.exclude_rejected);
        assert!(t.catalog.set_rating(&PhotoId::parse(&"0".repeat(32)).unwrap(), 1).is_err());
        assert!(t.catalog.update_collection(999, "missing", &filter, SortOrder::default()).is_err());
        assert!(t.catalog.delete_collection(999).is_err());
        assert!(t.catalog.create_collection("  ", &filter, SortOrder::default()).is_err());
    }

    #[test]
    fn smart_collections_round_trip() {
        let mut t = TempCatalog::memory("collections");
        
        // Create a collection
        let filter = PhotoFilter {
            min_rating: Some(3),
            exclude_rejected: true,
            ..Default::default()
        };
        let id = t.catalog.create_collection("Favorites", &filter, SortOrder::RatingDesc).unwrap();
        assert!(id > 0);
        
        // List collections
        let collections = t.catalog.collections().unwrap();
        assert_eq!(collections.len(), 1);
        assert_eq!(collections[0].name, "Favorites");
        assert_eq!(collections[0].filter.min_rating, Some(3));
        assert_eq!(collections[0].filter.exclude_rejected, true);
        assert_eq!(collections[0].sort, SortOrder::RatingDesc);
        
        // Update the collection
        let new_filter = PhotoFilter {
            min_rating: Some(4),
            ..Default::default()
        };
        t.catalog.update_collection(id, "Best Shots", &new_filter, SortOrder::CaptureDateDesc).unwrap();
        
        let collections = t.catalog.collections().unwrap();
        assert_eq!(collections.len(), 1);
        assert_eq!(collections[0].name, "Best Shots");
        assert_eq!(collections[0].filter.min_rating, Some(4));
        assert_eq!(collections[0].sort, SortOrder::CaptureDateDesc);
        
        // Delete the collection
        t.catalog.delete_collection(id).unwrap();
        let collections = t.catalog.collections().unwrap();
        assert_eq!(collections.len(), 0);
    }

    #[test]
    fn duplicate_detection_finds_photos_with_same_content() {
        let mut t = TempCatalog::memory("duplicates");
        
        let hash = ContentHash::from_hex("aa".repeat(32));
        let mut add = |path: &str, hash: &ContentHash| {
            let decision = t.catalog.insert_photo_with_duplicates(&input(Path::new(path), hash, &meta("A")), true).unwrap();
            let ImportDecision::Inserted(id) = decision else { panic!("expected insert") };
            id
        };
        let id1 = add("/a.dng", &hash);
        let id2 = add("/b.dng", &hash);
        let id3 = add("/c.dng", &ContentHash::from_hex("cc".repeat(32)));
        assert!(t.catalog.choose_keeper(&id3).is_err());
        t.catalog.choose_keeper(&id1).unwrap();
        t.catalog.choose_keeper(&id2).unwrap();
        assert!(!t.catalog.is_keeper(&id1).unwrap());
        assert!(t.catalog.is_keeper(&id2).unwrap());

        // Find duplicates
        let duplicates = t.catalog.find_duplicates().unwrap();
        assert_eq!(duplicates.len(), 1, "should find one group of duplicates");
        assert_eq!(duplicates[0].len(), 2, "duplicate group should have 2 photos");
        assert!(duplicates[0].contains(&id1));
        assert!(duplicates[0].contains(&id2));
        assert!(!duplicates[0].contains(&id3));
    }

    #[test]
    fn relink_photo_updates_the_file_path() {
        let mut t = TempCatalog::memory("relink");
        
        let new_path = t.dir.join("renamed.dng");
        fs::write(&new_path, b"raw bytes").unwrap();
        let hash = latent_core::hash_file(&new_path).unwrap();
        let ImportDecision::Inserted(id) = t.catalog.insert_photo(&input(Path::new("/old/path.dng"), &hash, &meta("A"))).unwrap() else {
            panic!("expected insert");
        };
        t.catalog.relink_photo(&id, &new_path).unwrap();
        
        // Verify the path, file name and availability were updated
        let photo = t.catalog.photo(&id).unwrap().unwrap();
        assert_eq!(photo.file_path, new_path);
        assert_eq!(photo.file_name, "renamed.dng");
        assert_eq!(photo.file_size, 9);
        assert!(photo.file_mtime_unix.is_some());
        assert!(photo.online, "an existing relinked file should be marked online");

        // A missing path must not be claimed as online.
        t.catalog.relink_photo(&id, Path::new("/new/missing.dng")).unwrap();
        let photo = t.catalog.photo(&id).unwrap().unwrap();
        assert_eq!(photo.file_name, "missing.dng");
        assert!(!photo.online, "a missing relink target must be marked offline");
        
        // Try to relink to a path already in use
        let hash2 = ContentHash::from_hex("dd".repeat(32));
        let ImportDecision::Inserted(id2) = t.catalog.insert_photo(&input(Path::new("/other.dng"), &hash2, &meta("A"))).unwrap() else {
            panic!("expected insert");
        };
        
        let err = t.catalog.relink_photo(&id, Path::new("/other.dng")).unwrap_err();
        assert!(err.to_string().contains("already catalogued"));
        let _ = id2;
    }

    #[test]
    fn availability_can_be_marked_without_touching_the_original() {
        let mut t = TempCatalog::memory("online");
        let hash = ContentHash::from_hex("66".repeat(32));
        let ImportDecision::Inserted(id) = t
            .catalog
            .insert_photo(&input(Path::new("/mnt/nas/a.dng"), &hash, &meta("A")))
            .unwrap()
        else {
            panic!("expected insert");
        };
        t.catalog.set_online(&id, false).unwrap();
        let got = t.catalog.photo(&id).unwrap().unwrap();
        assert!(!got.online);
        assert!(got.last_checked_unix.is_some());
        t.catalog.set_online(&id, true).unwrap();
        assert!(t.catalog.photo(&id).unwrap().unwrap().online);
    }

    #[test]
    fn a_healthy_catalog_reports_itself_healthy() {
        let t = TempCatalog::new("integrity");
        let report = t.catalog.integrity_check().unwrap();
        assert!(report.is_healthy(), "{}", report.summary());
        assert_eq!(report.integrity_check, "ok");
        assert_eq!(report.schema_version, CURRENT_SCHEMA_VERSION);
        assert!(report.summary().contains("integrity_check=ok"));
    }

    #[test]
    fn an_edited_shipped_migration_is_detected_rather_than_silently_accepted() {
        // Simulate the failure mode by writing a bogus checksum, then confirming that
        // reopening refuses the catalog. This is the guard that stops someone "fixing"
        // migration 1 in place and leaving every existing catalog subtly different.
        let dir = std::env::temp_dir().join(format!("latent-catalog-tamper-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let db = dir.join("test.latent");
        let assets = dir.join("assets");

        {
            let c = Catalog::open(&db, &assets).unwrap();
            c.conn
                .execute(
                    "UPDATE schema_migrations SET checksum = 'tampered' WHERE version = 1",
                    [],
                )
                .unwrap();
        }
        let err = Catalog::open(&db, &assets).unwrap_err();
        let text = err.to_string();
        assert!(
            text.contains("checksum"),
            "reopening a tampered catalog must explain itself, got: {text}"
        );
        assert!(matches!(err, Error::Migration { version: 1, .. }));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_phase2_catalog_migrates_its_edits_to_v1_documents_for_import() {
        // Build a catalog at schema 2 with phase-2 edit rows (normalised ±1 units), then
        // reopen it so migration 3 converts them.
        let dir = std::env::temp_dir().join(format!("latent-catalog-mig3-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let db = dir.join("t.latent");
        let assets = dir.join("assets");
        let id = {
            let mut c = Catalog::open(&db, &assets).unwrap();
            let hash = ContentHash::from_hex("cd".repeat(32));
            let ImportDecision::Inserted(id) = c.insert_photo(&input(Path::new("/a.dng"), &hash, &meta("A"))).unwrap() else {
                panic!("expected insert");
            };
            c.conn
                .execute_batch(&format!(
                    "DROP TABLE edit_history; DROP TABLE edits; DELETE FROM schema_migrations WHERE version >= 3;
                     DROP INDEX IF EXISTS photos_rating; DROP INDEX IF EXISTS photos_color_label; DROP INDEX IF EXISTS photos_pick_flag;
                     ALTER TABLE photos DROP COLUMN rating; ALTER TABLE photos DROP COLUMN color_label; ALTER TABLE photos DROP COLUMN pick_flag;
                     DROP TABLE IF EXISTS keywords; DROP TABLE IF EXISTS photo_keywords; DROP TABLE IF EXISTS collections; DROP TABLE IF EXISTS photo_metadata;
                     DROP TABLE IF EXISTS duplicate_keepers;
                     DROP INDEX IF EXISTS previews_accessed_at;
                     ALTER TABLE previews DROP COLUMN accessed_at_unix;
                     DROP TABLE IF EXISTS photo_snapshots; DROP TABLE IF EXISTS photo_luts;
                     DROP INDEX IF EXISTS photos_path_copy; DROP INDEX IF EXISTS photos_copy_of;
                     ALTER TABLE photos DROP COLUMN copy_of; ALTER TABLE photos DROP COLUMN copy_index;
                     CREATE UNIQUE INDEX IF NOT EXISTS photos_path ON photos(file_path);
                     {}
                     INSERT INTO edit_history (photo_id, revision, schema_version, exposure_stops, temperature, tint,
                         contrast, saturation, crop_x, crop_y, crop_width, crop_height, crop_enabled, created_at_unix)
                       VALUES ('{h}', 1, 1, 1.0, 0.0, 0.0, 0.0, 0.0, 0, 0, 1, 1, 0, 0),
                              ('{h}', 2, 1, 1.0, 0.4, -0.25, 0.3, -0.5, 0.1, 0.2, 0.5, 0.6, 1, 0),
                              ('{h}', 3, 1, 2.0, 0.0, 0.0, 0.0, 0.0, 0.1, 0.2, 0.5, 0.6, 0, 0);
                     INSERT INTO edits (photo_id, schema_version, exposure_stops, temperature, tint, contrast,
                         saturation, crop_x, crop_y, crop_width, crop_height, crop_enabled, revision)
                       VALUES ('{h}', 1, 1.0, 0.4, -0.25, 0.3, -0.5, 0.1, 0.2, 0.5, 0.6, 1, 2);",
                    schema::MIGRATION_2_SQL,
                    h = id.to_hex()
                ))
                .unwrap();
            id
        };
        let mut c = Catalog::open(&db, &assets).unwrap();
        assert_eq!(c.schema_version(), schema::CURRENT_SCHEMA_VERSION);
        let legacy = c.legacy_edit_histories().unwrap();
        assert_eq!(legacy.len(), 1);
        let h = &legacy[0];
        assert_eq!(h.photo_id, id);
        assert_eq!(h.states.len(), 3);
        assert_eq!(h.cursor, 2, "revision 3 had been undone; it must stay redoable");
        let s2 = h.states[1];
        assert_eq!((s2.exposure, s2.temperature, s2.tint, s2.contrast, s2.saturation), (1.0, 40.0, -25.0, 30.0, -50.0));
        assert_eq!((s2.crop.x, s2.crop.y, s2.crop.w, s2.crop.h), (0.1, 0.2, 0.5, 0.6));
        assert!(h.states[2].crop.is_full(), "a parked (disabled) phase-2 crop becomes the full frame");
        c.clear_legacy_edits(&id).unwrap();
        assert!(c.legacy_edit_histories().unwrap().is_empty());
        drop(c);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn preferences_round_trip_and_cache_stats_track_the_asset_directory() {
        let mut t = TempCatalog::new("prefs");
        assert_eq!(t.catalog.preference("memory_budget_mb").unwrap(), None);
        t.catalog.set_preference("memory_budget_mb", "4096").unwrap();
        t.catalog.set_preference("thumb_quality", "85").unwrap();
        assert_eq!(
            t.catalog.preference("memory_budget_mb").unwrap().as_deref(),
            Some("4096")
        );
        let all = t.catalog.preferences().unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].0, "memory_budget_mb", "preferences sort by key");
        // Overwriting keeps one row.
        t.catalog.set_preference("memory_budget_mb", "2048").unwrap();
        assert_eq!(t.catalog.preferences().unwrap().len(), 2);
        assert_eq!(
            t.catalog.preference("memory_budget_mb").unwrap().as_deref(),
            Some("2048")
        );

        let empty = t.catalog.cache_stats().unwrap();
        assert_eq!(empty.bytes, 0);
        assert_eq!(empty.files, 0);

        let hash = ContentHash::from_hex("ef".repeat(32));
        let ImportDecision::Inserted(id) = t
            .catalog
            .insert_photo(&input(Path::new("/a.dng"), &hash, &meta("A")))
            .unwrap()
        else {
            panic!("expected insert");
        };
        t.catalog
            .save_preview(&id, "latent-render", "JPEG", 4, 4, &[9u8; 1000], ENGINE_VERSION)
            .unwrap();
        let stats = t.catalog.cache_stats().unwrap();
        assert_eq!(stats.rows, 1);
        assert_eq!(stats.files, 1);
        assert_eq!(stats.bytes, 1000);
        assert!(stats.summary().contains("1 preview row(s)"));

        let before = t.catalog.clear_cache().unwrap();
        assert_eq!(before.bytes, 1000);
        let after = t.catalog.cache_stats().unwrap();
        assert_eq!(after.rows, 0);
        assert_eq!(after.files, 0, "clearing the cache must remove payloads too");
        assert_eq!(t.catalog.photo_count().unwrap(), 1, "the photo itself is untouched");
    }

    #[test]
    fn migration_2_is_applied_to_a_phase_1_catalog_on_reopen() {
        // A catalog created before edits existed must gain the new tables on next open,
        // without losing its photos. Simulated by dropping the v2 tables from a fresh
        // catalog and reopening.
        let dir = std::env::temp_dir().join(format!("latent-catalog-mig2-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let db = dir.join("t.latent");
        let assets = dir.join("assets");
        {
            let mut c = Catalog::open(&db, &assets).unwrap();
            let hash = ContentHash::from_hex("12".repeat(32));
            c.insert_photo(&input(Path::new("/a.dng"), &hash, &meta("A"))).unwrap();
            c.conn
                .execute_batch(
                    "DROP TABLE edits; DROP TABLE edit_history; DROP TABLE preferences; \
                     DROP TABLE IF EXISTS keywords; DROP TABLE IF EXISTS photo_keywords; \
                     DROP TABLE IF EXISTS collections; DROP TABLE IF EXISTS photo_metadata; \
                     DROP TABLE IF EXISTS duplicate_keepers; \
                     DROP INDEX IF EXISTS photos_rating; DROP INDEX IF EXISTS photos_color_label; \
                     DROP INDEX IF EXISTS photos_pick_flag; \
                     ALTER TABLE photos DROP COLUMN rating; \
                     ALTER TABLE photos DROP COLUMN color_label; \
                     ALTER TABLE photos DROP COLUMN pick_flag; \
                     DROP INDEX IF EXISTS previews_accessed_at; \
                     ALTER TABLE previews DROP COLUMN accessed_at_unix; \
                     DROP TABLE IF EXISTS photo_snapshots; DROP TABLE IF EXISTS photo_luts; \
                     DROP INDEX IF EXISTS photos_path_copy; DROP INDEX IF EXISTS photos_copy_of; \
                     ALTER TABLE photos DROP COLUMN copy_of; \
                     ALTER TABLE photos DROP COLUMN copy_index; \
                     CREATE UNIQUE INDEX IF NOT EXISTS photos_path ON photos(file_path); \
                     DELETE FROM schema_migrations WHERE version >= 2;",
                )
                .unwrap();
        }
        let mut c = Catalog::open(&db, &assets).unwrap();
        assert_eq!(c.schema_version(), schema::CURRENT_SCHEMA_VERSION);
        assert_eq!(c.photo_count().unwrap(), 1, "the photo must survive the upgrade");
        assert!(c.legacy_edit_histories().unwrap().is_empty());
        c.set_preference("thumb_quality", "80").unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn import_mode_keys_round_trip() {
        for mode in [
            ImportMode::AddInPlace,
            ImportMode::Copy,
            ImportMode::Move,
            ImportMode::Managed,
        ] {
            assert_eq!(ImportMode::parse(mode.as_str()), Some(mode));
        }
        assert_eq!(ImportMode::parse("unknown-mode"), None);
    }

    #[test]
    fn photo_by_content_hash_and_batch_path_updates_handle_swaps() {
        let mut t = TempCatalog::memory("batch-paths");
        let h1 = ContentHash::from_hex("11".repeat(32));
        let h2 = ContentHash::from_hex("22".repeat(32));
        let ImportDecision::Inserted(id1) = t
            .catalog
            .insert_photo(&input(Path::new("/dir/a.dng"), &h1, &meta("A")))
            .unwrap()
        else {
            panic!("expected insert");
        };
        let ImportDecision::Inserted(id2) = t
            .catalog
            .insert_photo(&input(Path::new("/dir/b.dng"), &h2, &meta("B")))
            .unwrap()
        else {
            panic!("expected insert");
        };

        assert_eq!(
            t.catalog.photo_by_content_hash(&h1).unwrap().unwrap().photo_id,
            id1
        );

        // Swap paths atomically: a.dng <-> b.dng.
        t.catalog
            .update_photo_paths(&[
                (id1, PathBuf::from("/dir/b.dng")),
                (id2, PathBuf::from("/dir/a.dng")),
            ])
            .unwrap();
        let p1 = t.catalog.photo(&id1).unwrap().unwrap();
        let p2 = t.catalog.photo(&id2).unwrap().unwrap();
        assert_eq!(p1.file_path, PathBuf::from("/dir/b.dng"));
        assert_eq!(p1.file_name, "b.dng");
        assert_eq!(p2.file_path, PathBuf::from("/dir/a.dng"));
        assert_eq!(p2.file_name, "a.dng");

        // Reject collision with a third photo outside the batch.
        let h3 = ContentHash::from_hex("33".repeat(32));
        t.catalog
            .insert_photo(&input(Path::new("/dir/c.dng"), &h3, &meta("C")))
            .unwrap();
        let err = t
            .catalog
            .update_photo_paths(&[(id1, PathBuf::from("/dir/c.dng"))])
            .unwrap_err();
        assert!(err.to_string().contains("already catalogued"));
    }

    #[test]
    fn photo_metadata_round_trips_and_is_searchable() {
        let mut t = TempCatalog::new("metadata");
        let h1 = ContentHash::from_hex("a1".repeat(32));
        let h2 = ContentHash::from_hex("b2".repeat(32));
        let ImportDecision::Inserted(id1) = t
            .catalog
            .insert_photo(&input(Path::new("/shots/harbor.dng"), &h1, &meta("S1R")))
            .unwrap()
        else {
            panic!("expected insert");
        };
        let ImportDecision::Inserted(id2) = t
            .catalog
            .insert_photo(&input(Path::new("/shots/studio.dng"), &h2, &meta("GR4")))
            .unwrap()
        else {
            panic!("expected insert");
        };

        let pm = PhotoMetadata {
            exif: Exif {
                make: Some("Panasonic".into()),
                model: Some("DC-S1RM2".into()),
                iso: Some(640),
                gps: Some(latent_meta::Gps {
                    position: Some(latent_meta::GpsPosition {
                        latitude: 47.6061,
                        longitude: -122.3321,
                        altitude_m: Some(15.0),
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            },
            iptc: DescriptiveMetadata {
                title: Some("Puget Ferry".into()),
                caption: Some("Fog over Elliott Bay".into()),
                creator: Some("Jane Photographer".into()),
                copyright: Some("© 2026 Jane Photographer".into()),
                copyright_marked: Some(true),
                city: Some("Seattle".into()),
                country: Some("United States".into()),
                ..Default::default()
            },
            culling: XmpCulling::default(),
        };

        t.catalog
            .set_photo_metadata(&id1, &pm, Some("/shots/harbor.xmp"), Some("deadbeef"))
            .unwrap();
        t.catalog.set_rating(&id1, 4).unwrap();
        t.catalog.add_keyword(&id1, "maritime").unwrap();

        let loaded = t.catalog.photo_metadata(&id1).unwrap();
        assert_eq!(loaded.exif.iso, Some(640));
        assert_eq!(loaded.iptc.title.as_deref(), Some("Puget Ferry"));
        assert_eq!(loaded.iptc.copyright_marked, Some(true));
        assert_eq!(loaded.culling.rating, Some(4));
        assert_eq!(loaded.culling.keywords, vec!["maritime"]);
        assert_eq!(
            t.catalog.sidecar_info(&id1).unwrap(),
            Some(("/shots/harbor.xmp".into(), "deadbeef".into()))
        );

        // Updating descriptive metadata must not erase source EXIF or GPS.
        let mut updated_iptc = loaded.iptc.clone();
        updated_iptc.headline = Some("Morning Crossing".into());
        t.catalog.set_descriptive_metadata(&id1, &updated_iptc).unwrap();
        let after = t.catalog.photo_metadata(&id1).unwrap();
        assert_eq!(after.iptc.headline.as_deref(), Some("Morning Crossing"));
        assert_eq!(after.exif.iso, Some(640));
        assert!(after.exif.gps.is_some());

        // Text search matches IPTC city / creator / copyright.
        let filter = PhotoFilter {
            search_text: Some("seattle".into()),
            ..Default::default()
        };
        let hits = t.catalog.photos_filtered(SortOrder::FileNameAsc, &filter).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].photo_id, id1);

        // Pre-v6 fallback: photo 2 has no photo_metadata row, still returns its basic camera model.
        let fallback = t.catalog.photo_metadata(&id2).unwrap();
        assert_eq!(fallback.exif.model.as_deref(), Some("GR4"));
    }
}
