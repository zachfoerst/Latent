//! P3-5: share / unshare / pairing / conflict administration through `Library`.

mod common;

use common::{neutral_ramp_spec, write_fixture, TestLibrary};
use latent_app::Field;
use latent_core::PhotoId;
use latent_edit::EditParams;
use latent_sync::protocol::Op;
use latent_sync::server_store::ServerStore;

fn import_one(t: &mut TestLibrary, name: &str) -> PhotoId {
    write_fixture(&t.photos(), name, neutral_ramp_spec());
    t.import();
    t.library
        .photos(latent_app::SortOrder::ImportOrderAsc)
        .unwrap()
        .into_iter()
        .find(|p| p.file_name == name)
        .unwrap()
        .photo_id
}

#[test]
fn share_unshare_and_fingerprint_round_trip() {
    let mut t = TestLibrary::new("sync-share");
    let id = import_one(&mut t, "a.dng");
    assert!(!t.library.is_shared(&id).unwrap());

    let report = t.library.share_photo(&id, 512).unwrap();
    assert_eq!(report.asset_id, id.to_hex());
    assert!(report.preview.0 > 0 && report.preview.1 > 0);
    assert!(report.bytes > 0);
    assert!(t.library.is_shared(&id).unwrap());

    let assets = t.library.shared_assets().unwrap();
    assert_eq!(assets.len(), 1);
    assert!(assets[0].shared);
    assert_eq!(assets[0].file_name, "a.dng");

    let fp = t.library.sync_fingerprint().unwrap();
    assert!(fp.contains('-'), "{fp}");

    t.library.unshare_photo(&id).unwrap();
    assert!(!t.library.is_shared(&id).unwrap());
    let after = t.library.shared_assets().unwrap();
    assert_eq!(after.len(), 1);
    assert!(!after[0].shared);
}

#[test]
fn mac_can_resolve_a_same_field_conflict() {
    let mut t = TestLibrary::new("sync-conflict");
    let id = import_one(&mut t, "b.dng");
    t.library.share_photo(&id, 256).unwrap();

    // Mac sets exposure.
    let mac = EditParams {
        exposure: 0.5,
        ..EditParams::default()
    };
    t.library.set_edit(&id, &mac).unwrap();

    // Phone pushes a conflicting exposure against an older base.
    let mut store = ServerStore::open(t.library.edit_store_path()).unwrap();
    let op = Op {
        asset_id: id.to_hex(),
        op_id: latent_sync::client::random_id(),
        base_revision: 0,
        changes: [(Field::Exposure.name().into(), serde_json::json!(1.25))]
            .into_iter()
            .collect(),
        resolves: vec![],
        device_time_unix: 0,
    };
    let result = store.apply_op("test-phone", &op).unwrap();
    assert!(
        result.status == "conflict" || result.status == "partial",
        "{}",
        result.status
    );

    let open = t.library.sync_conflicts(true).unwrap();
    assert!(!open.is_empty(), "expected an open conflict");
    let conflict_id = open[0].conflict_id;
    assert_eq!(open[0].field, "exposure");

    t.library.resolve_conflict(conflict_id, true).unwrap();
    assert!(t.library.sync_conflicts(true).unwrap().is_empty());
    let state = t.library.edit(&id).unwrap();
    assert!((state.exposure - 1.25).abs() < 1e-6, "{:?}", state.exposure);
}

#[test]
fn deny_pairing_clears_pending_request() {
    let t = TestLibrary::new("sync-deny");
    let store = ServerStore::open(t.library.edit_store_path()).unwrap();
    let id = store
        .create_pairing_request(
            &"aa".repeat(32),
            "device-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "Test Phone",
            "123456",
        )
        .unwrap();
    drop(store);

    let pending = t.library.pending_pairings().unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, id);

    let mut t = t;
    t.library.deny_pairing(id).unwrap();
    assert!(t.library.pending_pairings().unwrap().is_empty());
}
