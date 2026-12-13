//! Device-side (iPhone) store and sync session.
//!
//! The device keeps its own SQLite database (spec §3: "Mobile may use its own local SQLite
//! store with a shared protocol"):
//!
//! * `assets` — what the Mac shares, the last server revision/params seen, and the local
//!   params the user is looking at;
//! * `outbox` — durable FIFO of edit ops not yet acknowledged. An op is written in the same
//!   transaction as the local edit, so an edit the UI showed is never lost to an app kill;
//! * `conflicts` — same-field conflicts reported by the Mac, until the user chooses.
//!
//! A sync session is: connect (Noise, Mac key pinned) → push the outbox in order → pull
//! changes after the cursor → download missing previews (resumable, hash-verified).
//! Every step is idempotent, so a session interrupted anywhere can simply be run again.

use crate::channel::{hex, unhex, Channel, ChannelError, Identity};
use crate::protocol::*;
use latent_edit::{EditParams, Field};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Errors surfaced to the app.
#[derive(Debug, Clone, Serialize)]
pub struct SyncError {
    /// "network", "not_paired", "revoked", "identity_mismatch", "protocol", "store", "denied".
    pub kind: String,
    /// Human-readable detail.
    pub message: String,
}
impl SyncError {
    fn new(kind: &str, message: impl Into<String>) -> Self {
        SyncError { kind: kind.into(), message: message.into() }
    }
}
impl std::fmt::Display for SyncError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.kind, self.message)
    }
}
impl std::error::Error for SyncError {}
impl From<rusqlite::Error> for SyncError {
    fn from(e: rusqlite::Error) -> Self {
        SyncError::new("store", e.to_string())
    }
}
impl From<ChannelError> for SyncError {
    fn from(e: ChannelError) -> Self {
        match e {
            ChannelError::Io(e) => SyncError::new("network", e.to_string()),
            ChannelError::Crypto(e) => SyncError::new("protocol", format!("secure channel failed: {e}")),
            ChannelError::Protocol(e) => SyncError::new("protocol", e),
        }
    }
}
impl From<std::io::Error> for SyncError {
    fn from(e: std::io::Error) -> Self {
        SyncError::new("store", e.to_string())
    }
}
/// Result alias.
pub type Result<T> = std::result::Result<T, SyncError>;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS assets (
    asset_id TEXT PRIMARY KEY,
    shared INTEGER NOT NULL,
    file_name TEXT NOT NULL,
    camera TEXT NOT NULL,
    capture_time INTEGER,
    preview_hash TEXT NOT NULL,
    preview_size INTEGER NOT NULL,
    preview_width INTEGER NOT NULL,
    preview_height INTEGER NOT NULL,
    source_width INTEGER NOT NULL,
    source_height INTEGER NOT NULL,
    preview_state TEXT NOT NULL DEFAULT 'missing',
    part_hash TEXT,
    part_have INTEGER NOT NULL DEFAULT 0,
    server_revision INTEGER NOT NULL,
    server_params TEXT NOT NULL,
    local_params TEXT NOT NULL,
    session_id TEXT NOT NULL DEFAULT '',
    session_name TEXT NOT NULL DEFAULT '',
    folder TEXT NOT NULL DEFAULT ''
);
CREATE TABLE IF NOT EXISTS outbox (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    op_id TEXT NOT NULL UNIQUE,
    asset_id TEXT NOT NULL,
    base_revision INTEGER NOT NULL,
    changes TEXT NOT NULL,
    resolves TEXT NOT NULL,
    device_time INTEGER NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS conflicts (
    conflict_id INTEGER PRIMARY KEY,
    asset_id TEXT NOT NULL,
    field TEXT NOT NULL,
    server_value TEXT NOT NULL,
    incoming_value TEXT NOT NULL,
    server_origin TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('open','resolving','resolved'))
);
"#;

/// An asset as the app shows it.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct LocalAsset {
    /// Id.
    pub asset_id: String,
    /// File name.
    pub file_name: String,
    /// Camera.
    pub camera: String,
    /// Capture time.
    pub capture_time_unix: Option<i64>,
    /// "missing" / "partial" / "ready".
    pub preview_state: String,
    /// Preview pixel size.
    pub preview_width: u32,
    /// Preview pixel size.
    pub preview_height: u32,
    /// Original pixel size.
    pub source_width: u32,
    /// Original pixel size.
    pub source_height: u32,
    /// Local params JSON.
    pub params: String,
    /// Last server revision seen.
    pub server_revision: i64,
    /// Unsent ops for this asset.
    pub pending_ops: i64,
    /// Open conflicts for this asset.
    pub open_conflicts: i64,
    /// Session catalog key when shared from a Session.
    pub session_id: String,
    /// Session display name.
    pub session_name: String,
    /// Session folder wire name (`capture` / `selects` / …).
    pub folder: String,
}

