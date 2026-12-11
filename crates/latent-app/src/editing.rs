//! Edit state, undo/redo and before/after, on top of the shared edit store.
//!
//! Edits are parameters, never baked pixels: the original is re-decoded and the parameters
//! re-applied on every render, which is what makes non-destructive editing, reset, undo and
//! before/after all fall out of the same mechanism (spec section 2: "Persist edits
//! non-destructively across restarts; support before/after viewing").
//!
//! ## One edit model, one store
//!
//! The parameters are `latent-edit/v1` ([`EditParams`]), the document the iPhone and the
//! sync protocol use (decision 0005). They live in the **edit store**, `sync.sqlite`
//! ([`latent_sync::ServerStore`]), which is also what `latent-syncd` serves to paired
//! phones. The catalog holds no edit state (decision 0006):
//!
//! - a desktop commit, undo, redo or reset is one transaction in that store and a **new
//!   revision**, versioned per field, so it reaches the phone and merges with independent
//!   phone edits;
//! - an edit that arrived from the phone is the current state the next time anything reads
//!   it, so the detail view and full-resolution export apply it with no extra step;
//! - the undo timeline and its cursor are persisted next to the state, so undo and redo
//!   survive a restart, and a commit after an undo discards the redo branch even when the
//!   undo happened in another session. A phone edit is adopted into the timeline the next
//!   time the desktop edits that photo, so undo on the Mac can step back over it.

use std::path::Path;

use latent_core::error::{Error, Result};
use latent_core::PhotoId;
use latent_edit::EditParams;
use latent_sync::server_store::{DesktopEdits, LocalAsset, StoreError, TimelineEntry};

use crate::Library;

/// Where the cursor sits for a photo, in timeline entries (0 = identity).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EditPosition {
    /// Number of timeline entries that exist.
    pub history_len: usize,
    /// Index of the applied state: 0 is identity, `n` is timeline entry `n`.
    pub cursor: usize,
}

impl EditPosition {
    /// True when an undo is possible.
    pub fn can_undo(&self) -> bool {
        self.cursor > 0
    }

    /// True when a redo is possible.
    pub fn can_redo(&self) -> bool {
        self.cursor < self.history_len
    }
}

/// The edit store that belongs to a catalog: `<catalog dir>/sync/sync.sqlite`. For the
/// default catalog that is `latent-syncd`'s default state directory, so the Qt app and the
/// sync endpoint open the same file.
pub fn default_edit_store_path(catalog_path: &Path) -> std::path::PathBuf {
    default_sync_dir(catalog_path).join("sync.sqlite")
}

/// A custom endpoint state directory can be shared with the Qt and CLI processes.
pub fn default_sync_dir(catalog_path: &Path) -> std::path::PathBuf {
    std::env::var_os("LATENT_SYNC_STATE_DIR").map(std::path::PathBuf::from).unwrap_or_else(||
        catalog_path.parent().unwrap_or_else(|| Path::new(".")).join("sync")
    )
}

pub(crate) fn store_err(e: StoreError) -> Error {
    Error::Catalog(format!("edit store: {e}"))
}

impl Library {
    /// The photo's current edit state (identity when it has never been edited), wherever
    /// the edit was made: this Mac, `latent-syncd edit`, or a paired iPhone.
    pub fn edit(&self, photo_id: &PhotoId) -> Result<EditParams> {
        Ok(self.edit_state(photo_id)?.current)
    }

    /// Current state, store revision and the undo timeline, in one read.
    pub fn edit_state(&self, photo_id: &PhotoId) -> Result<DesktopEdits> {
        self.edit_store.desktop_edits(&photo_id.to_hex()).map_err(store_err)
    }

    /// Commit a new edit state as a new revision: truncate the redo branch, append, and
    /// move the cursor. Committing the state already applied changes nothing.
    ///
    /// Returns the store revision now current.
    pub fn set_edit(&mut self, photo_id: &PhotoId, state: &EditParams) -> Result<i64> {
        self.set_edit_from(photo_id, None, state)
    }

    /// Commit a UI gesture against the state displayed when it started.
    pub fn set_edit_from(&mut self, photo_id: &PhotoId, base: Option<&EditParams>, state: &EditParams) -> Result<i64> {
        self.ensure_edit_row(photo_id)?;
        self.edit_store.desktop_commit_from(&photo_id.to_hex(), base, state).map_err(store_err)
    }

