//! Sync management API used by the Qt Sync dialog (P3-5) and Keychain identity (P3-9).

mod common;

use common::{neutral_ramp_spec, write_fixture, TempDir, TestLibrary};
use latent_app::SortOrder;

#[test]
fn sync_identity_and_empty_lists() {
    let t = TestLibrary::new("sync-identity");
    let fp = t.library.sync_identity_fingerprint().unwrap();
    assert_eq!(fp.matches('-').count(), 3);
    assert!(t.library.sync_pending_pairings().unwrap().is_empty());
    assert!(t.library.sync_devices().unwrap().is_empty());
    assert!(t.library.sync_conflicts(true).unwrap().is_empty());
    assert!(t.library.sync_shared_assets().unwrap().is_empty());
}

#[test]
fn share_and_unshare_round_trip() {
    let mut t = TestLibrary::new("sync-share");
    let src = t.dir.join("card");
    std::fs::create_dir_all(&src).unwrap();
    write_fixture(&src, "img.dng", neutral_ramp_spec());
    t.library
        .import_folder(&src, &latent_app::ImportOptions::default())
        .unwrap();
    let photos = t.library.photos(SortOrder::ImportOrderAsc).unwrap();
    assert_eq!(photos.len(), 1);
    let id = photos[0].photo_id.to_hex();
    let report = t.library.share_photo(&id, 512).unwrap();
    assert_eq!(report.asset_id, id);
    assert!(report.bytes > 0);
    let shared = t.library.sync_shared_assets().unwrap();
    assert_eq!(shared.len(), 1);
    assert!(shared[0].shared);
    t.library.unshare_photo(&id).unwrap();
    let after = t.library.sync_shared_assets().unwrap();
    assert_eq!(after.len(), 1);
    assert!(!after[0].shared);
}

#[test]
fn identity_survives_reopen() {
    let dir = TempDir::new("sync-reopen");
    let catalog = dir.join("catalog.sqlite");
    let assets = dir.join("assets");
    std::fs::create_dir_all(&assets).unwrap();
    let lib = latent_app::Library::open(&catalog, &assets, None).unwrap();
    let fp1 = lib.sync_identity_fingerprint().unwrap();
    drop(lib);
    let lib2 = latent_app::Library::open(&catalog, &assets, None).unwrap();
    let fp2 = lib2.sync_identity_fingerprint().unwrap();
    assert_eq!(fp1, fp2);
}
