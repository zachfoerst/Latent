//! The desktop's edit path into the sync store: every photo's edit state, and the desktop
//! undo/redo timeline, live here (decision 0005, point 4; `docs/decisions/0006-one-edit-store.md`).
//!
//! The store's `assets.params` / `history` are the **single record** of a photo's edit
//! state on the Mac, whether or not it is shared with a phone. The Qt app commits through
//! [`ServerStore::desktop_commit`], undo/redo produce **new revisions** (never rewrites of
//! history), and an edit that arrived from the iPhone is simply the current state the next
//! time the desktop reads it.
//!
//! ## The timeline
//!
//! Undo/redo need a linear list of states and a cursor that survive a restart. That list is
//! `desktop_timeline` (1-based positions; position 0 is the identity state and has no row)
//! with its cursor in `desktop_cursor`, both in this file so that a commit, its timeline
//! entry and its cursor move are one SQLite transaction.
//!
//! Edits from another origin (a phone op, `latent-syncd edit`, a conflict resolution) do
//! not touch the timeline when they land. Every desktop operation first **reconciles**: if
//! the store's current state is not the state at the cursor, that state is adopted as a new
//! timeline entry after the cursor (discarding any redo, exactly as a local edit would).
//! Undo after a phone edit therefore steps back to the state before it, as a new revision
//! that reaches the phone like any other Mac edit.

use super::{Result, ServerStore, StoreError, DESKTOP_ORIGIN};
use latent_edit::EditParams;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

pub(super) const DESKTOP_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS desktop_timeline (
    asset_id TEXT NOT NULL,
    pos INTEGER NOT NULL CHECK (pos >= 1),
    params TEXT NOT NULL,
    origin TEXT NOT NULL,
    revision INTEGER NOT NULL,
    PRIMARY KEY (asset_id, pos)
);
CREATE TABLE IF NOT EXISTS desktop_cursor (
    asset_id TEXT PRIMARY KEY,
    pos INTEGER NOT NULL CHECK (pos >= 0)
);
"#;

/// Catalog facts for a photo that has an edit state but may never have been shared.
#[derive(Clone, Debug)]
pub struct LocalAsset {
    /// Catalog `PhotoId` (32 hex), the asset id everywhere (decision 0005, point 5).
    pub asset_id: String,
    /// File name.
    pub file_name: String,
    /// Camera.
    pub camera: String,
    /// Capture time.
    pub capture_time_unix: Option<i64>,
}

/// One state in the desktop undo timeline.
#[derive(Clone, Debug, PartialEq)]
pub struct TimelineEntry {
    /// 1-based position; position 0 is identity.
    pub pos: usize,
    /// The state.
    pub params: EditParams,
    /// Who made it: `desktop`, or the device id / origin of an adopted state.
    pub origin: String,
    /// The store revision at which this state was committed or adopted (0 for states
    /// imported from a phase-2 catalog, which predate the store).
    pub revision: i64,
}

/// The desktop's view of one photo's edits.
#[derive(Clone, Debug, PartialEq)]
pub struct DesktopEdits {
    /// Current state (what renders and exports apply).
    pub current: EditParams,
    /// Current store revision (0 = never edited).
    pub revision: i64,
    /// Device that authored the current revision.
    pub origin: String,
    /// Timeline, oldest first, already reconciled with `current`.
    pub timeline: Vec<TimelineEntry>,
    /// Applied position: 0 is identity, `n` is `timeline[n - 1]`.
    pub cursor: usize,
}

impl DesktopEdits {
    /// True when undo is possible.
    pub fn can_undo(&self) -> bool {
        self.cursor > 0
    }
    /// True when redo is possible.
    pub fn can_redo(&self) -> bool {
        self.cursor < self.timeline.len()
    }
}

fn parse(json: &str) -> Result<EditParams> {
    EditParams::from_json(json).map_err(|e| StoreError::Invalid(format!("stored edit document: {e}")))
}

fn state_at(timeline: &[TimelineEntry], cursor: usize) -> EditParams {
    if cursor == 0 {
        EditParams::default()
    } else {
        timeline[cursor - 1].params
    }
}

