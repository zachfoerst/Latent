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

use latent_core::edits::EditState;
use latent_core::error::{Error, Result};
use latent_core::meta::SourceMetadata;
use latent_core::{ContentHash, PhotoId};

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
pub const ENGINE_VERSION: &str = concat!("latent/", env!("CARGO_PKG_VERSION"), "+schema1");

/// How a file entered the catalog.
///
/// Only `AddInPlace` exists in phase 1. Copy/move/app-managed organisation are backlog
/// items, and the column exists now so that adding them is a data change rather than a
/// schema change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportMode {
    /// Reference the file where it already is. The original is never modified, moved or
    /// renamed.
    AddInPlace,
}

impl ImportMode {
    /// Stable storage key. Changing this string would orphan existing rows, so it is part
    /// of the schema contract.
    pub fn as_str(self) -> &'static str {
        match self {
            ImportMode::AddInPlace => "add-in-place",
        }
    }

    /// Parse a stored key.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "add-in-place" => Some(ImportMode::AddInPlace),
            _ => None,
        }
    }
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
    /// Engine version that produced it.
    pub engine_version: String,
}

/// One committed edit state, as recorded in the history log.
#[derive(Clone, Debug, PartialEq)]
pub struct EditRevision {
    /// Monotonic per-photo revision number.
    pub revision: i64,
    /// The state committed at that revision.
    pub state: EditState,
    /// When, in Unix seconds.
    pub created_at_unix: i64,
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
        }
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
        conn: Connection,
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
        let schema_version = Self::migrate(&conn)?;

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

    /// Apply any pending migrations, each in its own transaction.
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
            let tx = conn.unchecked_transaction().map_err(map_sqlite)?;
            tx.execute_batch(m.sql).map_err(|e| Error::Migration {
                version: m.version,
                reason: e.to_string(),
            })?;
            tx.execute(
                "INSERT INTO schema_migrations (version, description, checksum, applied_at_unix)
                 VALUES (?1, ?2, ?3, ?4)",
                params![m.version, m.description, schema::checksum(m.sql), now_unix()],
            )
            .map_err(|e| Error::Migration {
                version: m.version,
                reason: format!("could not record the migration: {e}"),
            })?;
            tx.commit().map_err(|e| Error::Migration {
                version: m.version,
                reason: format!("could not commit: {e}"),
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
        let existing: Option<i64> = self
            .conn
            .query_row("SELECT id FROM catalog WHERE id = 1", [], |r| r.get(0))
            .optional()
            .map_err(map_sqlite)?;
        if existing.is_none() {
            self.conn
                .execute(
                    "INSERT INTO catalog (id, catalog_key, created_at, schema_version)
                     VALUES (1, ?1, ?2, ?3)",
                    params![self.catalog_key, now_unix(), self.schema_version],
                )
                .map_err(map_sqlite)?;
        } else {
            self.conn
                .execute(
                    "UPDATE catalog SET schema_version = ?1 WHERE id = 1",
                    params![self.schema_version],
                )
                .map_err(map_sqlite)?;
        }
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
        let photo_id = self.photo_id_for(input.content_hash, input.path);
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
                "SELECT photo_id FROM photos WHERE file_path = ?1",
                params![path_text],
                |r| r.get(0),
            )
            .optional()
            .map_err(map_sqlite)?;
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
                "SELECT photo_id, file_path FROM photos WHERE content_hash = ?1 LIMIT 1",
                params![input.content_hash.as_hex()],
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
                    colour_order, raw_count, is_foveon, cam_xyz, engine_version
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
                        colour_order, raw_count, is_foveon, cam_xyz, engine_version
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
                "SELECT photo_id FROM photos WHERE file_path = ?1",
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

        let record = PreviewRecord {
            photo_id: *photo_id,
            kind: kind.to_string(),
            format: format.to_string(),
            width,
            height,
            relative_path: relative.clone(),
            byte_size: bytes.len() as u64,
            content_hash: hash.as_hex().to_string(),
            created_at_unix: now_unix(),
            engine_version: engine_version.to_string(),
        };

        let result = self.conn.execute(
            "INSERT INTO previews (photo_id, kind, format, width, height, relative_path,
                                    byte_size, content_hash, created_at_unix, engine_version)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT(photo_id) DO UPDATE SET
                kind = excluded.kind, format = excluded.format, width = excluded.width,
                height = excluded.height, relative_path = excluded.relative_path,
                byte_size = excluded.byte_size, content_hash = excluded.content_hash,
                created_at_unix = excluded.created_at_unix,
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
                        content_hash, created_at_unix, engine_version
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
                engine_version: row.get(9)?,
            })
        })
        .optional()
        .map_err(map_sqlite)
    }

    /// Load a preview payload. Returns `Ok(None)` when no row exists, and also when the
    /// row exists but the payload has gone missing from the asset directory — a cache miss
    /// is recoverable by re-extracting, and must not look like a catalog failure.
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
                Ok(Some(bytes))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(Error::io(&absolute, e)),
        }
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
    // Edits
    // ------------------------------------------------------------------

    /// Store an edit state, bumping its revision and appending to the history.
    ///
    /// The upsert and the history row share one transaction: a crash cannot leave a current
    /// state with no history, or a history row with no current state. The state is clamped
    /// here as well as at the API layer, because the catalog is the last gate before disk.
    pub fn save_edit(&mut self, photo_id: &PhotoId, state: &EditState) -> Result<i64> {
        let state = state.clamped();
        let tx = self.conn.transaction().map_err(map_sqlite)?;
        // Numbered from the history, not from the current-state row: undo moves the
        // current row's revision backwards, and deriving from it would hand a fresh
        // commit a revision number an older history row still owns.
        let revision: i64 = tx
            .query_row(
                "SELECT COALESCE(MAX(revision), 0) + 1 FROM edit_history WHERE photo_id = ?1",
                params![photo_id.to_hex()],
                |r| r.get(0),
            )
            .map_err(map_sqlite)?;
        let now = now_unix();

        tx.execute(
            "INSERT INTO edits (
                photo_id, schema_version, exposure_stops, temperature, tint, contrast,
                saturation, crop_x, crop_y, crop_width, crop_height, crop_enabled,
                revision, engine_version, updated_at_unix
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
             ON CONFLICT(photo_id) DO UPDATE SET
                schema_version = excluded.schema_version,
                exposure_stops = excluded.exposure_stops,
                temperature = excluded.temperature,
                tint = excluded.tint,
                contrast = excluded.contrast,
                saturation = excluded.saturation,
                crop_x = excluded.crop_x,
                crop_y = excluded.crop_y,
                crop_width = excluded.crop_width,
                crop_height = excluded.crop_height,
                crop_enabled = excluded.crop_enabled,
                revision = excluded.revision,
                engine_version = excluded.engine_version,
                updated_at_unix = excluded.updated_at_unix",
            params![
                photo_id.to_hex(),
                i64::from(state.schema_version),
                f64::from(state.exposure_stops),
                f64::from(state.temperature),
                f64::from(state.tint),
                f64::from(state.contrast),
                f64::from(state.saturation),
                f64::from(state.crop.x),
                f64::from(state.crop.y),
                f64::from(state.crop.width),
                f64::from(state.crop.height),
                i64::from(state.crop_enabled),
                revision,
                ENGINE_VERSION,
                now,
            ],
        )
        .map_err(map_sqlite)?;

        tx.execute(
            "INSERT INTO edit_history (
                photo_id, revision, schema_version, exposure_stops, temperature, tint,
                contrast, saturation, crop_x, crop_y, crop_width, crop_height, crop_enabled,
                engine_version, created_at_unix
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
            params![
                photo_id.to_hex(),
                revision,
                i64::from(state.schema_version),
                f64::from(state.exposure_stops),
                f64::from(state.temperature),
                f64::from(state.tint),
                f64::from(state.contrast),
                f64::from(state.saturation),
                f64::from(state.crop.x),
                f64::from(state.crop.y),
                f64::from(state.crop.width),
                f64::from(state.crop.height),
                i64::from(state.crop_enabled),
                ENGINE_VERSION,
                now,
            ],
        )
        .map_err(map_sqlite)?;
        tx.commit().map_err(map_sqlite)?;
        Ok(revision)
    }

    /// Replace the current edit state at a given revision without appending history.
    ///
    /// Used by undo/redo, which move a cursor through existing history rather than writing
    /// new states. Appending there would make every undo grow the log and make redo
    /// ambiguous.
    pub fn set_current_edit(
        &mut self,
        photo_id: &PhotoId,
        state: &EditState,
        revision: i64,
    ) -> Result<()> {
        let state = state.clamped();
        self.conn
            .execute(
                "INSERT INTO edits (
                    photo_id, schema_version, exposure_stops, temperature, tint, contrast,
                    saturation, crop_x, crop_y, crop_width, crop_height, crop_enabled,
                    revision, engine_version, updated_at_unix
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
                 ON CONFLICT(photo_id) DO UPDATE SET
                    exposure_stops = excluded.exposure_stops,
                    temperature = excluded.temperature,
                    tint = excluded.tint,
                    contrast = excluded.contrast,
                    saturation = excluded.saturation,
                    crop_x = excluded.crop_x,
                    crop_y = excluded.crop_y,
                    crop_width = excluded.crop_width,
                    crop_height = excluded.crop_height,
                    crop_enabled = excluded.crop_enabled,
                    revision = excluded.revision,
                    updated_at_unix = excluded.updated_at_unix",
                params![
                    photo_id.to_hex(),
                    i64::from(state.schema_version),
                    f64::from(state.exposure_stops),
                    f64::from(state.temperature),
                    f64::from(state.tint),
                    f64::from(state.contrast),
                    f64::from(state.saturation),
                    f64::from(state.crop.x),
                    f64::from(state.crop.y),
                    f64::from(state.crop.width),
                    f64::from(state.crop.height),
                    i64::from(state.crop_enabled),
                    revision,
                    ENGINE_VERSION,
                    now_unix(),
                ],
            )
            .map_err(map_sqlite)?;
        Ok(())
    }

    /// The current edit state, or `None` when the photo has never been edited.
    pub fn edit(&self, photo_id: &PhotoId) -> Result<Option<EditState>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT schema_version, exposure_stops, temperature, tint, contrast,
                        saturation, crop_x, crop_y, crop_width, crop_height, crop_enabled
                   FROM edits WHERE photo_id = ?1",
            )
            .map_err(map_sqlite)?;
        stmt.query_row(params![photo_id.to_hex()], row_to_edit)
            .optional()
            .map_err(map_sqlite)
    }

    /// The revision of the currently applied edit state, or `None` when the photo has
    /// never been edited. A new session seeds its undo cursor from this, so undo/redo
    /// resume where the previous one left off instead of snapping to the newest state.
    pub fn current_edit_revision(&self, photo_id: &PhotoId) -> Result<Option<i64>> {
        self.conn
            .query_row(
                "SELECT revision FROM edits WHERE photo_id = ?1",
                params![photo_id.to_hex()],
                |r| r.get(0),
            )
            .optional()
            .map_err(map_sqlite)
    }

    /// Every committed edit state for a photo, oldest first. This is what undo and redo
    /// walk, in the shell and across restarts.
    pub fn edit_history(&self, photo_id: &PhotoId) -> Result<Vec<EditRevision>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT revision, schema_version, exposure_stops, temperature, tint, contrast,
                        saturation, crop_x, crop_y, crop_width, crop_height, crop_enabled,
                        created_at_unix
                   FROM edit_history WHERE photo_id = ?1 ORDER BY revision ASC",
            )
            .map_err(map_sqlite)?;
        let rows = stmt
            .query_map(params![photo_id.to_hex()], |row| {
                Ok(EditRevision {
                    revision: row.get::<_, i64>(0)?,
                    state: row_to_edit_inner(row, 1)?,
                    created_at_unix: row.get(12)?,
                })
            })
            .map_err(map_sqlite)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(map_sqlite)?);
        }
        Ok(out)
    }

    /// Truncate forward history beyond `revision`, used when a new edit supersedes an
    /// undone one. The current state row is untouched.
    pub fn truncate_edit_history_after(&mut self, photo_id: &PhotoId, revision: i64) -> Result<()> {
        self.conn
            .execute(
                "DELETE FROM edit_history WHERE photo_id = ?1 AND revision > ?2",
                params![photo_id.to_hex(), revision],
            )
            .map_err(map_sqlite)?;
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

fn row_to_edit(row: &Row<'_>) -> rusqlite::Result<EditState> {
    row_to_edit_inner(row, 0)
}

/// Read an [`EditState`] starting at column `base`. Shared by the current-state and
/// history queries, whose column lists differ only by their prefix.
fn row_to_edit_inner(row: &Row<'_>, base: usize) -> rusqlite::Result<EditState> {
    let g = |i: usize| -> rusqlite::Result<f64> { row.get(base + i) };
    Ok(EditState {
        schema_version: row.get::<_, i64>(base)? as u32,
        exposure_stops: g(1)? as f32,
        temperature: g(2)? as f32,
        tint: g(3)? as f32,
        contrast: g(4)? as f32,
        saturation: g(5)? as f32,
        crop: latent_core::edits::CropRect {
            x: g(6)? as f32,
            y: g(7)? as f32,
            width: g(8)? as f32,
            height: g(9)? as f32,
        },
        crop_enabled: row.get::<_, i64>(base + 10)? != 0,
    })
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
    fn edits_persist_with_revisions_and_history() {
        let mut t = TempCatalog::memory("edits");
        let hash = ContentHash::from_hex("ab".repeat(32));
        let path = Path::new("/photos/a.dng");
        let ImportDecision::Inserted(id) = t
            .catalog
            .insert_photo(&input(path, &hash, &meta("A")))
            .unwrap()
        else {
            panic!("expected insert");
        };

        assert_eq!(t.catalog.edit(&id).unwrap(), None, "an unedited photo has no edit row");

        let e1 = EditState {
            exposure_stops: 1.0,
            ..EditState::identity()
        };
        let rev1 = t.catalog.save_edit(&id, &e1).unwrap();
        assert_eq!(rev1, 1);
        assert_eq!(t.catalog.edit(&id).unwrap(), Some(e1));

        let e2 = EditState {
            exposure_stops: 1.0,
            saturation: -0.5,
            crop: latent_core::edits::CropRect { x: 0.1, y: 0.1, width: 0.8, height: 0.8 },
            crop_enabled: true,
            ..EditState::identity()
        };
        let rev2 = t.catalog.save_edit(&id, &e2).unwrap();
        assert_eq!(rev2, 2, "revisions must increase per photo");
        assert_eq!(t.catalog.edit(&id).unwrap(), Some(e2), "the current state is the newest");

        let history = t.catalog.edit_history(&id).unwrap();
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].revision, 1);
        assert_eq!(history[0].state, e1);
        assert_eq!(history[1].revision, 2);
        assert_eq!(history[1].state, e2);

        // Out-of-range values are clamped on the way in, so a bad client cannot store a
        // state the renderer was not designed for.
        let wild = EditState {
            exposure_stops: 99.0,
            contrast: 5.0,
            ..EditState::identity()
        };
        t.catalog.save_edit(&id, &wild).unwrap();
        let stored = t.catalog.edit(&id).unwrap().unwrap();
        assert_eq!(stored.exposure_stops, latent_core::edits::EXPOSURE_RANGE_STOPS.1);
        assert_eq!(stored.contrast, latent_core::edits::PARAM_RANGE.1);

        // Truncating forward history is what lets a new edit supersede an undone one.
        t.catalog.truncate_edit_history_after(&id, 2).unwrap();
        assert_eq!(t.catalog.edit_history(&id).unwrap().len(), 2);
    }

    #[test]
    fn edits_survive_reopen_and_cascade_on_delete() {
        let dir = std::env::temp_dir().join(format!("latent-catalog-edits-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let db = dir.join("t.latent");
        let assets = dir.join("assets");
        let id = {
            let mut c = Catalog::open(&db, &assets).unwrap();
            let hash = ContentHash::from_hex("cd".repeat(32));
            let ImportDecision::Inserted(id) = c
                .insert_photo(&input(Path::new("/a.dng"), &hash, &meta("A")))
                .unwrap()
            else {
                panic!("expected insert");
            };
            c.save_edit(
                &id,
                &EditState {
                    temperature: 0.4,
                    ..EditState::identity()
                },
            )
            .unwrap();
            id
        };
        {
            let c = Catalog::open(&db, &assets).unwrap();
            let e = c.edit(&id).unwrap().expect("edit survives reopen");
            assert_eq!(e.temperature, 0.4);
            assert_eq!(c.edit_history(&id).unwrap().len(), 1);
        }
        {
            let mut c = Catalog::open(&db, &assets).unwrap();
            c.delete_photo(&id).unwrap();
            assert_eq!(c.edit(&id).unwrap(), None, "edits cascade with their photo");
            assert!(c.edit_history(&id).unwrap().is_empty());
        }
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
                .execute_batch("DROP TABLE edits; DROP TABLE edit_history; DROP TABLE preferences; DELETE FROM schema_migrations WHERE version = 2;")
                .unwrap();
        }
        let mut c = Catalog::open(&db, &assets).unwrap();
        assert_eq!(c.schema_version(), schema::CURRENT_SCHEMA_VERSION);
        assert_eq!(c.photo_count().unwrap(), 1, "the photo must survive the upgrade");
        let hash_id = c.photo_id_for(&ContentHash::from_hex("12".repeat(32)), Path::new("/a.dng"));
        c.save_edit(&hash_id, &EditState { contrast: 0.25, ..EditState::identity() })
            .unwrap();
        assert_eq!(
            c.edit(&hash_id).unwrap().unwrap().contrast,
            0.25,
            "edits must work immediately after an upgrade"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn import_mode_keys_round_trip() {
        assert_eq!(ImportMode::parse(ImportMode::AddInPlace.as_str()), Some(ImportMode::AddInPlace));
        assert_eq!(ImportMode::parse("move"), None, "unimplemented modes must not parse");
    }
}
