//! The desktop edit path through the sync store: one edit state per photo, a persistent
//! undo timeline, and phone edits adopted into it (docs/decisions/0006-one-edit-store.md).

use latent_edit::EditParams;
use latent_sync::protocol::Op;
use latent_sync::server_store::{LocalAsset, NewAsset, ServerStore};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::PathBuf;

const A: &str = "0123456789abcdef0123456789abcdef";

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("latent-desktop-timeline-{name}-{}", latent_sync::client::random_id()));
    std::fs::create_dir_all(&d).unwrap();
    d.join("sync.sqlite")
}

fn local(store: &mut ServerStore) {
    store
        .ensure_local_asset(&LocalAsset { asset_id: A.into(), file_name: "a.rw2".into(), camera: "Cam".into(), capture_time_unix: None })
        .unwrap();
}

fn share(s: &mut ServerStore, path: &std::path::Path) {
    s.share_asset(&NewAsset {
        asset_id: A.into(),
        file_name: "a.rw2".into(),
        camera: "Cam".into(),
        capture_time_unix: None,
        preview_path: path.with_file_name("a.lsp"),
        preview_hash: "ab".into(),
        preview_size: 1,
        preview_width: 4,
        preview_height: 3,
        source_width: 8,
        source_height: 6,
        session_id: String::new(),
        session_name: String::new(),
        folder: String::new(),
    })
    .unwrap();
}

fn ev(v: f32) -> EditParams {
    EditParams { exposure: v, ..Default::default() }
}

fn phone_op(store: &mut ServerStore, base: i64, changes: serde_json::Value) -> latent_sync::protocol::OpResult {
    let changes: BTreeMap<String, serde_json::Value> = serde_json::from_value(changes).unwrap();
    store
        .apply_op(
            "phone-1",
            &Op { op_id: latent_sync::client::random_id(), asset_id: A.into(), base_revision: base, changes, resolves: vec![], device_time_unix: 0 },
        )
        .unwrap()
}

#[test]
fn commits_undo_and_redo_are_new_revisions_and_survive_reopening() {
    let path = tmp("basic");
    let mut s = ServerStore::open(&path).unwrap();
    assert_eq!(s.desktop_edits(A).unwrap().revision, 0, "an unknown asset reads as never edited");
    local(&mut s);
    assert_eq!(s.desktop_undo(A).unwrap(), None);

    assert_eq!(s.desktop_commit(A, &ev(1.0)).unwrap(), 1);
    assert_eq!(s.desktop_commit(A, &ev(2.0)).unwrap(), 2);
    assert_eq!(s.desktop_commit(A, &ev(2.0)).unwrap(), 2, "committing the applied state is a no-op");

    let (p, rev) = s.desktop_undo(A).unwrap().unwrap();
    assert_eq!((p.exposure, rev), (1.0, 3), "undo is a new revision, never a rewrite");
    let (p, rev) = s.desktop_undo(A).unwrap().unwrap();
    assert_eq!((p, rev), (EditParams::default(), 4));
    assert_eq!(s.desktop_undo(A).unwrap(), None, "cannot undo past identity");
    let (p, _) = s.desktop_redo(A).unwrap().unwrap();
    assert_eq!(p.exposure, 1.0);
    drop(s);

    // A new process (app restart) resumes at the persisted cursor.
    let mut s = ServerStore::open(&path).unwrap();
    let e = s.desktop_edits(A).unwrap();
    assert_eq!((e.cursor, e.timeline.len(), e.current.exposure), (1, 2, 1.0));
    assert!(e.can_undo() && e.can_redo());
    let (p, _) = s.desktop_redo(A).unwrap().unwrap();
    assert_eq!(p.exposure, 2.0);

    // A commit after an undo discards the forward history.
    s.desktop_undo(A).unwrap().unwrap();
    s.desktop_commit(A, &EditParams { contrast: 50.0, ..Default::default() }).unwrap();
    let e = s.desktop_edits(A).unwrap();
    assert_eq!(e.timeline.len(), 2);
    assert!(!e.can_redo());
    assert_eq!(e.timeline[1].params.contrast, 50.0);

    // The full revision history is append-only: every commit, undo and redo is in it.
    let history = s.history(A).unwrap();
    let revs: Vec<i64> = history.iter().map(|h| h.0).collect();
    assert_eq!(revs, (1..=history.len() as i64).collect::<Vec<_>>());
    assert!(history.iter().all(|h| h.2 == "desktop"));
}