/// A conflict as the app shows it.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct LocalConflict {
    /// Server id.
    pub conflict_id: i64,
    /// Asset.
    pub asset_id: String,
    /// Field.
    pub field: String,
    /// Value on the Mac.
    pub mac_value: Value,
    /// Value from this device.
    pub device_value: Value,
    /// Who set the Mac value.
    pub mac_origin: String,
    /// "open" / "resolving" / "resolved".
    pub state: String,
}

/// What a sync did.
#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct SyncReport {
    /// Ops acknowledged.
    pub pushed: u32,
    /// Of which the Mac had already applied (retries).
    pub duplicates: u32,
    /// New conflicts.
    pub new_conflicts: u32,
    /// Ops the Mac rejected (with reasons).
    pub rejected: Vec<String>,
    /// Asset records pulled.
    pub pulled: u32,
    /// Previews completed.
    pub previews_completed: u32,
    /// Preview bytes received.
    pub preview_bytes: u64,
    /// Mac display name.
    pub server_name: String,
}

/// Paired Mac.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct ServerInfo {
    /// Server id.
    pub server_id: String,
    /// Display name.
    pub server_name: String,
    /// Pinned public key (hex).
    pub public_key: String,
    /// Key fingerprint.
    pub fingerprint: String,
    /// Last address used.
    pub address: String,
}

/// The device-side store.
pub struct ClientStore {
    conn: Connection,
    dir: PathBuf,
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn client_column_exists(conn: &Connection, column: &str) -> Result<bool> {
    let mut st = conn.prepare("PRAGMA table_info(assets)")?;
    let names = st.query_map([], |r| r.get::<_, String>(1))?;
    for n in names {
        if n? == column {
            return Ok(true);
        }
    }
    Ok(false)
}

fn migrate_client_session_columns(conn: &Connection) -> Result<()> {
    if !client_column_exists(conn, "session_id")? {
        conn.execute("ALTER TABLE assets ADD COLUMN session_id TEXT NOT NULL DEFAULT ''", [])?;
    }
    if !client_column_exists(conn, "session_name")? {
        conn.execute("ALTER TABLE assets ADD COLUMN session_name TEXT NOT NULL DEFAULT ''", [])?;
    }
    if !client_column_exists(conn, "folder")? {
        conn.execute("ALTER TABLE assets ADD COLUMN folder TEXT NOT NULL DEFAULT ''", [])?;
    }
    Ok(())
}

/// 128-bit random hex id.
pub fn random_id() -> String {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).expect("OS random source");
    hex(&b)
}

fn params_of(s: &str) -> EditParams {
    EditParams::from_json(s).unwrap_or_default()
}

impl ClientStore {
    /// Open or create the store in `dir` (database + `previews/`).
    pub fn open(dir: &Path) -> Result<ClientStore> {
        std::fs::create_dir_all(dir.join("previews"))?;
        let conn = Connection::open(dir.join("latent-mobile.sqlite"))?;
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        conn.execute_batch(SCHEMA)?;
        migrate_client_session_columns(&conn)?;
        conn.execute("INSERT OR IGNORE INTO meta(key,value) VALUES ('schema','latent-sync-client/1')", [])?;
        Ok(ClientStore { conn, dir: dir.to_path_buf() })
    }

    fn meta(&self, k: &str) -> Result<Option<String>> {
        Ok(self.conn.query_row("SELECT value FROM meta WHERE key=?1", [k], |r| r.get(0)).optional()?)
    }
    fn set_meta(conn: &Connection, k: &str, v: &str) -> Result<()> {
        conn.execute("INSERT INTO meta(key,value) VALUES (?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value", params![k, v])?;
        Ok(())
    }

