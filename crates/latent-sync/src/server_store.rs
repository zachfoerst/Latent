//! Mac-side sync state: authorised devices, pairing requests, shared assets, the edit
//! document per asset with per-field revisions, every applied op, preserved conflicts and
//! a full revision history.
//!
//! Lives in its own SQLite file beside the catalog (`sync.sqlite`). It is the only writer
//! of synchronised edit state; the desktop UI reaches it through
//! [`ServerStore::apply_local_edit`] (spec §3: integrations never write the database
//! directly). Reconciliation with the desktop's own edit persistence is described in
//! docs/decisions/0005-edit-params-v1.md.
//!
//! ## Merge rule (per field)
//!
//! An incoming op carries `base_revision`, the revision the device had seen. For each field:
//!
//! * the field was last changed at a revision `<= base_revision` → the device saw it; apply;
//! * it was last changed after that **by the same device** → that change is earlier in the
//!   device's own FIFO outbox, so this op supersedes it; apply;
//! * it was last changed after that by someone else and the values are equal → nothing to do;
//! * otherwise → **conflict**: the server keeps its value, the incoming value is stored in
//!   `conflicts`, and both are reported. Nothing is silently dropped.
//!
//! Independent fields merge (phone exposure + Mac crop both survive).

use crate::protocol::{AssetRecord, ConflictInfo, CullingField, CullingState, Op, OpResult};
use latent_edit::{EditParams, Field};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::Value;
use std::path::{Path, PathBuf};

mod desktop;
pub use desktop::{DesktopEdits, LocalAsset, TimelineEntry};

/// Origin name for edits made on the Mac itself.
pub const DESKTOP_ORIGIN: &str = "desktop";

/// Store errors.
#[derive(Debug)]
pub enum StoreError {
    /// SQLite.
    Db(rusqlite::Error),
    /// Not found / invalid input.
    Invalid(String),
}
impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StoreError::Db(e) => write!(f, "sync store: {e}"),
            StoreError::Invalid(s) => write!(f, "{s}"),
        }
    }
}
impl std::error::Error for StoreError {}
impl From<rusqlite::Error> for StoreError {
    fn from(e: rusqlite::Error) -> Self {
        StoreError::Db(e)
    }
}
/// Result alias.
pub type Result<T> = std::result::Result<T, StoreError>;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS devices (
    device_id TEXT PRIMARY KEY,
    public_key TEXT NOT NULL UNIQUE,
    name TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('authorized','revoked')),
    paired_at INTEGER NOT NULL,
    revoked_at INTEGER,
    last_seen INTEGER
);
CREATE TABLE IF NOT EXISTS pairing_requests (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    public_key TEXT NOT NULL,
    device_id TEXT NOT NULL,
    device_name TEXT NOT NULL,
    sas TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('pending','approved','denied','expired'))
);
CREATE INDEX IF NOT EXISTS pairing_created ON pairing_requests(created_at);
CREATE TABLE IF NOT EXISTS assets (
    asset_id TEXT PRIMARY KEY,
    shared INTEGER NOT NULL,
    file_name TEXT NOT NULL,
    camera TEXT NOT NULL,
    capture_time INTEGER,
    preview_path TEXT NOT NULL,
    preview_hash TEXT NOT NULL,
    preview_size INTEGER NOT NULL,
    preview_width INTEGER NOT NULL,
    preview_height INTEGER NOT NULL,
    source_width INTEGER NOT NULL,
    source_height INTEGER NOT NULL,
    revision INTEGER NOT NULL DEFAULT 0,
    params TEXT NOT NULL,
    change_seq INTEGER NOT NULL,
    session_id TEXT NOT NULL DEFAULT '',
    session_name TEXT NOT NULL DEFAULT '',
    folder TEXT NOT NULL DEFAULT '',
    rating INTEGER NOT NULL DEFAULT 0,
    color_label INTEGER NOT NULL DEFAULT 0,
    pick_flag INTEGER NOT NULL DEFAULT 0,
    keywords TEXT NOT NULL DEFAULT '[]'
);
CREATE TABLE IF NOT EXISTS field_versions (
    asset_id TEXT NOT NULL,
    field TEXT NOT NULL,
    revision INTEGER NOT NULL,
    origin TEXT NOT NULL,
    PRIMARY KEY (asset_id, field)
);
CREATE TABLE IF NOT EXISTS history (
    asset_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    params TEXT NOT NULL,
    origin TEXT NOT NULL,
    op_id TEXT,
    PRIMARY KEY (asset_id, revision)
);
CREATE TABLE IF NOT EXISTS applied_ops (
    op_id TEXT PRIMARY KEY,
    device_id TEXT NOT NULL,
    asset_id TEXT NOT NULL,
    result TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS conflicts (
    conflict_id INTEGER PRIMARY KEY AUTOINCREMENT,
    asset_id TEXT NOT NULL,
    field TEXT NOT NULL,
    op_id TEXT NOT NULL,
    device_id TEXT NOT NULL,
    incoming_value TEXT NOT NULL,
    base_revision INTEGER NOT NULL,
    server_value TEXT NOT NULL,
    server_revision INTEGER NOT NULL,
    server_origin TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('open','resolved')),
    resolution TEXT,
    change_seq INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS open_conflict_fields ON conflicts(asset_id,field) WHERE state='open';
"#;

/// A device row.
#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    /// Id.
    pub device_id: String,
    /// Public key hex.
    pub public_key: String,
    /// Name.
    pub name: String,
    /// "authorized" / "revoked".
    pub status: String,
    /// Last connection, Unix seconds.
    pub last_seen: Option<i64>,
}

/// A pending pairing request.
#[derive(Clone, Debug, PartialEq)]
pub struct PairingRequest {
    /// Row id.
    pub id: i64,
    /// Device id.
    pub device_id: String,
    /// Device name.
    pub device_name: String,
    /// "pending" etc.
    pub state: String,
    /// Created, Unix seconds.
    pub created_at: i64,
}