#[test]
fn a_phone_edit_becomes_current_and_is_adopted_into_the_undo_timeline() {
    let path = tmp("adopt");
    let mut s = ServerStore::open(&path).unwrap();
    local(&mut s);
    s.desktop_commit(A, &ev(1.0)).unwrap();

    share(&mut s, &path);
    // The phone (base revision 1) changes temperature; independent of the Mac's exposure.
    let r = phone_op(&mut s, 1, json!({"temperature": 20.0}));
    assert_eq!(r.status, "applied");
    let e = s.desktop_edits(A).unwrap();
    assert_eq!((e.current.exposure, e.current.temperature), (1.0, 20.0), "the Mac sees the phone edit");
    assert_eq!(e.timeline.len(), 2);
    assert_eq!(e.timeline[1].origin, "phone-1");
    assert_eq!(e.cursor, 2);

    // Undo on the Mac steps back over the phone edit, as a new desktop revision.
    let (p, rev) = s.desktop_undo(A).unwrap().unwrap();
    assert_eq!((p.exposure, p.temperature), (1.0, 0.0));
    assert_eq!(s.edit_state(A).unwrap(), (p, rev));
    assert_eq!(s.history(A).unwrap().last().unwrap().2, "desktop");

    // A stale phone op on the field the Mac just changed is a preserved conflict.
    let r = phone_op(&mut s, 2, json!({"temperature": 35.0}));
    assert_eq!(r.conflicts.len(), 1, "{r:?}");
    assert_eq!(s.edit_state(A).unwrap().0.temperature, 0.0, "the server keeps its value");
}

#[test]
fn edits_made_before_sharing_are_kept_and_never_shared_rows_stay_off_the_wire() {
    let path = tmp("share");
    let mut s = ServerStore::open(&path).unwrap();
    local(&mut s);
    s.desktop_commit(A, &ev(-0.5)).unwrap();
    let (changes, _) = s.changes_since(0).unwrap();
    assert_eq!(phone_op(&mut s, 0, json!({"exposure": 4})).status, "rejected");
    assert!(changes.is_empty(), "a never-shared photo is not announced to devices");

    share(&mut s, &path);
    let (changes, _) = s.changes_since(0).unwrap();
    assert_eq!(changes.len(), 1);
    assert_eq!(EditParams::from_json(&changes[0].params).unwrap().exposure, -0.5, "sharing keeps the edit");
    assert!(!s.ensure_local_asset(&LocalAsset { asset_id: A.into(), file_name: "x".into(), camera: "y".into(), capture_time_unix: None }).unwrap());
    assert!(s.asset(A).unwrap().unwrap().shared, "ensure never unshares or overwrites");
}

#[test]
fn a_phase2_history_imports_once_with_its_cursor() {
    let path = tmp("import");
    let mut s = ServerStore::open(&path).unwrap();
    local(&mut s);
    let states = [ev(1.0), ev(2.0), ev(3.0)];
    assert!(s.import_desktop_history(A, &states, 2).unwrap());
    assert!(!s.import_desktop_history(A, &states, 3).unwrap(), "second import is skipped");
    let e = s.desktop_edits(A).unwrap();
    assert_eq!((e.cursor, e.timeline.len(), e.current.exposure), (2, 3, 2.0));
    let (p, _) = s.desktop_redo(A).unwrap().unwrap();
    assert_eq!(p.exposure, 3.0, "redo imported from the phase-2 cursor still works");
}