    /// The paired Mac, if any.
    pub fn server(&self) -> Result<Option<ServerInfo>> {
        let Some(pk) = self.meta("server_public_key")? else { return Ok(None) };
        Ok(Some(ServerInfo {
            server_id: self.meta("server_id")?.unwrap_or_default(),
            server_name: self.meta("server_name")?.unwrap_or_default(),
            fingerprint: unhex(&pk).map(|k| crate::channel::fingerprint(&k)).unwrap_or_default(),
            public_key: pk,
            address: self.meta("server_address")?.unwrap_or_default(),
        }))
    }

    /// Record the paired Mac (pins its key). Pairing with a *different* Mac clears the
    /// previous Mac's assets but refuses while unsent edits exist, so nothing is lost.
    pub fn set_server(&mut self, info: &ServerInfo) -> Result<()> {
        if let Some(old) = self.server()? {
            if old.public_key != info.public_key {
                if self.outbox_len()? > 0 {
                    return Err(SyncError::new("store", "unsent edits exist for the previously paired Mac; sync or discard them first"));
                }
                self.conn.execute_batch("DELETE FROM assets; DELETE FROM conflicts; DELETE FROM meta WHERE key='cursor';")?;
            }
        }
        for (k, v) in [
            ("server_public_key", &info.public_key),
            ("server_id", &info.server_id),
            ("server_name", &info.server_name),
            ("server_address", &info.address),
        ] {
            Self::set_meta(&self.conn, k, v)?;
        }
        Ok(())
    }

    /// Remember the last working address.
    pub fn set_server_address(&self, addr: &str) -> Result<()> {
        Self::set_meta(&self.conn, "server_address", addr)
    }

    /// Forget the paired Mac (keeps previews and edits; unsent edits stay in the outbox).
    pub fn forget_server(&self) -> Result<()> {
        self.conn.execute("DELETE FROM meta WHERE key IN ('server_public_key','server_id','server_name','server_address')", [])?;
        Ok(())
    }

    fn cursor(&self) -> Result<i64> {
        Ok(self.meta("cursor")?.and_then(|v| v.parse().ok()).unwrap_or(0))
    }

    /// Number of unacknowledged ops.
    pub fn outbox_len(&self) -> Result<i64> {
        Ok(self.conn.query_row("SELECT COUNT(*) FROM outbox", [], |r| r.get(0))?)
    }