    /// Reset to the identity state, as a committed edit (so it is undoable).
    pub fn reset_edit(&mut self, photo_id: &PhotoId) -> Result<i64> {
        self.set_edit(photo_id, &EditParams::default())
    }

    /// Step back one state; it becomes current as a new revision. Returns the state now
    /// applied, or `None` when there is nothing to undo.
    pub fn undo(&mut self, photo_id: &PhotoId) -> Result<Option<EditParams>> {
        Ok(self.edit_store.desktop_undo(&photo_id.to_hex()).map_err(store_err)?.map(|(p, _)| p))
    }

    /// Step forward one state; it becomes current as a new revision. Returns the state now
    /// applied, or `None` when there is nothing to redo.
    pub fn redo(&mut self, photo_id: &PhotoId) -> Result<Option<EditParams>> {
        Ok(self.edit_store.desktop_redo(&photo_id.to_hex()).map_err(store_err)?.map(|(p, _)| p))
    }

    /// The undo timeline for a photo, oldest first, including a phone edit not yet adopted.
    pub fn edit_history(&self, photo_id: &PhotoId) -> Result<Vec<TimelineEntry>> {
        Ok(self.edit_state(photo_id)?.timeline)
    }

    /// Where the undo cursor sits for a photo.
    pub fn edit_position(&self, photo_id: &PhotoId) -> Result<EditPosition> {
        let e = self.edit_state(photo_id)?;
        Ok(EditPosition { history_len: e.timeline.len(), cursor: e.cursor })
    }

    /// The state a before/after toggle should show for "before": identity.
    pub fn before_state(&self) -> EditParams {
        EditParams::default()
    }

    /// A counter that moves whenever any edit, share or conflict changes in the edit store,
    /// from any process. Cheap; a shell polls it to notice edits that arrived from the phone.
    pub fn edit_change_seq(&self) -> Result<i64> {
        self.edit_store.change_seq().map_err(store_err)
    }

    /// The edit store this library reads and writes.
    pub fn edit_store_path(&self) -> &Path {
        &self.edit_store_path
    }

    /// The as-shot colour temperature of a catalogued photo, from its recorded WB
    /// multipliers; `None` when the file has none usable. A label for the relative v1
    /// temperature slider (decision 0005, point 3); it never changes the parameter or the
    /// pixels.
    pub fn as_shot_kelvin(&self, photo_id: &PhotoId) -> Result<Option<f64>> {
        let record = self
            .catalog
            .photo(photo_id)?
            .ok_or_else(|| Error::NotFound(format!("no photo with id {photo_id}")))?;
        latent_render::as_shot_kelvin(&record.file_path)
    }

    fn ensure_edit_row(&mut self, photo_id: &PhotoId) -> Result<()> {
        let record = self
            .catalog
            .photo(photo_id)?
            .ok_or_else(|| Error::NotFound(format!("no photo with id {photo_id}")))?;
        self.edit_store
            .ensure_local_asset(&LocalAsset {
                asset_id: photo_id.to_hex(),
                file_name: record.file_name.clone(),
                camera: record.metadata.camera(),
                capture_time_unix: record.metadata.timestamp_unix,
            })
            .map_err(store_err)?;
        Ok(())
    }

    /// Move phase-2 edit histories out of the catalog into the edit store, once. Each photo
    /// is imported (skipped if the store already has edits for it) and only then cleared
    /// from the catalog, so a crash in between re-runs harmlessly.
    pub(crate) fn import_legacy_edits(&mut self) -> Result<usize> {
        let legacy = self.catalog.legacy_edit_histories()?;
        let mut imported = 0;
        for h in legacy {
            if self.catalog.photo(&h.photo_id)?.is_none() {
                self.catalog.clear_legacy_edits(&h.photo_id)?;
                continue;
            }
            self.ensure_edit_row(&h.photo_id)?;
            if self
                .edit_store
                .import_desktop_history(&h.photo_id.to_hex(), &h.states, h.cursor)
                .map_err(store_err)?
            {
                imported += 1;
                self.catalog.clear_legacy_edits(&h.photo_id)?;
            }
        }
        Ok(imported)
    }
}
