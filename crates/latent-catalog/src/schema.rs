//! Catalog schema and its migrations.
//!
//! Migrations are an ordered, append-only list. Each one carries a BLAKE3 checksum of its
//! own SQL, and [`super::Catalog`] verifies at open time that every applied migration still
//! matches the checksum it was applied with. Editing a migration that has already shipped
//! is therefore a hard error rather than a silent divergence between two machines'
//! catalogs — spec section 7 asks for integrity checks and crash recovery, and this is the
//! cheapest real one.
//!
//! The catalog stores *references* to originals plus derived metadata. It never stores the
//! originals and never writes to them. Preview payloads live in a separate managed asset
//! directory so the catalog file stays small enough to back up as a unit, and so previews
//! can be thrown away and rebuilt (spec section 7: "back up irreplaceable masks/edits
//! separately from disposable caches").

use latent_core::error::{Error, Result};

/// Schema version this build of Latent writes.
pub const CURRENT_SCHEMA_VERSION: i64 = 9;

/// One schema migration.
pub struct Migration {
    /// Target schema version. Must be strictly increasing across [`MIGRATIONS`].
    pub version: i64,
    /// What it does, for logs and diagnostics.
    pub description: &'static str,
    /// The SQL to run, inside a single transaction.
    pub sql: &'static str,
}