/// Inputs to share an asset.
#[derive(Clone, Debug, Default)]
pub struct NewAsset {
    /// Id.
    pub asset_id: String,
    /// File name.
    pub file_name: String,
    /// Camera.
    pub camera: String,
    /// Capture time.
    pub capture_time_unix: Option<i64>,
    /// Path of the `.lsp` file.
    pub preview_path: PathBuf,
    /// BLAKE3 of the file.
    pub preview_hash: String,
    /// Size.
    pub preview_size: u64,
    /// Preview size.
    pub preview_width: u32,
    /// Preview size.
    pub preview_height: u32,
    /// Source size.
    pub source_width: u32,
    /// Source size.
    pub source_height: u32,
    /// Star rating (0..=5).
    pub rating: u8,
    /// Color label (0..=5).
    pub color_label: u8,
    /// Pick flag (-1..=1).
    pub pick_flag: i8,
    /// Catalog keywords.
    pub keywords: Vec<String>,
    /// Session catalog key (empty if not from a Session).
    pub session_id: String,
    /// Session display name.
    pub session_name: String,
    /// Session folder wire name (`capture` / `selects` / …).
    pub folder: String,
}

impl NewAsset {
    /// Share inputs with no session membership (free catalog).
    pub fn without_session(
        asset_id: String,
        file_name: String,
        camera: String,
        capture_time_unix: Option<i64>,
        preview_path: PathBuf,
        preview_hash: String,
        preview_size: u64,
        preview_width: u32,
        preview_height: u32,
        source_width: u32,
        source_height: u32,
    ) -> Self {
        NewAsset {
            asset_id,
            file_name,
            camera,
            capture_time_unix,
            preview_path,
            preview_hash,
            preview_size,
            preview_width,
            preview_height,
            source_width,
            source_height,
            session_id: String::new(),
            session_name: String::new(),
            folder: String::new(),
            ..Default::default()
        }
    }
}

/// Pairing requests older than this are expired.
pub const PAIRING_TTL_SECS: i64 = 300;

fn column_exists(conn: &Connection, table: &str, column: &str) -> Result<bool> {
    let mut st = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let names = st.query_map([], |r| r.get::<_, String>(1))?;
    for n in names {
        if n? == column {
            return Ok(true);
        }
    }
    Ok(false)
}

fn migrate_session_columns(conn: &Connection) -> Result<()> {
    if !column_exists(conn, "assets", "session_id")? {
        conn.execute("ALTER TABLE assets ADD COLUMN session_id TEXT NOT NULL DEFAULT ''", [])?;
    }
    if !column_exists(conn, "assets", "session_name")? {
        conn.execute("ALTER TABLE assets ADD COLUMN session_name TEXT NOT NULL DEFAULT ''", [])?;
    }
    if !column_exists(conn, "assets", "folder")? {
        conn.execute("ALTER TABLE assets ADD COLUMN folder TEXT NOT NULL DEFAULT ''", [])?;
    }
    Ok(())
}

/// The Mac-side store.
pub struct ServerStore {
    conn: Connection,
    /// Absolute path of `sync.sqlite` (Keychain account on macOS).
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    path: PathBuf,
}

/// Seconds since the epoch (used only for display and expiry, never for ordering).
pub fn now_unix() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn jv(s: &str) -> Value {
    serde_json::from_str(s).unwrap_or(Value::Null)
}

impl ServerStore {
    /// Open or create.
    pub fn open(path: &Path) -> Result<ServerStore> {
        crate::private::prepare(path).map_err(|e| StoreError::Invalid(e.to_string()))?;
        let conn = Connection::open(path)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.execute_batch(SCHEMA)?;
        Self::ensure_culling_columns(&conn)?;
        conn.execute_batch(desktop::DESKTOP_SCHEMA)?;
        migrate_session_columns(&conn)?;
        conn.execute("INSERT OR IGNORE INTO meta(key,value) VALUES ('schema','latent-sync-server/1')", [])?;
        conn.execute("INSERT OR IGNORE INTO meta(key,value) VALUES ('change_seq','0')", [])?;
        // Repair snapshots written before commit_revision refreshed open conflicts.
        // Pull always includes open conflicts, even when the cursor is up to date.
        if !conn.query_row("SELECT EXISTS(SELECT 1 FROM meta WHERE key='conflict_refresh_v1')", [], |r| r.get::<_, bool>(0))? {
            let tx = conn.unchecked_transaction()?;
            tx.execute_batch(
                "UPDATE conflicts AS c SET server_revision=f.revision, server_origin=f.origin,
                   server_value=CASE f.field WHEN 'culling.rating' THEN CAST(a.rating AS TEXT)
                   WHEN 'culling.color_label' THEN CAST(a.color_label AS TEXT) WHEN 'culling.pick_flag' THEN CAST(a.pick_flag AS TEXT)
                   ELSE a.params -> ('$.' || f.field) END, change_seq=a.change_seq
                 FROM field_versions AS f JOIN assets AS a ON a.asset_id=f.asset_id
                 WHERE c.asset_id=f.asset_id AND c.field=f.field AND c.state='open'
                   AND c.server_revision < f.revision;
                 INSERT OR IGNORE INTO meta(key,value) VALUES ('conflict_refresh_v1','1');"
            )?;
            tx.commit()?;
        }
        crate::private::secure_files(path).map_err(|e| StoreError::Invalid(e.to_string()))?;
        let path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        Ok(ServerStore { conn, path })
    }

    fn ensure_culling_columns(conn: &Connection) -> Result<()> {
        let mut st = conn.prepare("PRAGMA table_info(assets)")?;
        let cols: Vec<String> = st.query_map([], |r| r.get::<_, String>(1))?.collect::<std::result::Result<_, _>>()?;
        for (name, ddl) in [
            ("rating", "ALTER TABLE assets ADD COLUMN rating INTEGER NOT NULL DEFAULT 0"),
            ("color_label", "ALTER TABLE assets ADD COLUMN color_label INTEGER NOT NULL DEFAULT 0"),
            ("pick_flag", "ALTER TABLE assets ADD COLUMN pick_flag INTEGER NOT NULL DEFAULT 0"),
            ("keywords", "ALTER TABLE assets ADD COLUMN keywords TEXT NOT NULL DEFAULT '[]'"),
        ] {
            if !cols.iter().any(|c| c == name) {
                conn.execute(ddl, [])?;
            }
        }
        Ok(())
    }

    fn meta(&self, key: &str) -> Result<Option<String>> {
        Ok(self.conn.query_row("SELECT value FROM meta WHERE key=?1", [key], |r| r.get(0)).optional()?)
    }