    /// Shared assets.
    pub fn assets(&self) -> Result<Vec<LocalAsset>> {
        let mut st = self.conn.prepare(
            "SELECT a.asset_id, file_name, camera, capture_time, preview_state, preview_width, preview_height, source_width, source_height,
                    local_params, server_revision,
                    (SELECT COUNT(*) FROM outbox o WHERE o.asset_id=a.asset_id),
                    (SELECT COUNT(*) FROM conflicts c WHERE c.asset_id=a.asset_id AND c.state='open'),
                    session_id, session_name, folder
             FROM assets a WHERE shared=1 ORDER BY session_name, folder, capture_time, file_name",
        )?;
        let rows = st.query_map([], |r| {
            Ok(LocalAsset {
                asset_id: r.get(0)?,
                file_name: r.get(1)?,
                camera: r.get(2)?,
                capture_time_unix: r.get(3)?,
                preview_state: r.get(4)?,
                preview_width: r.get(5)?,
                preview_height: r.get(6)?,
                source_width: r.get(7)?,
                source_height: r.get(8)?,
                params: r.get(9)?,
                server_revision: r.get(10)?,
                pending_ops: r.get(11)?,
                open_conflicts: r.get(12)?,
                session_id: r.get::<_, Option<String>>(13)?.unwrap_or_default(),
                session_name: r.get::<_, Option<String>>(14)?.unwrap_or_default(),
                folder: r.get::<_, Option<String>>(15)?.unwrap_or_default(),
            })
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Path of a completed preview.
    pub fn preview_path(&self, asset_id: &str) -> PathBuf {
        self.dir.join("previews").join(format!("{asset_id}.lsp"))
    }
    fn part_path(&self, asset_id: &str) -> PathBuf {
        self.dir.join("previews").join(format!("{asset_id}.lsp.part"))
    }

    /// Local params of an asset.
    pub fn local_params(&self, asset_id: &str) -> Result<EditParams> {
        let s: String = self
            .conn
            .query_row("SELECT local_params FROM assets WHERE asset_id=?1", [asset_id], |r| r.get(0))
            .optional()?
            .ok_or_else(|| SyncError::new("store", format!("unknown asset {asset_id}")))?;
        Ok(params_of(&s))
    }

    /// Record a local edit: update the params the user sees and append (or coalesce into)
    /// an outbox op, in one transaction. Returns the changed fields.
    pub fn set_local_params(&mut self, asset_id: &str, new: &EditParams) -> Result<Vec<Field>> {
        let new = new.sanitised();
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (local, base): (String, i64) = tx
            .query_row("SELECT local_params, server_revision FROM assets WHERE asset_id=?1", [asset_id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?
            .ok_or_else(|| SyncError::new("store", format!("unknown asset {asset_id}")))?;
        let local = params_of(&local);
        let changed = local.diff(&new);
        if changed.is_empty() {
            return Ok(changed);
        }
        tx.execute("UPDATE assets SET local_params=?2 WHERE asset_id=?1", params![asset_id, new.to_json()])?;
        let changes: BTreeMap<String, Value> = changed.iter().map(|f| (f.name().to_string(), new.get_field(*f))).collect();
        // Coalesce into this asset's newest op if it has never been sent (attempts = 0) and has
        // the same base: it cannot have reached the Mac, so rewriting it is safe.
        let last: Option<(i64, String, i64, i64, String)> = tx
            .query_row(
                "SELECT seq, changes, base_revision, attempts, resolves FROM outbox WHERE asset_id=?1 ORDER BY seq DESC LIMIT 1",
                [asset_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        match last {
            Some((seq, old, b, 0, resolves)) if b == base && resolves == "[]" => {
                let mut merged: BTreeMap<String, Value> = serde_json::from_str(&old).unwrap_or_default();
                merged.extend(changes);
                tx.execute(
                    "UPDATE outbox SET changes=?2, device_time=?3 WHERE seq=?1",
                    params![seq, serde_json::to_string(&merged).unwrap(), now()],
                )?;
            }
            _ => {
                tx.execute(
                    "INSERT INTO outbox(op_id, asset_id, base_revision, changes, resolves, device_time) VALUES (?1,?2,?3,?4,'[]',?5)",
                    params![random_id(), asset_id, base, serde_json::to_string(&changes).unwrap(), now()],
                )?;
            }
        }
        tx.commit()?;
        Ok(changed)
    }

    /// Conflicts (open and resolving).
    pub fn conflicts(&self) -> Result<Vec<LocalConflict>> {
        let mut st = self.conn.prepare(
            "SELECT conflict_id, asset_id, field, server_value, incoming_value, server_origin, state FROM conflicts WHERE state!='resolved' ORDER BY conflict_id",
        )?;
        let rows = st.query_map([], |r| {
            Ok(LocalConflict {
                conflict_id: r.get(0)?,
                asset_id: r.get(1)?,
                field: r.get(2)?,
                mac_value: serde_json::from_str(&r.get::<_, String>(3)?).unwrap_or(Value::Null),
                device_value: serde_json::from_str(&r.get::<_, String>(4)?).unwrap_or(Value::Null),
                mac_origin: r.get(5)?,
                state: r.get(6)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Resolve a conflict: `keep_device = true` sends this device's value again as an
    /// explicit resolution; `false` adopts the Mac's value. Queued in the outbox like any
    /// edit, so it works offline.
    pub fn resolve_conflict(&mut self, conflict_id: i64, keep_device: bool) -> Result<()> {
        let c = self
            .conflicts()?
            .into_iter()
            .find(|c| c.conflict_id == conflict_id && c.state == "open")
            .ok_or_else(|| SyncError::new("store", format!("no open conflict {conflict_id}")))?;
        let field = Field::parse(&c.field).ok_or_else(|| SyncError::new("store", "bad field"))?;
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (local, base): (String, i64) =
            tx.query_row("SELECT local_params, server_revision FROM assets WHERE asset_id=?1", [&c.asset_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        let mut local = params_of(&local);
        let mut changes = BTreeMap::new();
        if keep_device {
            changes.insert(c.field.clone(), c.device_value.clone());
            local.set_field(field, &c.device_value).ok();
        } else {
            local.set_field(field, &c.mac_value).ok();
        }
        tx.execute("UPDATE assets SET local_params=?2 WHERE asset_id=?1", params![c.asset_id, local.to_json()])?;
        tx.execute("UPDATE conflicts SET state='resolving' WHERE conflict_id=?1", [conflict_id])?;
        tx.execute(
            "INSERT INTO outbox(op_id, asset_id, base_revision, changes, resolves, device_time) VALUES (?1,?2,?3,?4,?5,?6)",
            params![random_id(), c.asset_id, base, serde_json::to_string(&changes).unwrap(), format!("[{conflict_id}]"), now()],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Fields that must keep their local value when server state arrives: pending in the
    /// outbox or under an open conflict.
    fn protected_fields(tx: &Connection, asset_id: &str) -> Result<BTreeSet<String>> {
        let mut out = BTreeSet::new();
        let mut st = tx.prepare("SELECT changes FROM outbox WHERE asset_id=?1")?;
        for c in st.query_map([asset_id], |r| r.get::<_, String>(0))? {
            let m: BTreeMap<String, Value> = serde_json::from_str(&c?).unwrap_or_default();
            out.extend(m.into_keys());
        }
        let mut st = tx.prepare("SELECT field FROM conflicts WHERE asset_id=?1 AND state='open'")?;
        for f in st.query_map([asset_id], |r| r.get::<_, String>(0))? {
            out.insert(f?);
        }
        Ok(out)
    }

    /// Adopt server params for every unprotected field.
    fn rebase_local(tx: &Connection, asset_id: &str) -> Result<()> {
        let (local, server): (String, String) =
            tx.query_row("SELECT local_params, server_params FROM assets WHERE asset_id=?1", [asset_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        let mut local = params_of(&local);
        let server = params_of(&server);
        let keep = Self::protected_fields(tx, asset_id)?;
        for f in Field::ALL {
            if !keep.contains(f.name()) {
                local.set_field(f, &server.get_field(f)).ok();
            }
        }
        tx.execute("UPDATE assets SET local_params=?2 WHERE asset_id=?1", params![asset_id, local.to_json()])?;
        Ok(())
    }

    fn store_conflict(tx: &Connection, c: &ConflictInfo) -> Result<()> {
        if c.state == "resolved" {
            tx.execute("UPDATE conflicts SET state='resolved' WHERE conflict_id=?1", [c.conflict_id])?;
        } else {
            tx.execute(
                "INSERT OR IGNORE INTO conflicts(conflict_id, asset_id, field, server_value, incoming_value, server_origin, state)
                 VALUES (?1,?2,?3,?4,?5,?6,'open')",
                params![c.conflict_id, c.asset_id, c.field, c.server_value.to_string(), c.incoming_value.to_string(), c.server_origin],
            )?;
        }
        Ok(())
    }

    fn apply_record(tx: &Connection, a: &AssetRecord) -> Result<()> {
        let existing: Option<(String, i64)> = tx
            .query_row("SELECT preview_hash, server_revision FROM assets WHERE asset_id=?1", [&a.asset_id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        match existing {
            None => {
                tx.execute(
                    "INSERT INTO assets(asset_id, shared, file_name, camera, capture_time, preview_hash, preview_size, preview_width, preview_height,
                        source_width, source_height, server_revision, server_params, local_params, session_id, session_name, folder)
                     VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?13,?14,?15,?16)",
                    params![a.asset_id, a.shared as i64, a.file_name, a.camera, a.capture_time_unix, a.preview_hash, a.preview_size as i64,
                        a.preview_width, a.preview_height, a.source_width, a.source_height, a.revision, a.params,
                        a.session_id, a.session_name, a.folder],
                )?;
            }
            Some((hash, rev)) => {
                tx.execute(
                    "UPDATE assets SET shared=?2, file_name=?3, camera=?4, capture_time=?5, preview_size=?6, preview_width=?7, preview_height=?8,
                        source_width=?9, source_height=?10, session_id=?11, session_name=?12, folder=?13 WHERE asset_id=?1",
                    params![a.asset_id, a.shared as i64, a.file_name, a.camera, a.capture_time_unix, a.preview_size as i64,
                        a.preview_width, a.preview_height, a.source_width, a.source_height,
                        a.session_id, a.session_name, a.folder],
                )?;
                if hash != a.preview_hash {
                    tx.execute(
                        "UPDATE assets SET preview_hash=?2, preview_state='missing', part_hash=NULL, part_have=0 WHERE asset_id=?1",
                        params![a.asset_id, a.preview_hash],
                    )?;
                }
                if a.revision >= rev {
                    tx.execute("UPDATE assets SET server_revision=?2, server_params=?3 WHERE asset_id=?1", params![a.asset_id, a.revision, a.params])?;
                }
                Self::rebase_local(tx, &a.asset_id)?;
            }
        }
        Ok(())
    }

    fn apply_result(&mut self, r: &OpResult, report: &mut SyncReport) -> Result<()> {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let asset: Option<String> = tx.query_row("SELECT asset_id FROM outbox WHERE op_id=?1", [&r.op_id], |row| row.get(0)).optional()?;
        tx.execute("DELETE FROM outbox WHERE op_id=?1", [&r.op_id])?;
        if let Some(asset) = asset {
            if r.status != "rejected" {
                let rev: i64 = tx.query_row("SELECT server_revision FROM assets WHERE asset_id=?1", [&asset], |row| row.get(0))?;
                if r.revision >= rev {
                    tx.execute("UPDATE assets SET server_revision=?2, server_params=?3 WHERE asset_id=?1", params![asset, r.revision, r.params])?;
                }
            } else {
                report.rejected.push(format!("{}: {}", r.op_id, r.error.clone().unwrap_or_default()));
            }
            for c in &r.conflicts {
                Self::store_conflict(&tx, c)?;
            }
            // Resolving conflicts whose op is now acknowledged are done.
            tx.execute(
                "UPDATE conflicts SET state='resolved' WHERE state='resolving' AND asset_id=?1 AND conflict_id NOT IN
                   (SELECT value FROM outbox, json_each(outbox.resolves) WHERE outbox.asset_id=?1)",
                [&asset],
            )?;
            Self::rebase_local(&tx, &asset)?;
        }
        tx.commit()?;
        report.pushed += 1;
        if r.duplicate {
            report.duplicates += 1;
        }
        report.new_conflicts += if r.duplicate { 0 } else { r.conflicts.len() as u32 };
        Ok(())
    }
}

fn dial(addr: &str) -> Result<TcpStream> {
    let addrs: Vec<_> = addr.to_socket_addrs().map_err(|e| SyncError::new("network", format!("{addr}: {e}")))?.collect();
    let mut last = SyncError::new("network", format!("{addr}: no address"));
    for a in addrs {
        match TcpStream::connect_timeout(&a, Duration::from_secs(5)) {
            Ok(s) => {
                s.set_read_timeout(Some(Duration::from_secs(60))).ok();
                s.set_write_timeout(Some(Duration::from_secs(60))).ok();
                return Ok(s);
            }
            Err(e) => last = SyncError::new("network", format!("{a}: {e}")),
        }
    }
    Err(last)
}

fn send(ch: &mut Channel, r: &Request) -> Result<()> {
    Ok(ch.send(&to_bytes(r))?)
}
fn recv(ch: &mut Channel) -> Result<Response> {
    let b = ch.recv()?;
    serde_json::from_slice(&b).map_err(|e| SyncError::new("protocol", format!("bad response: {e}")))
}
fn hello(ch: &mut Channel, device_name: &str) -> Result<Response> {
    send(ch, &Request::Hello {
        protocol_version: PROTOCOL_VERSION,
        min_protocol_version: MIN_PROTOCOL_VERSION,
        device_name: device_name.into(),
        capabilities: CAPABILITIES.iter().map(|s| s.to_string()).collect(),
    })?;
    match recv(ch)? {
        Response::Error { code, message } => Err(SyncError::new("protocol", format!("{code}: {message}"))),
        r => Ok(r),
    }
}

/// A pairing in progress: the code to show, and the open connection waiting for approval.
pub struct PairingSession {
    ch: Channel,
    sas: String,
    address: String,
    already: Option<ServerInfo>,
}

impl PairingSession {
    /// Connect to a Mac and request pairing. Returns once the Mac has recorded the request;
    /// show [`PairingSession::code`] to the user, then call [`PairingSession::wait`].
    pub fn begin(addr: &str, me: &Identity, device_name: &str) -> Result<PairingSession> {
        let stream = dial(addr)?;
        // Long read timeout: the Mac holds this connection open until its owner decides.
        stream.set_read_timeout(Some(Duration::from_secs(330))).ok();
        let mut ch = Channel::connect(stream, me)?;
        let server_key = ch.remote_static().to_vec();
        match hello(&mut ch, device_name)? {
            Response::Welcome { server_id, server_name, .. } => {
                let info = ServerInfo {
                    server_id,
                    server_name,
                    fingerprint: crate::channel::fingerprint(&server_key),
                    public_key: hex(&server_key),
                    address: addr.into(),
                };
                let sas = ch.sas().to_string();
                Ok(PairingSession { ch, sas, address: addr.into(), already: Some(info) })
            }
            Response::NeedsPairing { .. } => {
                send(&mut ch, &Request::PairRequest { device_name: device_name.into() })?;
                match recv(&mut ch)? {
                    Response::PairPending { sas } => {
                        if sas != ch.sas() {
                            return Err(SyncError::new("protocol", "Mac reported a different code than this handshake produced"));
                        }
                        Ok(PairingSession { ch, sas, address: addr.into(), already: None })
                    }
                    other => Err(SyncError::new("protocol", format!("unexpected pairing reply {other:?}"))),
                }
            }
            other => Err(SyncError::new("protocol", format!("unexpected reply {other:?}"))),
        }
    }

    /// The six-digit code the owner types on the Mac.
    pub fn code(&self) -> &str {
        &self.sas
    }

    /// True when this device was already authorised (no code needed).
    pub fn already_paired(&self) -> bool {
        self.already.is_some()
    }

    /// Wait for the Mac owner's decision (up to the Mac's pairing timeout).
    pub fn wait(mut self) -> Result<ServerInfo> {
        if let Some(info) = self.already.take() {
            let _ = send(&mut self.ch, &Request::Bye);
            return Ok(info);
        }
        let key = self.ch.remote_static().to_vec();
        match recv(&mut self.ch)? {
            Response::PairResult { approved: true, server_id, server_name, .. } => Ok(ServerInfo {
                server_id,
                server_name,
                fingerprint: crate::channel::fingerprint(&key),
                public_key: hex(&key),
                address: self.address.clone(),
            }),
            Response::PairResult { approved: false, reason, .. } => Err(SyncError::new("denied", reason)),
            other => Err(SyncError::new("protocol", format!("unexpected reply {other:?}"))),
        }
    }
}

/// Run one sync session against the paired Mac at `addr`.
pub fn sync(store: &mut ClientStore, me: &Identity, addr: &str, device_name: &str) -> Result<SyncReport> {
    let server = store.server()?.ok_or_else(|| SyncError::new("not_paired", "pair with a Mac first"))?;
    let mut ch = Channel::connect(dial(addr)?, me)?;
    if hex(ch.remote_static()) != server.public_key {
        return Err(SyncError::new(
            "identity_mismatch",
            format!(
                "the Mac at {addr} presented key {} but this iPhone is paired with {}. Refusing to sync.",
                crate::channel::fingerprint(ch.remote_static()),
                server.fingerprint
            ),
        ));
    }
    let mut report = SyncReport::default();
    match hello(&mut ch, device_name)? {
        Response::Welcome { server_name, .. } => report.server_name = server_name,
        Response::NeedsPairing { revoked: true } => return Err(SyncError::new("revoked", "the Mac revoked this iPhone's access; pair again")),
        Response::NeedsPairing { revoked: false } => return Err(SyncError::new("not_paired", "the Mac does not know this iPhone; pair again")),
        other => return Err(SyncError::new("protocol", format!("unexpected reply {other:?}"))),
    }
    store.set_server_address(addr)?;

    // 1. Push the outbox, oldest first, in batches. Attempts are counted *before* sending,
    //    so a coalescing edit can never rewrite an op that might already be on the Mac.
    loop {
        let batch: Vec<Op> = {
            let mut st = store.conn.prepare("SELECT op_id, asset_id, base_revision, changes, resolves, device_time FROM outbox ORDER BY seq LIMIT 50")?;
            let rows = st.query_map([], |r| {
                Ok(Op {
                    op_id: r.get(0)?,
                    asset_id: r.get(1)?,
                    base_revision: r.get(2)?,
                    changes: serde_json::from_str(&r.get::<_, String>(3)?).unwrap_or_default(),
                    resolves: serde_json::from_str(&r.get::<_, String>(4)?).unwrap_or_default(),
                    device_time_unix: r.get(5)?,
                })
            })?;
            rows.collect::<std::result::Result<_, _>>()?
        };
        if batch.is_empty() {
            break;
        }
        for op in &batch {
            store.conn.execute("UPDATE outbox SET attempts=attempts+1 WHERE op_id=?1", [&op.op_id])?;
        }
        send(&mut ch, &Request::Push { ops: batch.clone() })?;
        match recv(&mut ch)? {
            Response::PushResult { results } => {
                for r in &results {
                    store.apply_result(r, &mut report)?;
                }
            }
            Response::Error { code, message } if code == "revoked" => return Err(SyncError::new("revoked", message)),
            other => return Err(SyncError::new("protocol", format!("unexpected push reply {other:?}"))),
        }
    }

    // 2. Pull.
    let since = store.cursor()?;
    send(&mut ch, &Request::Pull { since })?;
    match recv(&mut ch)? {
        Response::PullResult { assets, conflicts, cursor } => {
            let tx = store.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            for c in &conflicts {
                ClientStore::store_conflict(&tx, c)?;
            }
            for a in &assets {
                ClientStore::apply_record(&tx, a)?;
            }
            ClientStore::set_meta(&tx, "cursor", &cursor.to_string())?;
            tx.commit()?;
            report.pulled = assets.len() as u32;
        }
        Response::Error { code, message } if code == "revoked" => return Err(SyncError::new("revoked", message)),
        other => return Err(SyncError::new("protocol", format!("unexpected pull reply {other:?}"))),
    }

    // 3. Previews.
    download_previews(store, &mut ch, &mut report)?;
    let _ = send(&mut ch, &Request::Bye);
    Ok(report)
}

/// Chunk size the device requests.
pub const CHUNK: u32 = 512 * 1024;

fn download_previews(store: &mut ClientStore, ch: &mut Channel, report: &mut SyncReport) -> Result<()> {
    let todo: Vec<(String, String, u64, Option<String>, u64)> = {
        let mut st = store.conn.prepare(
            "SELECT asset_id, preview_hash, preview_size, part_hash, part_have FROM assets WHERE shared=1 AND preview_state!='ready' ORDER BY capture_time, file_name",
        )?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? as u64, r.get(3)?, r.get::<_, i64>(4)? as u64)))?;
        rows.collect::<std::result::Result<_, _>>()?
    };
    for (asset, hash, size, part_hash, mut have) in todo {
        let part = store.part_path(&asset);
        // Resume only if the partial file is for the same preview version and really has
        // the bytes the database says it has.
        let on_disk = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
        if part_hash.as_deref() != Some(hash.as_str()) || on_disk < have {
            have = 0;
        }
        let f = std::fs::OpenOptions::new().create(true).write(true).truncate(false).open(&part)?;
        f.set_len(have)?;
        store.conn.execute("UPDATE assets SET part_hash=?2, part_have=?3, preview_state='partial' WHERE asset_id=?1", params![asset, hash, have as i64])?;
        let mut file = std::fs::OpenOptions::new().append(true).open(&part)?;
        while have < size {
            send(ch, &Request::GetPreview { asset_id: asset.clone(), preview_hash: hash.clone(), offset: have, max_len: CHUNK })?;
            let (offset, len) = match recv(ch)? {
                Response::PreviewChunk { offset, len, .. } => (offset, len),
                Response::Error { code, message } => {
                    if code == "revoked" {
                        return Err(SyncError::new("revoked", message));
                    }
                    break; // not shared any more / regenerated: next pull will tell us
                }
                other => return Err(SyncError::new("protocol", format!("unexpected preview reply {other:?}"))),
            };
            let data = ch.recv()?;
            if offset != have || data.len() != len as usize || len == 0 {
                return Err(SyncError::new("protocol", "preview chunk out of sequence"));
            }
            file.write_all(&data)?;
            file.sync_data()?;
            have += data.len() as u64;
            report.preview_bytes += data.len() as u64;
            store.conn.execute("UPDATE assets SET part_have=?2 WHERE asset_id=?1", params![asset, have as i64])?;
        }
        if have == size {
            let bytes = std::fs::read(&part)?;
            if blake3::hash(&bytes).to_hex().as_str() != hash {
                std::fs::remove_file(&part).ok();
                store.conn.execute("UPDATE assets SET part_have=0, part_hash=NULL, preview_state='missing' WHERE asset_id=?1", [&asset])?;
                return Err(SyncError::new("protocol", format!("preview for {asset} failed its integrity check; it will be downloaded again")));
            }
            std::fs::rename(&part, store.preview_path(&asset))?;
            store.conn.execute("UPDATE assets SET preview_state='ready', part_hash=NULL, part_have=0 WHERE asset_id=?1", [&asset])?;
            report.previews_completed += 1;
        }
    }
    Ok(())
}