/// Read the timeline and cursor without reconciling.
fn load_timeline(conn: &Connection, asset_id: &str) -> Result<(Vec<TimelineEntry>, usize)> {
    let mut st = conn.prepare("SELECT pos, params, origin, revision FROM desktop_timeline WHERE asset_id=?1 ORDER BY pos")?;
    let rows: Vec<(i64, String, String, i64)> = st
        .query_map([asset_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<std::result::Result<_, _>>()?;
    let mut timeline = Vec::with_capacity(rows.len());
    for (i, (pos, json, origin, revision)) in rows.into_iter().enumerate() {
        if pos as usize != i + 1 {
            return Err(StoreError::Invalid(format!("desktop timeline of {asset_id} has a gap at position {}", i + 1)));
        }
        timeline.push(TimelineEntry { pos: pos as usize, params: parse(&json)?, origin, revision });
    }
    let cursor: Option<i64> = conn
        .query_row("SELECT pos FROM desktop_cursor WHERE asset_id=?1", [asset_id], |r| r.get(0))
        .optional()?;
    let cursor = cursor.map(|c| (c.max(0) as usize).min(timeline.len())).unwrap_or(timeline.len());
    Ok((timeline, cursor))
}

/// Who made the store's current revision.
fn origin_of(conn: &Connection, asset_id: &str, revision: i64) -> Result<String> {
    Ok(conn
        .query_row("SELECT origin FROM history WHERE asset_id=?1 AND revision=?2", params![asset_id, revision], |r| r.get(0))
        .optional()?
        .unwrap_or_else(|| DESKTOP_ORIGIN.to_string()))
}

/// The reconciled view: the stored timeline, plus the store's current state adopted after
/// the cursor when they differ. Pure; [`persist`] writes it.
fn reconciled(conn: &Connection, asset_id: &str) -> Result<(DesktopEdits, bool)> {
    let (current, revision) = ServerStore::load(conn, asset_id)?;
    let origin = if revision == 0 { String::new() } else { origin_of(conn, asset_id, revision)? };
    let (mut timeline, mut cursor) = load_timeline(conn, asset_id)?;
    let mut changed = false;
    if state_at(&timeline, cursor) != current {
        timeline.truncate(cursor);
        timeline.push(TimelineEntry { pos: cursor + 1, params: current, origin: origin.clone(), revision });
        cursor += 1;
        changed = true;
    }
    Ok((DesktopEdits { current, revision, origin, timeline, cursor }, changed))
}

/// Preserve a revision made outside the desktop UI before another writer supersedes it.
pub(super) fn adopt_current(conn: &Connection, asset_id: &str) -> Result<()> {
    let (edits, changed) = reconciled(conn, asset_id)?;
    if changed { persist(conn, asset_id, &edits)?; }
    Ok(())
}

/// Write a timeline and cursor (replacing what is stored) inside the caller's transaction.
fn persist(tx: &Connection, asset_id: &str, edits: &DesktopEdits) -> Result<()> {
    tx.execute("DELETE FROM desktop_timeline WHERE asset_id=?1", [asset_id])?;
    for e in &edits.timeline {
        tx.execute(
            "INSERT INTO desktop_timeline(asset_id, pos, params, origin, revision) VALUES (?1,?2,?3,?4,?5)",
            params![asset_id, e.pos as i64, e.params.to_json(), e.origin, e.revision],
        )?;
    }
    tx.execute(
        "INSERT INTO desktop_cursor(asset_id, pos) VALUES (?1,?2) ON CONFLICT(asset_id) DO UPDATE SET pos=excluded.pos",
        params![asset_id, edits.cursor as i64],
    )?;
    Ok(())
}

impl ServerStore {
    /// Make sure a catalog photo has an edit-state row, creating an unshared one (identity,
    /// revision 0) if it has none. A later `share_asset` keeps its edits. Returns true when
    /// a row was created.
    pub fn ensure_local_asset(&mut self, a: &LocalAsset) -> Result<bool> {
        let n = self.conn.execute(
            "INSERT OR IGNORE INTO assets(asset_id, shared, file_name, camera, capture_time, preview_path, preview_hash,
                 preview_size, preview_width, preview_height, source_width, source_height, revision, params, change_seq)
             VALUES (?1,0,?2,?3,?4,'','',0,0,0,0,0,0,?5,0)",
            params![a.asset_id, a.file_name, a.camera, a.capture_time_unix, EditParams::default().to_json()],
        )?;
        Ok(n > 0)
    }

    /// The desktop's view of an asset's edits: current state, revision and the reconciled
    /// undo timeline. Read-only; an asset with no row reads as never edited.
    pub fn desktop_edits(&self, asset_id: &str) -> Result<DesktopEdits> {
        let tx = self.conn.unchecked_transaction()?;
        match reconciled(&tx, asset_id) {
            Ok((e, _)) => Ok(e),
            Err(StoreError::Invalid(m)) if m.starts_with("unknown asset") => Ok(DesktopEdits {
                current: EditParams::default(),
                revision: 0,
                origin: String::new(),
                timeline: vec![],
                cursor: 0,
            }),
            Err(e) => Err(e),
        }
    }

    /// Commit a desktop edit: the whole parameter set becomes the current state as a new
    /// revision (only the fields that changed are versioned, so independent phone edits
    /// still merge), the timeline is truncated after the cursor and the state appended.
    /// Committing the state already applied is a no-op. Returns the current revision.
    pub fn desktop_commit(&mut self, asset_id: &str, params: &EditParams) -> Result<i64> {
        self.desktop_commit_from(asset_id, None, params)
    }

    /// Apply the fields changed since the editor loaded its base. Concurrent independent
    /// edits survive, and a conflicting field asks the editor to reload.
    pub fn desktop_commit_from(&mut self, asset_id: &str, base: Option<&EditParams>, params: &EditParams) -> Result<i64> {
        let mut target = params.sanitised();
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (mut e, adopted) = reconciled(&tx, asset_id)?;
        if let Some(base) = base {
            let mut merged = e.current;
            for field in base.diff(&target) {
                let current = e.current.get_field(field);
                let value = target.get_field(field);
                if current != base.get_field(field) && current != value {
                    return Err(StoreError::Invalid(format!("{} changed on another device; reload and retry", field.name())));
                }
                merged.set_field(field, &value).map_err(|err| StoreError::Invalid(err.to_string()))?;
            }
            target = merged;
        }
        if target == e.current {
            if adopted {
                persist(&tx, asset_id, &e)?;
                tx.commit()?;
            }
            return Ok(e.revision);
        }
        let changed = e.current.diff(&target);
        let rev = Self::commit_revision(&tx, asset_id, e.revision, &target, &changed, DESKTOP_ORIGIN, None)?;
        e.timeline.truncate(e.cursor);
        e.timeline.push(TimelineEntry { pos: e.cursor + 1, params: target, origin: DESKTOP_ORIGIN.into(), revision: rev });
        e.cursor += 1;
        persist(&tx, asset_id, &e)?;
        tx.commit()?;
        Ok(rev)
    }

    /// Step the desktop timeline back one state and make it current as a new revision.
    /// `None` when there is nothing to undo.
    pub fn desktop_undo(&mut self, asset_id: &str) -> Result<Option<(EditParams, i64)>> {
        self.desktop_step(asset_id, false)
    }

    /// Step the desktop timeline forward one state and make it current as a new revision.
    /// `None` when there is nothing to redo.
    pub fn desktop_redo(&mut self, asset_id: &str) -> Result<Option<(EditParams, i64)>> {
        self.desktop_step(asset_id, true)
    }

    fn desktop_step(&mut self, asset_id: &str, forward: bool) -> Result<Option<(EditParams, i64)>> {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (mut e, adopted) = match reconciled(&tx, asset_id) {
            Err(StoreError::Invalid(m)) if m.starts_with("unknown asset") => return Ok(None),
            other => other?,
        };
        let possible = if forward { e.can_redo() } else { e.can_undo() };
        if !possible {
            if adopted {
                persist(&tx, asset_id, &e)?;
                tx.commit()?;
            }
            return Ok(None);
        }
        let new_cursor = if forward { e.cursor + 1 } else { e.cursor - 1 };
        let target = state_at(&e.timeline, new_cursor);
        let changed = e.current.diff(&target);
        let rev = if changed.is_empty() {
            e.revision
        } else {
            Self::commit_revision(&tx, asset_id, e.revision, &target, &changed, DESKTOP_ORIGIN, None)?
        };
        e.cursor = new_cursor;
        persist(&tx, asset_id, &e)?;
        tx.commit()?;
        Ok(Some((target, rev)))
    }

    /// One-time import of a phase-2 catalog's edit history for an asset: the states become
    /// the timeline, the cursor is restored, and the state at the cursor becomes current as
    /// a desktop revision. Skipped (returns false) when the asset already has edit history
    /// or a timeline in the store, so running it twice cannot duplicate anything.
    pub fn import_desktop_history(&mut self, asset_id: &str, states: &[EditParams], cursor: usize) -> Result<bool> {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (current, revision) = Self::load(&tx, asset_id)?;
        let (timeline, _) = load_timeline(&tx, asset_id)?;
        if revision != 0 || !timeline.is_empty() || states.is_empty() {
            return Ok(false);
        }
        let cursor = cursor.min(states.len());
        let mut e = DesktopEdits {
            current,
            revision,
            origin: DESKTOP_ORIGIN.into(),
            timeline: states
                .iter()
                .enumerate()
                .map(|(i, p)| TimelineEntry { pos: i + 1, params: p.sanitised(), origin: DESKTOP_ORIGIN.into(), revision: 0 })
                .collect(),
            cursor,
        };
        let target = state_at(&e.timeline, cursor);
        let changed = current.diff(&target);
        if !changed.is_empty() {
            let rev = Self::commit_revision(&tx, asset_id, revision, &target, &changed, DESKTOP_ORIGIN, None)?;
            e.timeline[cursor - 1].revision = rev;
            e.revision = rev;
            e.current = target;
        }
        persist(&tx, asset_id, &e)?;
        tx.commit()?;
        Ok(true)
    }

    /// The store-wide change counter. It moves on every edit, share and conflict change from
    /// any origin, so a UI can poll it cheaply to notice that the phone changed something.
    pub fn change_seq(&self) -> Result<i64> {
        let v: String = self.conn.query_row("SELECT value FROM meta WHERE key='change_seq'", [], |r| r.get(0))?;
        Ok(v.parse().unwrap_or(0))
    }
}