    fn set_meta(conn: &Connection, key: &str, value: &str) -> Result<()> {
        conn.execute("INSERT INTO meta(key,value) VALUES (?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value", params![key, value])?;
        Ok(())
    }

    fn next_seq(conn: &Connection) -> Result<i64> {
        let v: String = conn.query_row("SELECT value FROM meta WHERE key='change_seq'", [], |r| r.get(0))?;
        let n = v.parse::<i64>().unwrap_or(0) + 1;
        Self::set_meta(conn, "change_seq", &n.to_string())?;
        Ok(n)
    }

    /// Stored server identity (hex), creating one on first use.
    ///
    /// On macOS the key lives in the Keychain (P3-9). A value still present in
    /// `sync.sqlite` is migrated once and then deleted from the database.
    pub fn identity_hex(&self, generate: impl FnOnce() -> String) -> Result<String> {
        #[cfg(target_os = "macos")]
        {
            match crate::mac_identity::load(&self.path) {
                Ok(Some(v)) => return Ok(v),
                Ok(None) => {}
                Err(e) => return Err(StoreError::Invalid(e)),
            }
            if let Some(v) = self.meta("identity")? {
                crate::mac_identity::save(&self.path, &v).map_err(StoreError::Invalid)?;
                self.conn.execute("DELETE FROM meta WHERE key='identity'", [])?;
                return Ok(v);
            }
            let v = generate();
            crate::mac_identity::save(&self.path, &v).map_err(StoreError::Invalid)?;
            return Ok(v);
        }
        #[cfg(not(target_os = "macos"))]
        {
            if let Some(v) = self.meta("identity")? {
                return Ok(v);
            }
            let v = generate();
            Self::set_meta(&self.conn, "identity", &v)?;
            Ok(v)
        }
    }

    /// Server display name.
    pub fn server_name(&self) -> Result<String> {
        Ok(self.meta("server_name")?.unwrap_or_else(|| "Latent on Mac".into()))
    }

    /// Set display name.
    pub fn set_server_name(&self, name: &str) -> Result<()> {
        Self::set_meta(&self.conn, "server_name", name)
    }

    // ---- devices and pairing -------------------------------------------------------

    /// Look up a device by public key.
    pub fn device_by_key(&self, public_hex: &str) -> Result<Option<Device>> {
        Ok(self
            .conn
            .query_row(
                "SELECT device_id, public_key, name, status, last_seen FROM devices WHERE public_key=?1",
                [public_hex],
                |r| Ok(Device { device_id: r.get(0)?, public_key: r.get(1)?, name: r.get(2)?, status: r.get(3)?, last_seen: r.get(4)? }),
            )
            .optional()?)
    }

    /// True when the key belongs to an authorised (not revoked) device.
    pub fn is_authorized(&self, public_hex: &str) -> Result<bool> {
        Ok(self.device_by_key(public_hex)?.map(|d| d.status == "authorized").unwrap_or(false))
    }

    /// Record a connection.
    pub fn touch_device(&self, public_hex: &str) -> Result<()> {
        self.conn.execute("UPDATE devices SET last_seen=?2 WHERE public_key=?1", params![public_hex, now_unix()])?;
        Ok(())
    }

