//! Edit state, undo/redo and before/after, on top of the catalog.
//!
//! Edits are parameters, never baked pixels: the original is re-decoded and the parameters
//! re-applied on every render, which is what makes non-destructive editing, reset, undo and
//! before/after all fall out of the same mechanism (spec section 2: "Persist edits
//! non-destructively across restarts; support before/after viewing").
//!
//! ## The undo model
//!
//! The catalog keeps an append-only history of committed states per photo plus a current
//! state. This module adds the only piece the database should not own: a **cursor** per
//! photo, held in memory, saying which history entry is currently applied.
//!
//! - `set_edit` truncates any forward history past the cursor, appends the new state and
//!   moves the cursor to it. That is the standard "editing after undo discards redo" rule.
//! - `undo` moves the cursor back and applies that history entry as current, without
//!   appending. `redo` moves it forward the same way.
//! - Cursor 0 means "identity", which is not stored in history, so undoing the first edit
//!   returns the photo to its unedited state rather than failing.
//!
//! The cursor is per `Library` instance but seeded from the persisted current state, so a
//! fresh session (an app restart, or the next CLI invocation) resumes where the previous
//! one left off: undo and redo both survive a restart, and a commit after an undo still
//! discards the forward history even when the undo happened in another session.

use std::collections::HashMap;

use latent_core::edits::EditState;
use latent_core::error::Result;
use latent_core::PhotoId;

use crate::Library;

/// Where the cursor sits for a photo, in history entries (0 = identity).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EditPosition {
    /// Number of history entries that exist.
    pub history_len: usize,
    /// Index of the applied state: 0 is identity, `n` is history entry `n`.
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

impl Library {
    /// The photo's current edit state, or identity when it has never been edited.
    pub fn edit(&self, photo_id: &PhotoId) -> Result<EditState> {
        Ok(self.catalog.edit(photo_id)?.unwrap_or_else(EditState::identity))
    }

    /// Commit a new edit state: truncate forward history, append, and move the cursor.
    ///
    /// Returns the new revision number.
    pub fn set_edit(&mut self, photo_id: &PhotoId, state: &EditState) -> Result<i64> {
        let history = self.catalog.edit_history(photo_id)?;
        let cursor = self.cursor_for(photo_id, &history);
        if cursor < history.len() {
            let keep = if cursor == 0 { 0 } else { history[cursor - 1].revision };
            self.catalog.truncate_edit_history_after(photo_id, keep)?;
        }
        let revision = self.catalog.save_edit(photo_id, state)?;
        self.edit_cursors.insert(*photo_id, cursor + 1);
        Ok(revision)
    }

    /// Reset to the identity state, as a committed edit (so it is undoable).
    pub fn reset_edit(&mut self, photo_id: &PhotoId) -> Result<i64> {
        self.set_edit(photo_id, &EditState::identity())
    }

    /// Move the cursor back one state and apply it. Returns the state now applied, or
    /// `None` when there is nothing to undo.
    pub fn undo(&mut self, photo_id: &PhotoId) -> Result<Option<EditState>> {
        let history = self.catalog.edit_history(photo_id)?;
        let cursor = self.cursor_for(photo_id, &history);
        if cursor == 0 {
            return Ok(None);
        }
        let new_cursor = cursor - 1;
        let state = state_at(&history, new_cursor);
        self.catalog
            .set_current_edit(photo_id, &state, revision_at(&history, new_cursor))?;
        self.edit_cursors.insert(*photo_id, new_cursor);
        Ok(Some(state))
    }

    /// Move the cursor forward one state and apply it. Returns the state now applied, or
    /// `None` when there is nothing to redo.
    pub fn redo(&mut self, photo_id: &PhotoId) -> Result<Option<EditState>> {
        let history = self.catalog.edit_history(photo_id)?;
        let cursor = self.cursor_for(photo_id, &history);
        if cursor >= history.len() {
            return Ok(None);
        }
        let new_cursor = cursor + 1;
        let state = state_at(&history, new_cursor);
        self.catalog
            .set_current_edit(photo_id, &state, revision_at(&history, new_cursor))?;
        self.edit_cursors.insert(*photo_id, new_cursor);
        Ok(Some(state))
    }

    /// The committed history, oldest first.
    pub fn edit_history(&self, photo_id: &PhotoId) -> Result<Vec<latent_catalog::EditRevision>> {
        self.catalog.edit_history(photo_id)
    }

    /// Cursor position, for enabling/disabling undo and redo in the UI.
    pub fn edit_position(&mut self, photo_id: &PhotoId) -> Result<EditPosition> {
        let history = self.catalog.edit_history(photo_id)?;
        let history_len = history.len();
        let cursor = self.cursor_for(photo_id, &history);
        Ok(EditPosition { history_len, cursor })
    }

    /// The state a before/after toggle should show for "before": identity.
    pub fn before_state(&self) -> EditState {
        EditState::identity()
    }

    fn cursor_for(&mut self, photo_id: &PhotoId, history: &[latent_catalog::EditRevision]) -> usize {
        let len = history.len();
        if let Some(&c) = self.edit_cursors.get(photo_id) {
            // A cursor past the end means history was truncated elsewhere; clamp.
            return c.min(len);
        }
        let seeded = match self.catalog.current_edit_revision(photo_id) {
            Ok(Some(revision)) => history.iter().filter(|r| r.revision <= revision).count(),
            // Never edited, or unreadable: fall back to the newest state.
            _ => len,
        };
        self.edit_cursors.insert(*photo_id, seeded);
        seeded
    }
}

fn state_at(history: &[latent_catalog::EditRevision], cursor: usize) -> EditState {
    if cursor == 0 {
        EditState::identity()
    } else {
        history[cursor - 1].state
    }
}

/// The history revision a cursor position points at; 0 is identity, which has no row.
fn revision_at(history: &[latent_catalog::EditRevision], cursor: usize) -> i64 {
    if cursor == 0 {
        0
    } else {
        history[cursor - 1].revision
    }
}

/// Convenience for shells: the map of cursors is private, so expose nothing mutable here.
pub type CursorMap = HashMap<PhotoId, usize>;
