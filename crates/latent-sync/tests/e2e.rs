//! End-to-end sync tests: a real Mac-side server on a loopback socket, real Noise
//! handshakes, real SQLite stores on both sides. Nothing is mocked except that the "Mac
//! owner typing the code" step is performed through the same store call the CLI uses.

use latent_edit::{EditParams, Field};
use latent_sync::channel::{hex, Identity};
use latent_sync::client::{self, ClientStore, PairingSession};
use latent_sync::protocol::{Op, Request, Response};
use latent_sync::server::{serve, Faults, ServerConfig};
use latent_sync::server_store::{NewAsset, ServerStore};
use serde_json::json;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("latent-sync-test-{name}-{}", latent_sync::client::random_id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

struct Mac {
    cfg: Arc<ServerConfig>,
    stop: Arc<AtomicBool>,
    addr: String,
    dir: PathBuf,
}

impl Mac {
    fn start(name: &str) -> Mac {
        let dir = tmp(name);
        let cfg = Arc::new(ServerConfig {
            identity: Identity::generate(),
            store_path: dir.join("sync.sqlite"),
            pairing_timeout: Duration::from_secs(10),
            log: Box::new(|_| {}),
            faults: Faults::default(),
        });
        ServerStore::open(&cfg.store_path).unwrap().set_server_name("Test Mac").unwrap();
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap().to_string();
        let stop = Arc::new(AtomicBool::new(false));
        let (c, s) = (cfg.clone(), stop.clone());
        std::thread::spawn(move || serve(l, c, s).unwrap());
        Mac { cfg, stop, addr, dir }
    }
    fn store(&self) -> ServerStore {
        ServerStore::open(&self.cfg.store_path).unwrap()
    }
    /// Share an asset whose preview is `size` bytes of deterministic data.
    fn share(&self, id: &str, size: usize) -> Vec<u8> {
        let data: Vec<u8> = (0..size).map(|i| ((i * 7919) % 251) as u8).collect();
        let p = self.dir.join(format!("{id}.lsp"));
        std::fs::write(&p, &data).unwrap();
        self.store()
            .share_asset(&NewAsset {
                asset_id: id.into(),
                file_name: format!("{id}.RW2"),
                camera: "Panasonic DC-S9".into(),
                capture_time_unix: Some(1_700_000_000),
                preview_path: p,
                preview_hash: blake3::hash(&data).to_hex().to_string(),
                preview_size: size as u64,
                preview_width: 2560,
                preview_height: 1707,
                source_width: 6000,
                source_height: 4000,
                session_id: "street-session".into(),
                session_name: "Street".into(),
                folder: "capture".into(),
                ..Default::default()
            })
            .unwrap();
        data
    }
}

impl Drop for Mac {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

struct Phone {
    id: Identity,
    dir: PathBuf,
    store: ClientStore,
}

impl Phone {
    fn new(name: &str) -> Phone {
        let dir = tmp(name);
        Phone { id: Identity::generate(), store: ClientStore::open(&dir).unwrap(), dir }
    }
    fn reopen(self) -> Phone {
        let Phone { id, dir, store } = self;
        drop(store); // the "app kill": no orderly shutdown of anything
        Phone { id, store: ClientStore::open(&dir).unwrap(), dir }
    }
    fn sync(&mut self, mac: &Mac) -> Result<client::SyncReport, client::SyncError> {
        client::sync(&mut self.store, &self.id, &mac.addr, "Test iPhone")
    }
    fn edit(&mut self, asset: &str, f: impl FnOnce(&mut EditParams)) {
        let mut p = self.store.local_params(asset).unwrap();
        f(&mut p);
        self.store.set_local_params(asset, &p).unwrap();
    }
}

/// Pair through the real protocol; the Mac owner "types" the code the phone shows.
fn pair(mac: &Mac, phone: &mut Phone) {
    let session = PairingSession::begin(&mac.addr, &phone.id, "Test iPhone").unwrap();
    let code = session.code().to_string();
    let mut st = mac.store();
    let approved = st.approve_by_sas(&code).unwrap();
    assert_eq!(approved.device_name, "Test iPhone");
    let info = session.wait().unwrap();
    assert_eq!(info.public_key, hex(&mac.cfg.identity.public), "phone pins the real Mac key");
    phone.store.set_server(&info).unwrap();
}

const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

#[test]
fn unpaired_devices_get_nothing_and_a_wrong_code_does_not_authorise() {
    let mac = Mac::start("unpaired");
    mac.share(A, 1000);
    let mut phone = Phone::new("unpaired-phone");
    // Not paired at all: the client refuses before connecting.
    assert_eq!(phone.sync(&mac).unwrap_err().kind, "not_paired");
    // Pretend to be paired with this Mac (pin its key) without approval: the Mac refuses.
    phone
        .store
        .set_server(&client::ServerInfo {
            server_id: "x".into(),
            server_name: "x".into(),
            public_key: hex(&mac.cfg.identity.public),
            fingerprint: String::new(),
            address: mac.addr.clone(),
        })
        .unwrap();
    assert_eq!(phone.sync(&mac).unwrap_err().kind, "not_paired");
    assert!(phone.store.assets().unwrap().is_empty());

    // A pairing request approved with the wrong code stays pending, then times out as denied.
    let session = PairingSession::begin(&mac.addr, &phone.id, "Test iPhone").unwrap();
    let wrong = format!("{:06}", (session.code().parse::<u32>().unwrap() + 1) % 1_000_000);
    assert!(mac.store().approve_by_sas(&wrong).is_err());
    assert_eq!(mac.store().pending_pairings().unwrap().len(), 1);
    let id = mac.store().pending_pairings().unwrap()[0].id;
    mac.store().deny(id).unwrap();
    assert_eq!(session.wait().unwrap_err().kind, "denied");
    assert!(mac.store().devices().unwrap().is_empty());
}

#[test]
fn pairing_sync_previews_and_revocation() {
    let mac = Mac::start("pair");
    let preview = mac.share(A, 1_300_000); // three chunks
    let mut phone = Phone::new("pair-phone");
    pair(&mac, &mut phone);
    let r = phone.sync(&mac).unwrap();
    assert_eq!((r.pulled, r.previews_completed), (1, 1));
    assert_eq!(std::fs::read(phone.store.preview_path(A)).unwrap(), preview);
    let assets = phone.store.assets().unwrap();
    assert_eq!(assets[0].preview_state, "ready");
    assert_eq!(assets[0].camera, "Panasonic DC-S9");

    // Revoke: the very next sync is refused, and nothing new arrives.
    let devices = mac.store().devices().unwrap();
    mac.store().revoke(&devices[0].device_id[..6]).unwrap();
    mac.share(B, 10);
    assert_eq!(phone.sync(&mac).unwrap_err().kind, "revoked");
    assert_eq!(phone.store.assets().unwrap().len(), 1);
}

#[test]
fn a_different_mac_with_the_same_address_is_refused() {
    let mac = Mac::start("pin");
    mac.share(A, 100);
    let mut phone = Phone::new("pin-phone");
    pair(&mac, &mut phone);
    let impostor = Mac::start("impostor");
    let e = client::sync(&mut phone.store, &phone.id, &impostor.addr, "Test iPhone").unwrap_err();
    assert_eq!(e.kind, "identity_mismatch");
}

#[test]
fn offline_edits_survive_an_app_kill_and_sync_exactly_once() {
    let mac = Mac::start("offline");
    mac.share(A, 100);
    let mut phone = Phone::new("offline-phone");
    pair(&mac, &mut phone);
    phone.sync(&mac).unwrap();

    // Offline: three slider moves on exposure coalesce into one op; a crop is a second field.
    for ev in [0.3f32, 0.6, 0.9] {
        phone.edit(A, |p| p.exposure = ev);
    }
    phone.edit(A, |p| p.crop = latent_edit::Crop { x: 0.1, y: 0.1, w: 0.8, h: 0.8 });
    assert_eq!(phone.store.outbox_len().unwrap(), 1, "unsent edits coalesce");
    let mut phone = phone.reopen();
    assert_eq!(phone.store.outbox_len().unwrap(), 1, "outbox is durable across an app kill");
    assert_eq!(phone.store.local_params(A).unwrap().exposure, 0.9);

    let r = phone.sync(&mac).unwrap();
    assert_eq!((r.pushed, r.duplicates, r.new_conflicts), (1, 0, 0));
    let (p, rev) = mac.store().edit_state(A).unwrap();
    assert_eq!((p.exposure, p.crop.w, rev), (0.9, 0.8, 1));
    // Syncing again changes nothing.
    phone.sync(&mac).unwrap();
    assert_eq!(mac.store().edit_state(A).unwrap().1, 1);
    assert_eq!(mac.store().history(A).unwrap().len(), 1);
}

#[test]
fn a_lost_acknowledgement_is_retried_without_double_applying() {
    let mac = Mac::start("ack");
    mac.share(A, 100);
    let mut phone = Phone::new("ack-phone");
    pair(&mac, &mut phone);
    phone.sync(&mac).unwrap();
    phone.edit(A, |p| p.contrast = 25.0);

    mac.cfg.faults.drop_before_push_response.store(true, Ordering::SeqCst);
    assert_eq!(phone.sync(&mac).unwrap_err().kind, "network");
    assert_eq!(mac.store().edit_state(A).unwrap().1, 1, "the Mac applied it");
    assert_eq!(phone.store.outbox_len().unwrap(), 1, "the phone never saw the ack");

    // Edit again after the failed attempt: must NOT be merged into the in-flight op.
    phone.edit(A, |p| p.saturation = -30.0);
    assert_eq!(phone.store.outbox_len().unwrap(), 2);

    let r = phone.sync(&mac).unwrap();
    assert_eq!((r.pushed, r.duplicates, r.new_conflicts), (2, 1, 0));
    let (p, rev) = mac.store().edit_state(A).unwrap();
    assert_eq!((p.contrast, p.saturation, rev), (25.0, -30.0, 2));
    assert_eq!(mac.store().applied_op_count().unwrap(), 2);
}

#[test]
fn a_duplicated_message_is_idempotent() {
    let mac = Mac::start("dup");
    mac.share(A, 100);
    let phone_id = Identity::generate();
    let dev = latent_sync::channel::device_id(&phone_id.public);
    let op = Op {
        op_id: "0123456789abcdef0123456789abcdef".into(),
        asset_id: A.into(),
        base_revision: 0,
        changes: [("tint".to_string(), json!(12.5))].into(),
        resolves: vec![],
        device_time_unix: 0,
    };
    let mut st = mac.store();
    let first = st.apply_op(&dev, &op).unwrap();
    let second = st.apply_op(&dev, &op).unwrap();
    assert!(!first.duplicate && second.duplicate);
    assert_eq!((first.revision, second.revision), (1, 1));
    assert_eq!(st.history(A).unwrap().len(), 1);
}

#[test]
fn same_field_edits_conflict_and_are_preserved_independent_fields_merge() {
    let mac = Mac::start("conflict");
    mac.share(A, 100);
    let mut phone = Phone::new("conflict-phone");
    pair(&mac, &mut phone);
    phone.sync(&mac).unwrap();

    // Both edit exposure while apart; the phone also edits tint, the Mac also crops.
    phone.edit(A, |p| {
        p.exposure = 1.5;
        p.tint = 10.0;
    });
    mac.store()
        .apply_local_edit(A, &[(Field::Exposure, json!(-0.5)), (Field::Crop, json!({"x":0.0,"y":0.0,"w":0.5,"h":0.5}))])
        .unwrap();

    let r = phone.sync(&mac).unwrap();
    assert_eq!(r.new_conflicts, 1);
    let (p, _) = mac.store().edit_state(A).unwrap();
    assert_eq!((p.exposure, p.tint, p.crop.w), (-0.5, 10.0, 0.5), "Mac keeps its exposure; tint and crop merge");
    let conflicts = phone.store.conflicts().unwrap();
    assert_eq!(conflicts.len(), 1);
    assert_eq!((conflicts[0].mac_value.clone(), conflicts[0].device_value.clone()), (json!(-0.5), json!(1.5)));
    let local = phone.store.local_params(A).unwrap();
    assert_eq!((local.exposure, local.crop.w), (1.5, 0.5), "phone keeps its conflicted value visible, adopts the Mac crop");
    assert_eq!(mac.store().all_conflicts(true).unwrap().len(), 1);

    // The user chooses the iPhone value; this goes through the outbox like any edit.
    phone.store.resolve_conflict(conflicts[0].conflict_id, true).unwrap();
    phone.sync(&mac).unwrap();
    assert_eq!(mac.store().edit_state(A).unwrap().0.exposure, 1.5);
    assert!(mac.store().all_conflicts(true).unwrap().is_empty());
    assert!(phone.store.conflicts().unwrap().is_empty());
    // Every version is recoverable from history, including the Mac's -0.5.
    let h = mac.store().history(A).unwrap();
    assert!(h.iter().any(|(_, p, o)| o == "desktop" && EditParams::from_json(p).unwrap().exposure == -0.5));
}

#[test]
fn keep_mac_resolution_adopts_the_mac_value() {
    let mac = Mac::start("keepmac");
    mac.share(A, 100);
    let mut phone = Phone::new("keepmac-phone");
    pair(&mac, &mut phone);
    phone.sync(&mac).unwrap();
    phone.edit(A, |p| p.saturation = 40.0);
    mac.store().apply_local_edit(A, &[(Field::Saturation, json!(-20))]).unwrap();
    phone.sync(&mac).unwrap();
    let c = phone.store.conflicts().unwrap()[0].conflict_id;
    phone.store.resolve_conflict(c, false).unwrap();
    assert_eq!(phone.store.local_params(A).unwrap().saturation, -20.0);
    phone.sync(&mac).unwrap();
    assert_eq!(mac.store().edit_state(A).unwrap().0.saturation, -20.0);
    assert!(mac.store().all_conflicts(true).unwrap().is_empty());
}

#[test]
fn clock_skew_has_no_effect_on_ordering() {
    // Two phones with clocks years apart edit different fields, then the same field.
    // The outcome depends only on revisions and arrival order, never on device clocks.
    let run = |skew_a: i64, skew_b: i64| {
        let mac = Mac::start("skew");
        mac.share(A, 100);
        let ids = [Identity::generate(), Identity::generate()];
        let devs: Vec<String> = ids.iter().map(|i| latent_sync::channel::device_id(&i.public)).collect();
        let mut st = mac.store();
        let op = |n: u8, field: &str, v: f64, base: i64, t: i64| Op {
            op_id: format!("{n:032x}"),
            asset_id: A.into(),
            base_revision: base,
            changes: [(field.to_string(), json!(v))].into(),
            resolves: vec![],
            device_time_unix: t,
        };
        st.apply_op(&devs[0], &op(1, "exposure", 1.0, 0, 1_700_000_000 + skew_a)).unwrap();
        st.apply_op(&devs[1], &op(2, "contrast", 30.0, 0, 1_700_000_000 + skew_b)).unwrap();
        let c = st.apply_op(&devs[1], &op(3, "exposure", -1.0, 0, 1_700_000_000 + skew_b)).unwrap();
        (st.edit_state(A).unwrap(), c.status)
    };
    let a = run(0, 0);
    let b = run(-3 * 365 * 86_400, 5 * 365 * 86_400);
    let c = run(10 * 365 * 86_400, -86_400);
    assert_eq!(a, b);
    assert_eq!(a, c);
    assert_eq!(a.1, "conflict");
    assert_eq!(a.0 .0.exposure, 1.0);
}

#[test]
fn an_interrupted_preview_transfer_resumes_and_is_verified() {
    let mac = Mac::start("resume");
    let data = mac.share(A, 1_400_000); // 3 chunks of 512 KiB
    let mut phone = Phone::new("resume-phone");
    pair(&mac, &mut phone);
    mac.cfg.faults.drop_after_preview_chunks.store(2, Ordering::SeqCst);
    assert!(phone.sync(&mac).is_err(), "connection dropped mid-transfer");
    assert_eq!(phone.store.assets().unwrap()[0].preview_state, "partial");
    let mut phone = phone.reopen(); // and the app was killed too
    let r = phone.sync(&mac).unwrap();
    assert_eq!(r.previews_completed, 1);
    assert_eq!(r.preview_bytes, 1_400_000 - 2 * 512 * 1024, "only the missing bytes were fetched");
    assert_eq!(std::fs::read(phone.store.preview_path(A)).unwrap(), data);
}

#[test]
fn desktop_edits_reach_the_phone_and_idle_reconnects_change_nothing() {
    let mac = Mac::start("pull");
    mac.share(A, 100);
    let mut phone = Phone::new("pull-phone");
    pair(&mac, &mut phone);
    phone.sync(&mac).unwrap();
    mac.store().apply_local_edit(A, &[(Field::Temperature, json!(-15))]).unwrap();
    phone.sync(&mac).unwrap();
    assert_eq!(phone.store.local_params(A).unwrap().temperature, -15.0);
    assert_eq!(phone.store.assets().unwrap()[0].server_revision, 1);

    // Reconnect several times with nothing to do: no duplicates, no new revisions.
    for _ in 0..3 {
        let r = phone.sync(&mac).unwrap();
        assert_eq!((r.pushed, r.pulled), (0, 0));
    }
    assert_eq!(mac.store().edit_state(A).unwrap().1, 1);
}

#[test]
fn protocol_version_mismatch_is_reported() {
    let mac = Mac::start("version");
    let me = Identity::generate();
    let s = std::net::TcpStream::connect(&mac.addr).unwrap();
    let mut ch = latent_sync::Channel::connect(s, &me).unwrap();
    ch.send(&latent_sync::protocol::to_bytes(&Request::Hello {
        protocol_version: 99,
        min_protocol_version: 99,
        device_name: "future".into(),
        capabilities: vec![],
    }))
    .unwrap();
    let r: Response = serde_json::from_slice(&ch.recv().unwrap()).unwrap();
    assert!(matches!(r, Response::Error { ref code, .. } if code == "protocol_mismatch"), "{r:?}");
}

#[test]
fn culling_metadata_syncs_two_way_merges_and_preserves_conflicts() {
    let mac = Mac::start("culling");
    mac.share(A, 128);
    let mut phone = Phone::new("culling-phone");
    pair(&mac, &mut phone);
    phone.sync(&mac).unwrap();

    // Independent changes: phone sets 4 stars + pick, Mac sets Green label (4) + keywords.
    phone.store.set_local_culling(A, Some(4), None, Some(1)).unwrap();
    mac.store()
        .apply_local_culling(A, None, Some(4), None, Some(&["street".into(), "tokyo".into()]))
        .unwrap();

    let r = phone.sync(&mac).unwrap();
    assert_eq!(r.new_conflicts, 0);
    let mac_c = mac.store().culling_state(A).unwrap();
    assert_eq!((mac_c.rating, mac_c.color_label, mac_c.pick_flag), (4, 4, 1));
    let phone_a = phone.store.assets().unwrap().remove(0);
    assert_eq!((phone_a.rating, phone_a.color_label, phone_a.pick_flag), (4, 4, 1));
    assert_eq!(phone_a.keywords, vec!["street".to_string(), "tokyo".to_string()]);
    assert_eq!(phone_a.session_id, "street-session");
    assert_eq!(phone_a.session_name, "Street");
    assert_eq!(phone_a.folder, "capture");

    // Same-field concurrent culling edits: Mac sets 5 stars, phone sets 2 stars -> conflict.
    mac.store().apply_local_culling(A, Some(5), None, None, None).unwrap();
    phone.store.set_local_culling(A, Some(2), None, None).unwrap();
    let r = phone.sync(&mac).unwrap();
    assert_eq!(r.new_conflicts, 1);
    assert_eq!(mac.store().culling_state(A).unwrap().rating, 5);
    let conflicts = phone.store.conflicts().unwrap();
    assert_eq!(conflicts.len(), 1);
    assert_eq!(conflicts[0].field, "culling.rating");

    // Resolve keeping iPhone's 2 stars.
    phone.store.resolve_conflict(conflicts[0].conflict_id, true).unwrap();
    phone.sync(&mac).unwrap();
    assert_eq!(mac.store().culling_state(A).unwrap().rating, 2);
    assert_eq!(phone.store.local_culling(A).unwrap().rating, 2);
    assert!(phone.store.conflicts().unwrap().is_empty());
}

#[test]
fn phone_undo_and_redo_persist_across_restarts_and_sync_to_mac() {
    let mac = Mac::start("phone-undo");
    mac.share(A, 128);
    // Mac already has an edit before the phone starts.
    mac.store().apply_local_edit(A, &[(Field::Exposure, json!(0.5))]).unwrap();

    let mut phone = Phone::new("phone-undo-client");
    pair(&mac, &mut phone);
    phone.sync(&mac).unwrap();

    // Baseline is Mac's 0.5 EV; nothing to undo yet.
    let h = phone.store.history_state(A).unwrap();
    assert!(!h.can_undo && !h.can_redo);

    phone.edit(A, |p| p.exposure = 1.25);
    phone.edit(A, |p| p.contrast = 30.0);
    let h = phone.store.history_state(A).unwrap();
    assert_eq!((h.can_undo, h.can_redo, h.cursor, h.len), (true, false, 2, 2));

    // Undo one step -> back to exposure=1.25, contrast=0.
    let p = phone.store.undo(A).unwrap().unwrap();
    assert_eq!((p.exposure, p.contrast), (1.25, 0.0));
    let h = phone.store.history_state(A).unwrap();
    assert_eq!((h.can_undo, h.can_redo, h.cursor, h.len), (true, true, 1, 2));

    // Survive app kill / reopen.
    let mut phone = phone.reopen();
    let h = phone.store.history_state(A).unwrap();
    assert_eq!((h.can_undo, h.can_redo, h.cursor, h.len), (true, true, 1, 2));

    // Undo to baseline -> back to Mac's 0.5 EV.
    let p = phone.store.undo(A).unwrap().unwrap();
    assert_eq!((p.exposure, p.contrast), (0.5, 0.0));
    assert_eq!(phone.store.undo(A).unwrap(), None);

    // Redo twice -> back to exposure=1.25, contrast=30.0.
    let p = phone.store.redo(A).unwrap().unwrap();
    assert_eq!((p.exposure, p.contrast), (1.25, 0.0));
    let p = phone.store.redo(A).unwrap().unwrap();
    assert_eq!((p.exposure, p.contrast), (1.25, 30.0));
    assert_eq!(phone.store.redo(A).unwrap(), None);

    // Sync sends the current state cleanly to the Mac.
    phone.sync(&mac).unwrap();
    let (mac_p, _) = mac.store().edit_state(A).unwrap();
    assert_eq!((mac_p.exposure, mac_p.contrast), (1.25, 30.0));

    // Undo after sync queues a new op and updates the Mac.
    let p = phone.store.undo(A).unwrap().unwrap();
    assert_eq!((p.exposure, p.contrast), (1.25, 0.0));
    phone.sync(&mac).unwrap();
    let (mac_p, _) = mac.store().edit_state(A).unwrap();
    assert_eq!((mac_p.exposure, mac_p.contrast), (1.25, 0.0));
}