    /// All devices.
    pub fn devices(&self) -> Result<Vec<Device>> {
        let mut st = self.conn.prepare("SELECT device_id, public_key, name, status, last_seen FROM devices ORDER BY paired_at")?;
        let rows = st.query_map([], |r| Ok(Device { device_id: r.get(0)?, public_key: r.get(1)?, name: r.get(2)?, status: r.get(3)?, last_seen: r.get(4)? }))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Revoke a device by id (or unique id prefix). Takes effect on the device's next request.
    pub fn revoke(&self, device_prefix: &str) -> Result<Device> {
        let matches: Vec<Device> = self.devices()?.into_iter().filter(|d| d.device_id.starts_with(device_prefix)).collect();
        if matches.len() != 1 {
            return Err(StoreError::Invalid(format!("{} devices match `{device_prefix}`", matches.len())));
        }
        self.conn.execute(
            "UPDATE devices SET status='revoked', revoked_at=?2 WHERE device_id=?1",
            params![matches[0].device_id, now_unix()],
        )?;
        Ok(matches[0].clone())
    }

    /// Record a pairing request; returns its id.
    pub fn create_pairing_request(&self, public_hex: &str, device_id: &str, name: &str, sas: &str) -> Result<i64> {
        // One write statement serialises admission across all connection threads.
        // Count recently denied/approved attempts too, even when the peer rotates keys.
        let now = now_unix();
        let inserted = self.conn.execute(
            "INSERT INTO pairing_requests(public_key, device_id, device_name, sas, created_at, state)
             SELECT ?1,?2,?3,?4,?5,'pending'
             WHERE (SELECT count(*) FROM pairing_requests WHERE state='pending' AND created_at > ?6) < 4
               AND (SELECT count(*) FROM pairing_requests WHERE created_at > ?5-60) < 12",
            params![public_hex, device_id, name, sas, now, now - PAIRING_TTL_SECS],
        )?;
        if inserted == 0 {
            return Err(StoreError::Invalid("too many pairing requests, try again later".into()));
        }
        Ok(self.conn.last_insert_rowid())
    }

    /// Pending (unexpired) requests.
    pub fn pending_pairings(&self) -> Result<Vec<PairingRequest>> {
        self.conn.execute(
            "UPDATE pairing_requests SET state='expired' WHERE state='pending' AND created_at <= ?1",
            [now_unix() - PAIRING_TTL_SECS],
        )?;
        let mut st = self.conn.prepare("SELECT id, device_id, device_name, state, created_at FROM pairing_requests WHERE state='pending' ORDER BY id")?;
        let rows = st.query_map([], |r| Ok(PairingRequest { id: r.get(0)?, device_id: r.get(1)?, device_name: r.get(2)?, state: r.get(3)?, created_at: r.get(4)? }))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// State of one request.
    pub fn pairing_state(&self, id: i64) -> Result<String> {
        Ok(self.conn.query_row("SELECT state FROM pairing_requests WHERE id=?1", [id], |r| r.get(0))?)
    }

    /// Approve only the unexpired request matching both values shown on the phone.
    pub fn approve(&mut self, id: i64, sas: &str) -> Result<PairingRequest> {
        if sas.len() != 6 || !sas.bytes().all(|b| b.is_ascii_digit()) {
            return Err(StoreError::Invalid("expected a six-digit code".into()));
        }
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (key, device_id, name, created_at): (String, String, String, i64) = tx
            .query_row(
                "SELECT public_key, device_id, device_name, created_at FROM pairing_requests
                 WHERE id=?1 AND state='pending' AND sas=?2 AND created_at > ?3",
                params![id, sas, now_unix() - PAIRING_TTL_SECS],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?
            .ok_or_else(|| StoreError::Invalid("no pending request matches that ID and code".into()))?;
        tx.execute("UPDATE pairing_requests SET state='approved' WHERE id=?1", [id])?;
        tx.execute(
            "INSERT INTO devices(device_id, public_key, name, status, paired_at) VALUES (?1,?2,?3,'authorized',?4)
             ON CONFLICT(device_id) DO UPDATE SET status='authorized', name=excluded.name, revoked_at=NULL, paired_at=excluded.paired_at",
            params![device_id, key, name, now_unix()],
        )?;
        tx.commit()?;
        Ok(PairingRequest { id, device_id, device_name: name, state: "approved".into(), created_at })
    }

    /// Deny a pending request by id.
    pub fn deny(&self, id: i64) -> Result<()> {
        self.conn.execute("UPDATE pairing_requests SET state='denied' WHERE id=?1 AND state='pending'", [id])?;
        Ok(())
    }

    // ---- assets --------------------------------------------------------------------

    /// Share (or re-share / refresh the preview of) an asset.
    pub fn share_asset(&mut self, a: &NewAsset) -> Result<()> {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let seq = Self::next_seq(&tx)?;
        let culling = CullingState { rating: a.rating, color_label: a.color_label, pick_flag: a.pick_flag }.sanitised();
        let kw_json = serde_json::to_string(&a.keywords).unwrap_or_else(|_| "[]".into());
        tx.execute(
            "INSERT INTO assets(asset_id, shared, file_name, camera, capture_time, preview_path, preview_hash, preview_size,
                 preview_width, preview_height, source_width, source_height, revision, params, change_seq,
                 rating, color_label, pick_flag, keywords, session_id, session_name, folder)
             VALUES (?1,1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,0,?12,?13,?14,?15,?16,?17,?18,?19,?20)
             ON CONFLICT(asset_id) DO UPDATE SET shared=1, file_name=excluded.file_name, camera=excluded.camera,
                 capture_time=excluded.capture_time, preview_path=excluded.preview_path, preview_hash=excluded.preview_hash,
                 preview_size=excluded.preview_size, preview_width=excluded.preview_width, preview_height=excluded.preview_height,
                 source_width=excluded.source_width, source_height=excluded.source_height, change_seq=excluded.change_seq,
                 keywords=excluded.keywords, session_id=excluded.session_id,
                 session_name=excluded.session_name, folder=excluded.folder,
                 rating=CASE WHEN assets.revision = 0 AND assets.rating = 0 THEN excluded.rating ELSE assets.rating END,
                 color_label=CASE WHEN assets.revision = 0 AND assets.color_label = 0 THEN excluded.color_label ELSE assets.color_label END,
                 pick_flag=CASE WHEN assets.revision = 0 AND assets.pick_flag = 0 THEN excluded.pick_flag ELSE assets.pick_flag END",
            params![
                a.asset_id, a.file_name, a.camera, a.capture_time_unix, a.preview_path.to_string_lossy(), a.preview_hash,
                a.preview_size as i64, a.preview_width, a.preview_height, a.source_width, a.source_height,
                EditParams::default().to_json(), seq,
                culling.rating as i64, culling.color_label as i64, culling.pick_flag as i64, kw_json, a.session_id, a.session_name, a.folder
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Stop sharing (edits and history are kept).
    pub fn unshare_asset(&mut self, asset_id: &str) -> Result<()> {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let seq = Self::next_seq(&tx)?;
        let n = tx.execute("UPDATE assets SET shared=0, change_seq=?2 WHERE asset_id=?1", params![asset_id, seq])?;
        if n == 0 {
            return Err(StoreError::Invalid(format!("asset {asset_id} is not shared")));
        }
        tx.commit()?;
        Ok(())
    }

    fn record(r: &rusqlite::Row<'_>) -> rusqlite::Result<AssetRecord> {
        let kw_str: String = r.get(17)?;
        let keywords: Vec<String> = serde_json::from_str(&kw_str).unwrap_or_default();
        Ok(AssetRecord {
            asset_id: r.get(0)?,
            shared: r.get::<_, i64>(1)? != 0,
            file_name: r.get(2)?,
            camera: r.get(3)?,
            capture_time_unix: r.get(4)?,
            preview_hash: r.get(5)?,
            preview_size: r.get::<_, i64>(6)? as u64,
            preview_width: r.get(7)?,
            preview_height: r.get(8)?,
            source_width: r.get(9)?,
            source_height: r.get(10)?,
            revision: r.get(11)?,
            params: r.get(12)?,
            change_seq: r.get(13)?,
            rating: (r.get::<_, i64>(14)?).clamp(0, 5) as u8,
            color_label: (r.get::<_, i64>(15)?).clamp(0, 5) as u8,
            pick_flag: (r.get::<_, i64>(16)?).clamp(-1, 1) as i8,
            keywords,
            session_id: r.get::<_, Option<String>>(18)?.unwrap_or_default(),
            session_name: r.get::<_, Option<String>>(19)?.unwrap_or_default(),
            folder: r.get::<_, Option<String>>(20)?.unwrap_or_default(),

        })
    }

    const RECORD_COLS: &'static str = "asset_id, shared, file_name, camera, capture_time, preview_hash, preview_size, preview_width, preview_height, source_width, source_height, revision, params, change_seq, rating, color_label, pick_flag, keywords, session_id, session_name, folder";

    /// One asset.
    pub fn asset(&self, asset_id: &str) -> Result<Option<AssetRecord>> {
        Ok(self
            .conn
            .query_row(&format!("SELECT {} FROM assets WHERE asset_id=?1", Self::RECORD_COLS), [asset_id], Self::record)
            .optional()?)
    }

    /// All assets (shared or not).
    pub fn assets(&self) -> Result<Vec<AssetRecord>> {
        let mut st = self.conn.prepare(&format!("SELECT {} FROM assets ORDER BY capture_time, file_name", Self::RECORD_COLS))?;
        let rows = st.query_map([], Self::record)?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Changes after `since`, plus the new cursor. Rows that were never shared (the desktop's
    /// edit state for photos it has not offered to any device) are not sent; an unshared row
    /// that *was* shared still is, so devices learn it went away.
    pub fn changes_since(&self, since: i64) -> Result<(Vec<AssetRecord>, i64)> {
        let tx = self.conn.unchecked_transaction()?;
        let mut st = tx.prepare(&format!("SELECT {} FROM assets WHERE change_seq > ?1 AND preview_hash != '' ORDER BY change_seq", Self::RECORD_COLS))?;
        let rows: Vec<AssetRecord> = st.query_map([since], Self::record)?.collect::<std::result::Result<_, _>>()?;
        let cursor: String = tx.query_row("SELECT value FROM meta WHERE key='change_seq'", [], |r| r.get(0))?;
        Ok((rows, cursor.parse().unwrap_or(0)))
    }

    /// Path and hash of a shared asset's preview file.
    pub fn preview_file(&self, asset_id: &str) -> Result<Option<(PathBuf, String, u64)>> {
        Ok(self
            .conn
            .query_row(
                "SELECT preview_path, preview_hash, preview_size FROM assets WHERE asset_id=?1 AND shared=1",
                [asset_id],
                |r| Ok((PathBuf::from(r.get::<_, String>(0)?), r.get(1)?, r.get::<_, i64>(2)? as u64)),
            )
            .optional()?)
    }

    // ---- edits ---------------------------------------------------------------------

    /// Current parameters and revision.
    pub fn edit_state(&self, asset_id: &str) -> Result<(EditParams, i64)> {
        let (p, r): (String, i64) = self
            .conn
            .query_row("SELECT params, revision FROM assets WHERE asset_id=?1", [asset_id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?
            .ok_or_else(|| StoreError::Invalid(format!("unknown asset {asset_id}")))?;
        Ok((EditParams::from_json(&p).map_err(|e| StoreError::Invalid(e.to_string()))?, r))
    }

    /// Revision history (revision, params JSON, origin).
    pub fn history(&self, asset_id: &str) -> Result<Vec<(i64, String, String)>> {
        let mut st = self.conn.prepare("SELECT revision, params, origin FROM history WHERE asset_id=?1 ORDER BY revision")?;
        let rows = st.query_map([asset_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Current culling state of an asset.
    pub fn culling_state(&self, asset_id: &str) -> Result<CullingState> {
        Self::load_culling(&self.conn, asset_id)
    }

    fn load_culling(tx: &Connection, asset_id: &str) -> Result<CullingState> {
        let (r, c, p): (i64, i64, i64) = tx
            .query_row("SELECT rating, color_label, pick_flag FROM assets WHERE asset_id=?1", [asset_id], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .optional()?
            .ok_or_else(|| StoreError::Invalid(format!("unknown asset {asset_id}")))?;
        Ok(CullingState {
            rating: r.clamp(0, 5) as u8,
            color_label: c.clamp(0, 5) as u8,
            pick_flag: p.clamp(-1, 1) as i8,
        })
    }

    /// Apply culling metadata changes made on the Mac. Returns the new revision (or current
    /// revision if nothing changed).
    pub fn apply_local_culling(
        &mut self,
        asset_id: &str,
        rating: Option<u8>,
        color_label: Option<u8>,
        pick_flag: Option<i8>,
        keywords: Option<&[String]>,
    ) -> Result<i64> {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (_, rev) = Self::load(&tx, asset_id)?;
        let current = Self::load_culling(&tx, asset_id)?;
        let next = CullingState {
            rating: rating.unwrap_or(current.rating),
            color_label: color_label.unwrap_or(current.color_label),
            pick_flag: pick_flag.unwrap_or(current.pick_flag),
        }
        .sanitised();
        let changed = current.diff(next);
        let kw_changed = if let Some(kws) = keywords {
            let cur_kw: String = tx.query_row("SELECT keywords FROM assets WHERE asset_id=?1", [asset_id], |r| r.get(0))?;
            let next_kw = serde_json::to_string(kws).unwrap_or_else(|_| "[]".into());
            if cur_kw != next_kw {
                tx.execute("UPDATE assets SET keywords=?2 WHERE asset_id=?1", params![asset_id, next_kw])?;
                true
            } else {
                false
            }
        } else {
            false
        };
        if changed.is_empty() && !kw_changed {
            return Ok(rev);
        }
        let new_rev = if changed.is_empty() {
            let seq = Self::next_seq(&tx)?;
            tx.execute("UPDATE assets SET change_seq=?2 WHERE asset_id=?1", params![asset_id, seq])?;
            rev
        } else {
            let new_rev = rev + 1;
            let seq = Self::next_seq(&tx)?;
            tx.execute(
                "UPDATE assets SET rating=?2, color_label=?3, pick_flag=?4, revision=?5, change_seq=?6 WHERE asset_id=?1",
                params![asset_id, next.rating as i64, next.color_label as i64, next.pick_flag as i64, new_rev, seq],
            )?;
            Self::record_culling_versions(&tx, asset_id, &changed, &next, new_rev, DESKTOP_ORIGIN)?;
            new_rev
        };
        tx.commit()?;
        Ok(new_rev)
    }

    fn record_culling_versions(
        tx: &Connection, asset_id: &str, fields: &[CullingField], state: &CullingState,
        revision: i64, origin: &str,
    ) -> Result<()> {
        for field in fields {
            tx.execute(
                "INSERT INTO field_versions(asset_id, field, revision, origin) VALUES (?1,?2,?3,?4)
                 ON CONFLICT(asset_id, field) DO UPDATE SET revision=excluded.revision, origin=excluded.origin",
                params![asset_id, field.name(), revision, origin],
            )?;
            tx.execute(
                "UPDATE conflicts SET server_value=?3, server_revision=?4, server_origin=?5,
                 change_seq=(SELECT change_seq FROM assets WHERE asset_id=?1)
                 WHERE asset_id=?1 AND field=?2 AND state='open'",
                params![asset_id, field.name(), state.get_field(*field).to_string(), revision, origin],
            )?;
        }
        Ok(())
    }

    /// Apply an edit made on the Mac (authoritative; no conflict check because the Mac edits
    /// its own current state). Returns the new revision.
    pub fn apply_local_edit(&mut self, asset_id: &str, changes: &[(Field, Value)]) -> Result<i64> {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (mut params, rev) = Self::load(&tx, asset_id)?;
        let mut changed = vec![];
        for (f, v) in changes {
            let before = params.get_field(*f);
            params.set_field(*f, v).map_err(|e| StoreError::Invalid(e.to_string()))?;
            if params.get_field(*f) != before {
                changed.push(*f);
            }
        }
        if changed.is_empty() {
            return Ok(rev);
        }
        desktop::adopt_current(&tx, asset_id)?;
        let new_rev = Self::commit_revision(&tx, asset_id, rev, &params, &changed, DESKTOP_ORIGIN, None)?;
        tx.commit()?;
        Ok(new_rev)
    }

    fn load(tx: &Connection, asset_id: &str) -> Result<(EditParams, i64)> {
        let (p, r): (String, i64) = tx
            .query_row("SELECT params, revision FROM assets WHERE asset_id=?1", [asset_id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?
            .ok_or_else(|| StoreError::Invalid(format!("unknown asset {asset_id}")))?;
        Ok((EditParams::from_json(&p).map_err(|e| StoreError::Invalid(e.to_string()))?, r))
    }

    fn commit_revision(
        tx: &Connection,
        asset_id: &str,
        rev: i64,
        params: &EditParams,
        changed: &[Field],
        origin: &str,
        op_id: Option<&str>,
    ) -> Result<i64> {
        let new_rev = rev + 1;
        let seq = Self::next_seq(tx)?;
        let json = params.to_json();
        tx.execute("UPDATE assets SET params=?2, revision=?3, change_seq=?4 WHERE asset_id=?1", params![asset_id, json, new_rev, seq])?;
        for f in changed {
            tx.execute(
                "INSERT INTO field_versions(asset_id, field, revision, origin) VALUES (?1,?2,?3,?4)
                 ON CONFLICT(asset_id, field) DO UPDATE SET revision=excluded.revision, origin=excluded.origin",
                params![asset_id, f.name(), new_rev, origin],
            )?;
            tx.execute(
                "UPDATE conflicts SET server_value=?3, server_revision=?4, server_origin=?5, change_seq=?6
                 WHERE asset_id=?1 AND field=?2 AND state='open'",
                params![asset_id, f.name(), params.get_field(*f).to_string(), new_rev, origin, seq],
            )?;
        }
        tx.execute(
            "INSERT INTO history(asset_id, revision, params, origin, op_id) VALUES (?1,?2,?3,?4,?5)",
            params![asset_id, new_rev, json, origin, op_id],
        )?;
        Ok(new_rev)
    }

    /// Apply one device op atomically and idempotently.
    pub fn apply_op(&mut self, device_id: &str, op: &Op) -> Result<OpResult> {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some((prev, prev_device, prev_asset)) = tx
            .query_row(
                "SELECT result, device_id, asset_id FROM applied_ops WHERE op_id=?1",
                [&op.op_id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)),
            )
            .optional()?
        {
            if prev_device == device_id && prev_asset == op.asset_id {
                let mut res: OpResult =
                    serde_json::from_str(&prev).map_err(|e| StoreError::Invalid(e.to_string()))?;
                res.duplicate = true;
                return Ok(res);
            }
            // An op id must identify one operation from one device on one asset. Reusing it
            // for another asset/device must never replay the first operation's result.
            return Ok(OpResult {
                op_id: op.op_id.clone(),
                status: "rejected".into(),
                duplicate: false,
                revision: 0,
                params: EditParams::default().to_json(),
                conflicts: vec![], culling: None,
                error: Some(format!(
                    "op id {} was already used by another operation",
                    op.op_id
                )),
            });
        }
        let shared: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM assets WHERE asset_id=?1 AND shared=1)",
            [&op.asset_id], |r| r.get(0),
        )?;
        let state = if shared {
            Self::load(&tx, &op.asset_id).and_then(|(p, rev)| Ok((p, rev, Self::load_culling(&tx, &op.asset_id)?)))
        } else {
            Err(StoreError::Invalid("asset is unavailable".into()))
        };
        let result = match state {
            Err(StoreError::Invalid(msg)) => OpResult {
                op_id: op.op_id.clone(),
                status: "rejected".into(),
                duplicate: false,
                revision: 0,
                params: EditParams::default().to_json(),
                conflicts: vec![], culling: None,
                error: Some(msg),
            },
            Err(e) => return Err(e),
            Ok((mut params, rev, mut culling)) => Self::merge(&tx, device_id, op, &mut params, &mut culling, rev)?,
        };
        tx.execute(
            "INSERT INTO applied_ops(op_id, device_id, asset_id, result) VALUES (?1,?2,?3,?4)",
            params![op.op_id, device_id, op.asset_id, serde_json::to_string(&result).unwrap()],
        )?;
        tx.commit()?;
        Ok(result)
    }

    fn merge(
        tx: &Connection,
        device_id: &str,
        op: &Op,
        params: &mut EditParams,
        culling: &mut CullingState,
        rev: i64,
    ) -> Result<OpResult> {
        let mut applied_edits = vec![];
        let mut applied_culling = vec![];
        if op.base_revision < 0 || op.base_revision > rev {
            // A client cannot claim to have seen a future revision; allowing it would make
            // every field look non-concurrent and silently overwrite the Mac's value.
            return Ok(OpResult {
                op_id: op.op_id.clone(),
                status: "rejected".into(),
                duplicate: false,
                revision: rev,
                params: params.to_json(),
                conflicts: vec![], culling: None,
                error: Some(format!(
                    "invalid base_revision {} (current revision is {rev})",
                    op.base_revision
                )),
            });
        }
        let mut conflicts = vec![];
        let mut error = None;
        for id in &op.resolves {
            let valid: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM conflicts WHERE conflict_id=?1 AND asset_id=?2
                 AND device_id=?3 AND state='open')",
                params![id, op.asset_id, device_id], |r| r.get(0),
            )?;
            if !valid {
                return Ok(OpResult {
                    op_id: op.op_id.clone(), status: "rejected".into(), duplicate: false,
                    revision: rev, params: params.to_json(), conflicts: vec![], culling: None,
                    error: Some("conflict is closed or belongs to a different asset or device".into()),
                });
            }
        }
        // Conflict resolutions first: the op's changes (if any) express the chosen value.
        for cid in &op.resolves {
            let seq = Self::next_seq(tx)?;
            tx.execute(
                "UPDATE conflicts SET state='resolved', resolution=?2, change_seq=?4 WHERE conflict_id=?1 AND state='open' AND device_id=?3",
                params![cid, format!("resolved by {device_id} via op {}", op.op_id), device_id, seq],
            )?;
        }
        for (name, value) in &op.changes {
            let fv: Option<(i64, String)> = tx
                .query_row(
                    "SELECT revision, origin FROM field_versions WHERE asset_id=?1 AND field=?2",
                    params![op.asset_id, name],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let concurrent = match &fv {
                Some((frev, origin)) => *frev > op.base_revision && origin != device_id,
                None => false,
            };

            if let Some(field) = Field::parse(name) {
                let current = params.get_field(field);
                let mut probe = *params;
                let incoming = match probe.set_field(field, value) {
                    Ok(v) => v,
                    Err(e) => {
                        error = Some(e.to_string());
                        continue;
                    }
                };
                if incoming == current {
                    continue; // same value: nothing to do, never a conflict
                }
                if concurrent && !op.resolves.is_empty() && Self::resolves_field(tx, &op.resolves, &op.asset_id, name)? {
                    *params = probe;
                    applied_edits.push(field);
                } else if concurrent {
                    let (frev, origin) = fv.unwrap();
                    let seq = Self::next_seq(tx)?;
                    tx.execute(
                        "INSERT INTO conflicts(asset_id, field, op_id, device_id, incoming_value, base_revision, server_value,
                             server_revision, server_origin, state, change_seq) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,'open',?10)",
                        params![op.asset_id, name, op.op_id, device_id, incoming.to_string(), op.base_revision, current.to_string(), frev, origin, seq],
                    )?;
                    conflicts.push(ConflictInfo {
                        conflict_id: tx.last_insert_rowid(),
                        asset_id: op.asset_id.clone(),
                        field: name.clone(),
                        server_value: current,
                        server_revision: frev,
                        server_origin: origin,
                        incoming_value: incoming,
                        op_id: op.op_id.clone(),
                        state: "open".into(),
                    });
                } else {
                    *params = probe;
                    applied_edits.push(field);
                }
            } else if let Some(cfield) = CullingField::parse(name) {
                let current = culling.get_field(cfield);
                let mut probe = *culling;
                let incoming = match probe.set_field(cfield, value) {
                    Ok(v) => v,
                    Err(e) => {
                        error = Some(e);
                        continue;
                    }
                };
                if incoming == current {
                    continue;
                }
                if concurrent && !op.resolves.is_empty() && Self::resolves_field(tx, &op.resolves, &op.asset_id, name)? {
                    *culling = probe;
                    applied_culling.push(cfield);
                } else if concurrent {
                    let (frev, origin) = fv.unwrap();
                    let seq = Self::next_seq(tx)?;
                    tx.execute(
                        "INSERT INTO conflicts(asset_id, field, op_id, device_id, incoming_value, base_revision, server_value,
                             server_revision, server_origin, state, change_seq) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,'open',?10)",
                        params![op.asset_id, name, op.op_id, device_id, incoming.to_string(), op.base_revision, current.to_string(), frev, origin, seq],
                    )?;
                    conflicts.push(ConflictInfo {
                        conflict_id: tx.last_insert_rowid(),
                        asset_id: op.asset_id.clone(),
                        field: name.clone(),
                        server_value: current,
                        server_revision: frev,
                        server_origin: origin,
                        incoming_value: incoming,
                        op_id: op.op_id.clone(),
                        state: "open".into(),
                    });
                } else {
                    *culling = probe;
                    applied_culling.push(cfield);
                }
            } else {
                error = Some(format!("unknown field `{name}` ignored"));
                continue;
            }
        }
        let any_applied = !applied_edits.is_empty() || !applied_culling.is_empty();
        let revision = if !any_applied {
            rev
        } else if !applied_edits.is_empty() {
            desktop::adopt_current(tx, &op.asset_id)?;
            let new_rev = Self::commit_revision(tx, &op.asset_id, rev, params, &applied_edits, device_id, Some(&op.op_id))?;
            if !applied_culling.is_empty() {
                tx.execute(
                    "UPDATE assets SET rating=?2, color_label=?3, pick_flag=?4 WHERE asset_id=?1",
                    params![op.asset_id, culling.rating as i64, culling.color_label as i64, culling.pick_flag as i64],
                )?;
                Self::record_culling_versions(tx, &op.asset_id, &applied_culling, culling, new_rev, device_id)?;
            }
            new_rev
        } else {
            let new_rev = rev + 1;
            let seq = Self::next_seq(tx)?;
            tx.execute(
                "UPDATE assets SET rating=?2, color_label=?3, pick_flag=?4, revision=?5, change_seq=?6 WHERE asset_id=?1",
                params![op.asset_id, culling.rating as i64, culling.color_label as i64, culling.pick_flag as i64, new_rev, seq],
            )?;
            Self::record_culling_versions(tx, &op.asset_id, &applied_culling, culling, new_rev, device_id)?;
            new_rev
        };
        let status = match (!any_applied, conflicts.is_empty()) {
            (true, true) => "noop",
            (false, true) => "applied",
            (false, false) => "partial",
            (true, false) => "conflict",
        };
        Ok(OpResult {
            op_id: op.op_id.clone(),
            status: status.into(),
            duplicate: false,
            revision,
            params: params.to_json(),
            conflicts,
            error,
            culling: Some(*culling),
        })
    }

    fn resolves_field(tx: &Connection, ids: &[i64], asset: &str, field: &str) -> Result<bool> {
        for id in ids {
            let hit: Option<i64> = tx
                .query_row("SELECT 1 FROM conflicts WHERE conflict_id=?1 AND asset_id=?2 AND field=?3", params![id, asset, field], |r| r.get(0))
                .optional()?;
            if hit.is_some() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Conflicts raised by a device: open ones, plus any resolved after `since`.
    pub fn conflicts_for(&self, device_id: &str, since: i64) -> Result<Vec<ConflictInfo>> {
        let mut st = self.conn.prepare(
            "SELECT conflict_id, asset_id, field, server_value, server_origin, incoming_value, op_id, state, server_revision FROM conflicts
             WHERE device_id=?1 AND (state='open' OR change_seq > ?2) ORDER BY conflict_id",
        )?;
        let rows = st.query_map(params![device_id, since], Self::conflict_row)?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    fn conflict_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ConflictInfo> {
        Ok(ConflictInfo {
            conflict_id: r.get(0)?,
            asset_id: r.get(1)?,
            field: r.get(2)?,
            server_value: jv(&r.get::<_, String>(3)?),
            server_origin: r.get(4)?,
            incoming_value: jv(&r.get::<_, String>(5)?),
            op_id: r.get(6)?,
            state: r.get(7)?,
            server_revision: r.get(8)?,
        })
    }

    /// All conflicts (for the Mac CLI).
    pub fn all_conflicts(&self, open_only: bool) -> Result<Vec<ConflictInfo>> {
        let mut st = self.conn.prepare(&format!(
            "SELECT conflict_id, asset_id, field, server_value, server_origin, incoming_value, op_id, state, server_revision FROM conflicts {} ORDER BY conflict_id",
            if open_only { "WHERE state='open'" } else { "" }
        ))?;
        let rows = st.query_map([], Self::conflict_row)?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Resolve a conflict on the Mac: keep the current value, or take the incoming one (which
    /// becomes a new desktop revision).
    pub fn resolve_on_mac(&mut self, conflict_id: i64, take_incoming: bool) -> Result<()> {
        let c = self
            .all_conflicts(true)?
            .into_iter()
            .find(|c| c.conflict_id == conflict_id)
            .ok_or_else(|| StoreError::Invalid(format!("no open conflict {conflict_id}")))?;
        if take_incoming {
            if let Some(f) = Field::parse(&c.field) {
                self.apply_local_edit(&c.asset_id, &[(f, c.incoming_value.clone())])?;
            } else if let Some(cf) = CullingField::parse(&c.field) {
                let mut cur = self.culling_state(&c.asset_id)?;
                cur.set_field(cf, &c.incoming_value).map_err(StoreError::Invalid)?;
                self.apply_local_culling(&c.asset_id, Some(cur.rating), Some(cur.color_label), Some(cur.pick_flag), None)?;
            } else {
                return Err(StoreError::Invalid("bad field".into()));
            }
        }
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let seq = Self::next_seq(&tx)?;
        tx.execute(
            "UPDATE conflicts SET state='resolved', resolution=?2, change_seq=?3 WHERE conflict_id=?1",
            params![conflict_id, if take_incoming { "mac: took device value" } else { "mac: kept mac value" }, seq],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Number of ops ever applied (tests and diagnostics).
    pub fn applied_op_count(&self) -> Result<i64> {
        Ok(self.conn.query_row("SELECT COUNT(*) FROM applied_ops", [], |r| r.get(0))?)
    }

    /// Write a transactionally consistent, self-contained SQLite snapshot of the edit store
    /// to `dest` using `VACUUM INTO`.
    pub fn snapshot_to(&self, dest: &Path) -> Result<()> {
        if dest.exists() {
            return Err(StoreError::Invalid(format!(
                "edit store snapshot destination {} already exists",
                dest.display()
            )));
        }
        if let Some(parent) = dest.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| {
                    StoreError::Invalid(format!("cannot create {}: {e}", parent.display()))
                })?;
            }
        }
        let dest_str = dest.to_str().ok_or_else(|| {
            StoreError::Invalid(format!("snapshot path {} is not valid UTF-8", dest.display()))
        })?;
        self.conn.execute("VACUUM INTO ?1", params![dest_str])?;
        Ok(())
    }

    /// Verify SQLite structural and foreign-key integrity on the live edit store.
    pub fn integrity_check(&self) -> Result<EditStoreIntegrity> {
        check_edit_store_conn(&self.conn)
    }

    /// Verify an edit store SQLite file on disk read-only (without modifying it).
    pub fn verify_file_integrity(path: &Path) -> Result<EditStoreIntegrity> {
        if !path.is_file() {
            return Err(StoreError::Invalid(format!(
                "edit store file {} does not exist",
                path.display()
            )));
        }
        let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
            | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(path, flags)?;
        check_edit_store_conn(&conn)
    }
}

/// Integrity report for the edit store (`sync.sqlite`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditStoreIntegrity {
    /// Output of SQLite's `PRAGMA integrity_check` (`"ok"` when healthy).
    pub integrity_check: String,
    /// Number of foreign-key violations from `PRAGMA foreign_key_check`.
    pub foreign_key_violations: usize,
    /// Number of tracked photo edit rows (`assets`).
    pub asset_count: usize,
    /// Number of committed edit history revisions (`history`).
    pub history_count: usize,
}

impl EditStoreIntegrity {
    /// True when the edit store passed all checks.
    pub fn is_healthy(&self) -> bool {
        self.integrity_check == "ok" && self.foreign_key_violations == 0
    }

    /// One-line summary for diagnostics and verification reports.
    pub fn summary(&self) -> String {
        format!(
            "edit_store integrity_check={} | fk violations={} | {} tracked asset(s), {} revision(s)",
            self.integrity_check, self.foreign_key_violations, self.asset_count, self.history_count
        )
    }
}

fn check_edit_store_conn(conn: &Connection) -> Result<EditStoreIntegrity> {
    let integrity_check: String = conn.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
    let mut fk_stmt = conn.prepare("PRAGMA foreign_key_check")?;
    let fk_rows = fk_stmt.query_map([], |_| Ok(()))?;
    let foreign_key_violations = fk_rows.count();
    let asset_count: i64 = conn.query_row("SELECT COUNT(*) FROM assets", [], |r| r.get(0))?;
    let history_count: i64 = conn.query_row("SELECT COUNT(*) FROM history", [], |r| r.get(0))?;
    Ok(EditStoreIntegrity {
        integrity_check,
        foreign_key_violations,
        asset_count: asset_count.max(0) as usize,
        history_count: history_count.max(0) as usize,
    })
}