/// Every migration Latent knows about, oldest first.
///
/// **Append only.** Never edit an entry that has shipped; add a new one instead.
pub static MIGRATIONS: &[Migration] = &[
    Migration {
    version: 1,
    description: "initial catalog: photos, previews, import log",
    sql: r#"
PRAGMA foreign_keys = ON;

CREATE TABLE IF NOT EXISTS catalog (
    id             INTEGER PRIMARY KEY CHECK (id = 1),
    catalog_key    TEXT    NOT NULL,
    created_at     INTEGER NOT NULL,
    schema_version INTEGER NOT NULL
);

-- A photograph, identified by content and location rather than by a row number, so that
-- re-importing a folder is idempotent and so an id stays meaningful if rows are rebuilt.
CREATE TABLE IF NOT EXISTS photos (
    photo_id          TEXT    PRIMARY KEY,
    content_hash      TEXT    NOT NULL,
    file_path         TEXT    NOT NULL,
    file_name         TEXT    NOT NULL,
    file_size         INTEGER NOT NULL,
    file_mtime_unix   INTEGER,
    import_mode       TEXT    NOT NULL,
    imported_at_unix  INTEGER NOT NULL,

    -- Availability. `online = 0` means the file could not be found at the last check,
    -- which is a normal state for an external drive, not an error to hide.
    online            INTEGER NOT NULL DEFAULT 1,
    last_checked_unix INTEGER,

    make              TEXT    NOT NULL DEFAULT '',
    model             TEXT    NOT NULL DEFAULT '',
    normalized_make   TEXT    NOT NULL DEFAULT '',
    normalized_model  TEXT    NOT NULL DEFAULT '',
    software          TEXT    NOT NULL DEFAULT '',
    lens              TEXT    NOT NULL DEFAULT '',

    iso_speed         REAL,
    shutter_seconds   REAL,
    aperture          REAL,
    focal_length_mm   REAL,
    captured_at_unix  INTEGER,

    width             INTEGER NOT NULL DEFAULT 0,
    height            INTEGER NOT NULL DEFAULT 0,
    raw_width         INTEGER NOT NULL DEFAULT 0,
    raw_height        INTEGER NOT NULL DEFAULT 0,
    colors            INTEGER NOT NULL DEFAULT 0,
    raw_bits          INTEGER NOT NULL DEFAULT 0,
    black_level       INTEGER NOT NULL DEFAULT 0,
    white_level       INTEGER NOT NULL DEFAULT 0,
    data_maximum      INTEGER NOT NULL DEFAULT 0,
    flip              INTEGER NOT NULL DEFAULT 0,
    dng_version       INTEGER NOT NULL DEFAULT 0,
    decoder           TEXT    NOT NULL DEFAULT '',
    filters           INTEGER NOT NULL DEFAULT 0,
    colour_order       TEXT    NOT NULL DEFAULT '',
    raw_count         INTEGER NOT NULL DEFAULT 0,
    is_foveon         INTEGER NOT NULL DEFAULT 0,
    cam_xyz           TEXT    NOT NULL DEFAULT '',

    -- Version of the engine that read the file. Needed so a decode can be reproduced or
    -- invalidated after an engine change (spec section 5).
    engine_version    TEXT    NOT NULL DEFAULT ''
);

-- Two files can hold identical bytes (a copy on a backup drive), so path is not part of
-- the key, but it is unique to stop one file being catalogued twice.
CREATE UNIQUE INDEX IF NOT EXISTS photos_path ON photos(file_path);
CREATE INDEX IF NOT EXISTS photos_content_hash ON photos(content_hash);
CREATE INDEX IF NOT EXISTS photos_captured_at ON photos(captured_at_unix);
CREATE INDEX IF NOT EXISTS photos_file_name ON photos(file_name);

-- A cached preview image. The payload lives in the catalog's asset directory; this row
-- only describes it, so the catalog file itself stays small and the cache stays
-- disposable.
CREATE TABLE IF NOT EXISTS previews (
    photo_id       TEXT    PRIMARY KEY REFERENCES photos(photo_id) ON DELETE CASCADE,
    kind           TEXT    NOT NULL,
    format         TEXT    NOT NULL,
    width          INTEGER NOT NULL,
    height         INTEGER NOT NULL,
    relative_path  TEXT    NOT NULL,
    byte_size      INTEGER NOT NULL,
    content_hash   TEXT    NOT NULL,
    created_at_unix INTEGER NOT NULL,
    engine_version TEXT    NOT NULL DEFAULT ''
);

-- Every file Latent was asked to import, including the ones it rejected. A silent skip
-- is how a photographer loses track of a card's contents, so failures are recorded with
-- the reason the decoder gave.
CREATE TABLE IF NOT EXISTS import_log (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    file_path      TEXT    NOT NULL,
    outcome        TEXT    NOT NULL,
    photo_id       TEXT,
    reason         TEXT    NOT NULL DEFAULT '',
    imported_at_unix INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS import_log_path ON import_log(file_path);
CREATE INDEX IF NOT EXISTS import_log_outcome ON import_log(outcome);

CREATE TABLE IF NOT EXISTS schema_migrations (
    version     INTEGER PRIMARY KEY,
    description TEXT    NOT NULL,
    checksum    TEXT    NOT NULL,
    applied_at_unix INTEGER NOT NULL
);
"#,
    },
    Migration {
        version: 2,
        description: "non-destructive edits, edit history and preferences",
        sql: MIGRATION_2_SQL,
    },
    Migration {
        version: 3,
        description: "edits become latent-edit/v1 JSON documents (shared with mobile and sync)",
        sql: MIGRATION_3_SQL,
    },
    Migration {
        version: 4,
        description: "culling metadata: ratings, color labels, pick/reject flags, keywords",
        sql: MIGRATION_4_SQL,
    },
    Migration {
        version: 5,
        description: "smart collections: saved filter criteria as named collections",
        sql: MIGRATION_5_SQL,
    },
    Migration {
        version: 6,
        description: "metadata depth: full EXIF/GPS, editable IPTC/copyright/location and XMP sidecar tracking",
        sql: MIGRATION_6_SQL,
    },
    Migration {
        version: 7,
        description: "non-destructive duplicate keeper choices",
        sql: MIGRATION_7_SQL,
    },
    Migration {
        version: 8,
        description: "preview cache LRU access time for disk-cache limit eviction (P2-7)",
        sql: MIGRATION_8_SQL,
    },
    Migration {
        version: 9,
        description: "virtual copies, named snapshots, and per-photo LUT assignments (P5-1 / P4-4)",
        sql: MIGRATION_9_SQL,
    },
];

/// Schema v9: virtual copies share a master's `file_path` (distinguished by `copy_index`),
/// named edit snapshots, and optional per-photo LUT bindings. Existing rows become masters
/// (`copy_index = 0`, `copy_of IS NULL`).
pub static MIGRATION_9_SQL: &str = r#"
ALTER TABLE photos ADD COLUMN copy_of TEXT;
ALTER TABLE photos ADD COLUMN copy_index INTEGER NOT NULL DEFAULT 0;

DROP INDEX IF EXISTS photos_path;
CREATE UNIQUE INDEX IF NOT EXISTS photos_path_copy ON photos(file_path, copy_index);
CREATE INDEX IF NOT EXISTS photos_copy_of ON photos(copy_of);

CREATE TABLE IF NOT EXISTS photo_luts (
    photo_id        TEXT    PRIMARY KEY REFERENCES photos(photo_id) ON DELETE CASCADE,
    lut_path        TEXT    NOT NULL,
    intensity       REAL    NOT NULL DEFAULT 1.0,
    color_space     TEXT    NOT NULL DEFAULT 'srgb'
);

CREATE TABLE IF NOT EXISTS photo_snapshots (
    snapshot_id     TEXT    PRIMARY KEY,
    photo_id        TEXT    NOT NULL REFERENCES photos(photo_id) ON DELETE CASCADE,
    name            TEXT    NOT NULL,
    created_at_unix INTEGER NOT NULL,
    params_json     TEXT    NOT NULL,
    lut_path        TEXT,
    lut_intensity   REAL,
    lut_color_space TEXT
);
CREATE INDEX IF NOT EXISTS photo_snapshots_photo ON photo_snapshots(photo_id);
"#;

/// Phase 2 reconciliation (decision 0005): the phase-2 edit rows become `latent-edit/v1`
/// JSON documents, the same bytes the phone and the sync endpoint exchange. The normalised
/// ±1 sliders map onto v1's ±100 range by position and exposure keeps its stops; that is a
/// slider-position mapping, not a colorimetric one, because v1 defines temperature, tint,
/// contrast and saturation with different maths (documented in PHASE2_REPORT.md). A crop
/// that was parked (`crop_enabled = 0`) becomes the full frame, since v1's crop is atomic.
/// The old columns are dropped so nothing can read a value in the old units.
///
/// The tables are not where edits live any more: `latent_app::Library::open` imports these
/// documents into the edit store (`sync.sqlite`) once and deletes the rows
/// (`docs/decisions/0006-one-edit-store.md`).
pub static MIGRATION_3_SQL: &str = r#"
ALTER TABLE edits ADD COLUMN doc TEXT NOT NULL DEFAULT '';
ALTER TABLE edit_history ADD COLUMN doc TEXT NOT NULL DEFAULT '';

UPDATE edits SET doc =
    '{"schema":"latent-edit/v1",'
    || '"exposure":' || exposure_stops
    || ',"temperature":' || (temperature * 100.0)
    || ',"tint":' || (tint * 100.0)
    || ',"contrast":' || (contrast * 100.0)
    || ',"saturation":' || (saturation * 100.0)
    || ',"crop":' || CASE WHEN crop_enabled <> 0
         THEN '{"x":' || crop_x || ',"y":' || crop_y
              || ',"w":' || crop_width || ',"h":' || crop_height || '}'
         ELSE '{"x":0.0,"y":0.0,"w":1.0,"h":1.0}' END
    || '}';

UPDATE edit_history SET doc =
    '{"schema":"latent-edit/v1",'
    || '"exposure":' || exposure_stops
    || ',"temperature":' || (temperature * 100.0)
    || ',"tint":' || (tint * 100.0)
    || ',"contrast":' || (contrast * 100.0)
    || ',"saturation":' || (saturation * 100.0)
    || ',"crop":' || CASE WHEN crop_enabled <> 0
         THEN '{"x":' || crop_x || ',"y":' || crop_y
              || ',"w":' || crop_width || ',"h":' || crop_height || '}'
         ELSE '{"x":0.0,"y":0.0,"w":1.0,"h":1.0}' END
    || '}';

ALTER TABLE edits DROP COLUMN exposure_stops;
ALTER TABLE edits DROP COLUMN temperature;
ALTER TABLE edits DROP COLUMN tint;
ALTER TABLE edits DROP COLUMN contrast;
ALTER TABLE edits DROP COLUMN saturation;
ALTER TABLE edits DROP COLUMN crop_x;
ALTER TABLE edits DROP COLUMN crop_y;
ALTER TABLE edits DROP COLUMN crop_width;
ALTER TABLE edits DROP COLUMN crop_height;
ALTER TABLE edits DROP COLUMN crop_enabled;

ALTER TABLE edit_history DROP COLUMN exposure_stops;
ALTER TABLE edit_history DROP COLUMN temperature;
ALTER TABLE edit_history DROP COLUMN tint;
ALTER TABLE edit_history DROP COLUMN contrast;
ALTER TABLE edit_history DROP COLUMN saturation;
ALTER TABLE edit_history DROP COLUMN crop_x;
ALTER TABLE edit_history DROP COLUMN crop_y;
ALTER TABLE edit_history DROP COLUMN crop_width;
ALTER TABLE edit_history DROP COLUMN crop_height;
ALTER TABLE edit_history DROP COLUMN crop_enabled;
"#;

/// Phase 2 (P2-9): culling metadata — ratings, color labels, pick/reject flags, keywords.
///
/// Ratings are 0-5 stars (0 = unrated). Color labels are 0-5 (0 = none, 1-5 = red/orange/
/// yellow/green/blue). Pick flag is 0 (unflagged), 1 (pick), or -1 (reject). Keywords are
/// stored in a separate table with a many-to-many join, so a photo can have any number of
/// tags and a tag can apply to any number of photos.
pub static MIGRATION_4_SQL: &str = r#"
-- Culling metadata columns on the photos table.
ALTER TABLE photos ADD COLUMN rating INTEGER NOT NULL DEFAULT 0;
ALTER TABLE photos ADD COLUMN color_label INTEGER NOT NULL DEFAULT 0;
ALTER TABLE photos ADD COLUMN pick_flag INTEGER NOT NULL DEFAULT 0;

-- Indexes for filtering/sorting by metadata.
CREATE INDEX IF NOT EXISTS photos_rating ON photos(rating);
CREATE INDEX IF NOT EXISTS photos_color_label ON photos(color_label);
CREATE INDEX IF NOT EXISTS photos_pick_flag ON photos(pick_flag);

-- Keywords: free-form text tags. A keyword is unique by name (case-insensitive via the
-- normalized column); the join table links photos to keywords.
CREATE TABLE IF NOT EXISTS keywords (
    keyword_id       INTEGER PRIMARY KEY AUTOINCREMENT,
    name             TEXT    NOT NULL,
    normalized_name  TEXT    NOT NULL,
    created_at_unix  INTEGER NOT NULL
);

CREATE UNIQUE INDEX IF NOT EXISTS keywords_normalized ON keywords(normalized_name);

CREATE TABLE IF NOT EXISTS photo_keywords (
    photo_id         TEXT    NOT NULL REFERENCES photos(photo_id) ON DELETE CASCADE,
    keyword_id       INTEGER NOT NULL REFERENCES keywords(keyword_id) ON DELETE CASCADE,
    added_at_unix    INTEGER NOT NULL,
    PRIMARY KEY (photo_id, keyword_id)
);

CREATE INDEX IF NOT EXISTS photo_keywords_keyword ON photo_keywords(keyword_id);
"#;

/// Phase 2 (P2-9 Phase 6): smart collections — saved filter criteria as named collections.
///
/// A collection stores a name, the filter criteria as JSON (matching PhotoFilter's fields),
/// and the sort order. Collections are user-defined and can be created, edited, and deleted.
pub static MIGRATION_5_SQL: &str = r#"
-- Smart collections: saved filter criteria.
CREATE TABLE IF NOT EXISTS collections (
    collection_id    INTEGER PRIMARY KEY AUTOINCREMENT,
    name             TEXT    NOT NULL UNIQUE,
    filter_json      TEXT    NOT NULL,
    sort_order       INTEGER NOT NULL DEFAULT 0,
    created_at_unix  INTEGER NOT NULL,
    updated_at_unix  INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS collections_name ON collections(name);
"#;

/// Phase 2 (P2-10): full EXIF/GPS, editable IPTC/copyright/location, and XMP sidecar tracking.
///
/// Full camera EXIF/GPS (including rationals, UTC offsets, serial numbers and lens specs) is
/// stored as JSON in `exif_json`, while GPS coordinates and all user-editable IPTC Core /
/// rights / location fields are stored as normal SQLite columns so they can be indexed and
/// searched directly without JSON parsing.
pub static MIGRATION_6_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS photo_metadata (
    photo_id          TEXT    PRIMARY KEY REFERENCES photos(photo_id) ON DELETE CASCADE,
    exif_json         TEXT    NOT NULL DEFAULT '{}',

    title             TEXT    NOT NULL DEFAULT '',
    caption           TEXT    NOT NULL DEFAULT '',
    headline          TEXT    NOT NULL DEFAULT '',
    creator           TEXT    NOT NULL DEFAULT '',
    creator_title     TEXT    NOT NULL DEFAULT '',
    copyright         TEXT    NOT NULL DEFAULT '',
    copyright_marked  INTEGER,
    copyright_url     TEXT    NOT NULL DEFAULT '',
    usage_terms       TEXT    NOT NULL DEFAULT '',
    credit            TEXT    NOT NULL DEFAULT '',
    source            TEXT    NOT NULL DEFAULT '',
    instructions      TEXT    NOT NULL DEFAULT '',
    job_id            TEXT    NOT NULL DEFAULT '',
    caption_writer    TEXT    NOT NULL DEFAULT '',
    sublocation       TEXT    NOT NULL DEFAULT '',
    city              TEXT    NOT NULL DEFAULT '',
    state             TEXT    NOT NULL DEFAULT '',
    country           TEXT    NOT NULL DEFAULT '',
    country_code      TEXT    NOT NULL DEFAULT '',

    gps_latitude      REAL,
    gps_longitude     REAL,
    gps_altitude_m    REAL,

    sidecar_path      TEXT    NOT NULL DEFAULT '',
    sidecar_hash      TEXT    NOT NULL DEFAULT '',
    updated_at_unix   INTEGER NOT NULL DEFAULT 0
);

CREATE INDEX IF NOT EXISTS photo_metadata_creator ON photo_metadata(creator);
CREATE INDEX IF NOT EXISTS photo_metadata_copyright ON photo_metadata(copyright);
CREATE INDEX IF NOT EXISTS photo_metadata_city ON photo_metadata(city);
CREATE INDEX IF NOT EXISTS photo_metadata_country ON photo_metadata(country);
CREATE INDEX IF NOT EXISTS photo_metadata_gps ON photo_metadata(gps_latitude, gps_longitude);
"#;

/// Non-destructive duplicate keeper choices (which photo to keep for a content hash).
pub static MIGRATION_7_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS duplicate_keepers (
    content_hash TEXT PRIMARY KEY,
    photo_id TEXT NOT NULL UNIQUE REFERENCES photos(photo_id) ON DELETE CASCADE
);
"#;

/// P2-7: track last preview access so disk-cache limits can evict LRU payloads.
pub static MIGRATION_8_SQL: &str = r#"
ALTER TABLE previews ADD COLUMN accessed_at_unix INTEGER NOT NULL DEFAULT 0;
UPDATE previews SET accessed_at_unix = created_at_unix WHERE accessed_at_unix = 0;
CREATE INDEX IF NOT EXISTS previews_accessed_at ON previews(accessed_at_unix);
"#;

/// Phase 2: non-destructive edit state, its history, and performance preferences.
///
/// Edits are stored as plain columns rather than a serialised blob on purpose: a blob would
/// need a (de)serialisation dependency and would hide the parameter set from SQL, while
/// columns keep every parameter queryable, defaultable and migratable. Adding a parameter
/// later is an `ALTER TABLE ... ADD COLUMN` with an identity default, so old edits stay
/// valid without rewriting rows.
pub static MIGRATION_2_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS edits (
    photo_id         TEXT    PRIMARY KEY REFERENCES photos(photo_id) ON DELETE CASCADE,
    schema_version   INTEGER NOT NULL,
    exposure_stops   REAL    NOT NULL DEFAULT 0,
    temperature      REAL    NOT NULL DEFAULT 0,
    tint             REAL    NOT NULL DEFAULT 0,
    contrast         REAL    NOT NULL DEFAULT 0,
    saturation       REAL    NOT NULL DEFAULT 0,
    crop_x           REAL    NOT NULL DEFAULT 0,
    crop_y           REAL    NOT NULL DEFAULT 0,
    crop_width       REAL    NOT NULL DEFAULT 1,
    crop_height      REAL    NOT NULL DEFAULT 1,
    crop_enabled     INTEGER NOT NULL DEFAULT 0,
    revision         INTEGER NOT NULL DEFAULT 1,
    engine_version   TEXT    NOT NULL DEFAULT '',
    updated_at_unix  INTEGER NOT NULL DEFAULT 0
);

-- Append-only log of every committed edit state, per photo. This is what makes undo and
-- redo survive a restart and what makes an edit reproducible: the render report names the
-- revision it used.
CREATE TABLE IF NOT EXISTS edit_history (
    id               INTEGER PRIMARY KEY AUTOINCREMENT,
    photo_id         TEXT    NOT NULL REFERENCES photos(photo_id) ON DELETE CASCADE,
    revision         INTEGER NOT NULL,
    schema_version   INTEGER NOT NULL,
    exposure_stops   REAL    NOT NULL,
    temperature      REAL    NOT NULL,
    tint             REAL    NOT NULL,
    contrast         REAL    NOT NULL,
    saturation       REAL    NOT NULL,
    crop_x           REAL    NOT NULL,
    crop_y           REAL    NOT NULL,
    crop_width       REAL    NOT NULL,
    crop_height      REAL    NOT NULL,
    crop_enabled     INTEGER NOT NULL,
    engine_version   TEXT    NOT NULL DEFAULT '',
    created_at_unix  INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS edit_history_photo ON edit_history(photo_id, revision);

-- Performance and cache preferences (spec section 6). Key/value text keeps this table
-- open-ended without a migration per setting; the keys Latent writes are documented in
-- `latent_app::Preferences`.
CREATE TABLE IF NOT EXISTS preferences (
    key              TEXT    PRIMARY KEY,
    value            TEXT    NOT NULL,
    updated_at_unix  INTEGER NOT NULL
);
"#;

/// BLAKE3 checksum of a migration's SQL, in hex.
pub fn checksum(sql: &str) -> String {
    blake3::hash(sql.as_bytes()).to_hex().to_string()
}

/// Validate the migration list itself: versions must start at 1 and increase by exactly
/// one, and no two migrations may share a version. A gap would mean a catalog could never
/// reach [`CURRENT_SCHEMA_VERSION`].
pub fn validate_migrations() -> Result<()> {
    if MIGRATIONS.is_empty() {
        return Err(Error::Migration {
            version: 0,
            reason: "no migrations are defined".into(),
        });
    }
    for (i, m) in MIGRATIONS.iter().enumerate() {
        let expected = (i + 1) as i64;
        if m.version != expected {
            return Err(Error::Migration {
                version: m.version,
                reason: format!(
                    "migrations must be contiguous from 1; position {i} has version {} (expected {expected})",
                    m.version
                ),
            });
        }
        if m.sql.trim().is_empty() {
            return Err(Error::Migration {
                version: m.version,
                reason: "migration has empty SQL".into(),
            });
        }
    }
    let last = MIGRATIONS.last().map(|m| m.version).unwrap_or(0);
    if last != CURRENT_SCHEMA_VERSION {
        return Err(Error::Migration {
            version: last,
            reason: format!(
                "CURRENT_SCHEMA_VERSION is {CURRENT_SCHEMA_VERSION} but the newest migration is {last}"
            ),
        });
    }
    Ok(())
}

/// An applied migration as recorded in the database.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppliedMigration {
    /// Schema version.
    pub version: i64,
    /// Description recorded when it was applied.
    pub description: String,
    /// Checksum of the SQL that was applied.
    pub checksum: String,
    /// Unix seconds when it was applied.
    pub applied_at_unix: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_migration_list_is_well_formed() {
        validate_migrations().expect("shipped migrations must be valid");
    }

    #[test]
    fn checksums_are_stable_and_content_sensitive() {
        let sql = MIGRATIONS[0].sql;
        assert_eq!(checksum(sql), checksum(sql));
        assert_ne!(checksum(sql), checksum(&format!("{sql}\n")));
        assert_eq!(checksum(sql).len(), 64, "BLAKE3 hex digest length");
    }

    #[test]
    fn the_initial_migration_creates_every_table_it_claims_to() {
        // If a table is dropped from the SQL but not from the code that queries it, this
        // is where it shows up rather than at first use on a real catalog.
        let sql = MIGRATIONS[0].sql;
        for table in [
            "catalog",
            "photos",
            "previews",
            "import_log",
            "schema_migrations",
        ] {
            assert!(
                sql.contains(&format!("CREATE TABLE IF NOT EXISTS {table}")),
                "migration does not create table `{table}`"
            );
        }
    }

    #[test]
    fn the_initial_migration_indexes_the_columns_imports_filter_on() {
        let sql = MIGRATIONS[0].sql;
        for index in [
            "photos_path",
            "photos_content_hash",
            "photos_captured_at",
            "import_log_path",
        ] {
            assert!(sql.contains(index), "missing index `{index}`");
        }
        // file_path must be unique, or a folder import could double-insert a photo.
        assert!(
            sql.contains("CREATE UNIQUE INDEX IF NOT EXISTS photos_path ON photos(file_path)"),
            "photos.file_path must have a unique index"
        );
    }
}
