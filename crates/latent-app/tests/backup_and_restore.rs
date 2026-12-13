//! Integration tests for P2-11: consistent catalog + edit-store backups, verification,
//! bit-rot detection, crash recovery (corrupt live DB + stale WAL/SHM + crashed staging),
//! automatic backup policy & retention pruning, and full restore.

mod common;

use std::fs;
use std::path::Path;

use latent_app::{
    cleanup_incomplete_backups, list_backups, prune_auto_backups, restore_backup, verify_backup,
    BackupPolicy, BackupTrigger, EditParams, ImportOptions, Library, RenderRequest, SortOrder,
};
use latent_catalog::PhotoFilter;
use latent_dng_fixture::{Cfa, FixtureSpec, Pattern};

fn write_dng(dir: &Path, name: &str, level: u16) {
    fs::create_dir_all(dir).unwrap();
    let spec = FixtureSpec {
        width: 32,
        height: 24,
        cfa: Cfa::Grbg,
        pattern: Pattern::NeutralRamp {
            bands: 4,
            max: level,
        },
        white_level: 16383,
        ..Default::default()
    };
    latent_dng_fixture::write_dng(&dir.join(name), &spec).unwrap();
}

#[test]
fn backup_and_restore_round_trips_catalog_metadata_and_edit_history_without_caches() {
    let dir = common::TempDir::new("backup-roundtrip");
    let catalog_path = dir.join("test.latent");
    let asset_dir = dir.join("assets");
    let edit_store_path = dir.join("sync/sync.sqlite");
    let photos_dir = dir.photos();
    write_dng(&photos_dir, "a.dng", 7000);
    write_dng(&photos_dir, "b.dng", 11000);

    let (id_a, backup_dir) = {
        let mut lib =
            Library::open_with_edit_store(&catalog_path, &asset_dir, None, &edit_store_path)
                .unwrap();
        let imp = lib
            .import_folder(&photos_dir, &ImportOptions::default())
            .unwrap();
        assert_eq!(imp.imported.len(), 2);

        let ordered = lib.photos(SortOrder::FileNameAsc).unwrap();
        let id_a = ordered[0].photo_id;
        lib.set_rating(&id_a, 5).unwrap();
        lib.set_color_label(&id_a, 2).unwrap();
        lib.set_pick_flag(&id_a, 1).unwrap();
        lib.add_keyword(&id_a, "portfolio").unwrap();
        lib.create_collection(
            "Five Stars",
            &PhotoFilter {
                min_rating: Some(5),
                ..Default::default()
            },
            SortOrder::FileNameAsc,
        )
        .unwrap();

        // Commit two edits and undo one so both edit state and undo/redo cursor are tested.
        lib.set_edit(
            &id_a,
            &EditParams {
                exposure: 1.5,
                contrast: 20.0,
                ..Default::default()
            },
        )
        .unwrap();
        lib.set_edit(
            &id_a,
            &EditParams {
                exposure: -0.75,
                contrast: 20.0,
                ..Default::default()
            },
        )
        .unwrap();
        lib.undo(&id_a).unwrap();
        assert_eq!(lib.edit(&id_a).unwrap().exposure, 1.5);
        assert!(lib.edit_position(&id_a).unwrap().can_redo());

        // Create a manual backup.
        let rec = lib.create_backup(None, BackupTrigger::Manual).unwrap();
        assert!(rec.manifest.disposable_caches_excluded);
        assert_eq!(rec.manifest.photo_count, 2);
        assert!(rec.path.join("manifest.json").is_file());
        assert!(rec.path.join("catalog.latent").is_file());
        assert!(rec.path.join("sync.sqlite").is_file());
        // No WAL/SHM sidecars or preview files inside backup.
        assert!(!rec.path.join("catalog.latent-wal").exists());
        assert!(!rec.path.join("sync.sqlite-wal").exists());

        let ver = verify_backup(&rec.path).unwrap();
        assert!(ver.is_healthy(), "{}", ver.summary());

        // Now mutate both catalog and edit store AFTER the backup.
        lib.set_rating(&id_a, 1).unwrap();
        lib.remove_keyword(&id_a, "portfolio").unwrap();
        lib.reset_edit(&id_a).unwrap();
        write_dng(&photos_dir, "c.dng", 14000);
        lib.import_folder(&photos_dir, &ImportOptions::default())
            .unwrap();
        assert_eq!(lib.photo_count().unwrap(), 3);
        assert_eq!(lib.edit(&id_a).unwrap().exposure, 0.0);

        (id_a, rec.path)
    };

    // Restore from the earlier backup while library is closed.
    let report = restore_backup(&backup_dir, &catalog_path, &edit_store_path, &asset_dir).unwrap();
    assert!(report.restored_health.is_healthy());
    assert!(
        report.pre_restore_backup.is_some(),
        "restore must preserve the prior live state in a pre-restore backup"
    );

    // Re-open and confirm exact state from the backup was restored!
    let lib =
        Library::open_with_edit_store(&catalog_path, &asset_dir, None, &edit_store_path).unwrap();
    assert!(lib.check_health().unwrap().is_healthy());
    assert_eq!(lib.photo_count().unwrap(), 2);
    let rec_a = lib.catalog().photo(&id_a).unwrap().unwrap();
    assert_eq!(rec_a.rating, 5);
    assert_eq!(rec_a.color_label, 2);
    assert_eq!(rec_a.pick_flag, 1);
    assert_eq!(lib.keywords(&id_a).unwrap(), vec!["portfolio".to_string()]);
    assert_eq!(lib.collections().unwrap().len(), 1);
    assert_eq!(lib.edit(&id_a).unwrap().exposure, 1.5);
    assert_eq!(lib.edit(&id_a).unwrap().contrast, 20.0);
    let pos = lib.edit_position(&id_a).unwrap();
    assert!(pos.can_undo());
    assert!(pos.can_redo());
    // And the restored photo still decodes cleanly from its untouched original!
    lib.render(&id_a, &RenderRequest::preview()).unwrap();
}

#[test]
fn tampered_backup_is_detected_and_refused_without_touching_live_catalog() {
    let dir = common::TempDir::new("backup-tamper");
    let catalog_path = dir.join("test.latent");
    let asset_dir = dir.join("assets");
    let edit_store_path = dir.join("sync/sync.sqlite");
    let photos_dir = dir.photos();
    write_dng(&photos_dir, "a.dng", 8000);

    let backup_dir = {
        let mut lib =
            Library::open_with_edit_store(&catalog_path, &asset_dir, None, &edit_store_path)
                .unwrap();
        lib.import_folder(&photos_dir, &ImportOptions::default())
            .unwrap();
        let rec = lib.create_backup(None, BackupTrigger::Manual).unwrap();
        // Add a second photo live so we can prove live catalog is untouched on refusal.
        write_dng(&photos_dir, "b.dng", 12000);
        lib.import_folder(&photos_dir, &ImportOptions::default())
            .unwrap();
        rec.path
    };

    // Flip a byte inside the backed-up catalog snapshot (simulating bit-rot).
    let cat_snap = backup_dir.join("catalog.latent");
    let mut bytes = fs::read(&cat_snap).unwrap();
    let mid = bytes.len() / 2;
    bytes[mid] ^= 0xFF;
    fs::write(&cat_snap, &bytes).unwrap();

    let ver = verify_backup(&backup_dir).unwrap();
    assert!(!ver.is_healthy());
    assert!(
        ver.issues.iter().any(|i| i.contains("BLAKE3")),
        "expected BLAKE3 mismatch, got: {:?}",
        ver.issues
    );

    // Restore must refuse cleanly.
    let err = restore_backup(&backup_dir, &catalog_path, &edit_store_path, &asset_dir).unwrap_err();
    assert!(err.to_string().contains("unhealthy"), "{err}");

    // Live catalog must be completely intact with both photos.
    let lib =
        Library::open_with_edit_store(&catalog_path, &asset_dir, None, &edit_store_path).unwrap();
    assert_eq!(lib.photo_count().unwrap(), 2);
}

#[test]
fn crash_recovery_restores_over_corrupted_live_db_and_stale_wal_files() {
    let dir = common::TempDir::new("crash-recovery");
    let catalog_path = dir.join("test.latent");
    let asset_dir = dir.join("assets");
    let edit_store_path = dir.join("sync/sync.sqlite");
    let photos_dir = dir.photos();
    write_dng(&photos_dir, "a.dng", 9000);

    let (id_a, backup_dir) = {
        let mut lib =
            Library::open_with_edit_store(&catalog_path, &asset_dir, None, &edit_store_path)
                .unwrap();
        let imp = lib
            .import_folder(&photos_dir, &ImportOptions::default())
            .unwrap();
        let id = imp.imported[0].photo_id;
        lib.set_edit(
            &id,
            &EditParams {
                exposure: 0.75,
                ..Default::default()
            },
        )
        .unwrap();
        let rec = lib.create_backup(None, BackupTrigger::Manual).unwrap();
        (id, rec.path)
    };

    // Simulate severe corruption of both live databases.
    fs::write(&catalog_path, b"corrupted-by-power-loss-not-sqlite").unwrap();
    fs::write(&edit_store_path, b"corrupted-edit-store").unwrap();

    // Opening the corrupted catalog fails as expected.
    assert!(
        Library::open_with_edit_store(&catalog_path, &asset_dir, None, &edit_store_path).is_err()
    );

    // Plant leftover stale WAL/SHM sidecars right before restore (as left after an abrupt
    // crash) and verify restore_backup clears them before swapping in the restored DB.
    let wal_path = dir.join("test.latent-wal");
    let shm_path = dir.join("test.latent-shm");
    fs::write(&wal_path, b"stale-wal-garbage").unwrap();
    fs::write(&shm_path, b"stale-shm-garbage").unwrap();

    // Restore must recover cleanly, clear stale WAL/SHM, and preserve the corrupt files.
    let report = restore_backup(&backup_dir, &catalog_path, &edit_store_path, &asset_dir).unwrap();
    assert!(report.restored_health.is_healthy());
    assert!(report.cleared_wal_files >= 2);
    assert!(!wal_path.exists());
    assert!(!shm_path.exists());
    let preserved = report
        .pre_restore_backup
        .expect("corrupt live files should be preserved before overwriting");
    assert!(preserved.join("catalog.latent").is_file());

    let lib =
        Library::open_with_edit_store(&catalog_path, &asset_dir, None, &edit_store_path).unwrap();
    assert!(lib.check_health().unwrap().is_healthy());
    assert_eq!(lib.photo_count().unwrap(), 1);
    assert_eq!(lib.edit(&id_a).unwrap().exposure, 0.75);
}

#[test]
fn auto_backup_policy_cleans_crashed_staging_and_prunes_oldest_auto_backups() {
    let dir = common::TempDir::new("auto-backup-policy");
    let catalog_path = dir.join("test.latent");
    let asset_dir = dir.join("assets");
    let edit_store_path = dir.join("sync/sync.sqlite");
    let photos_dir = dir.photos();
    write_dng(&photos_dir, "a.dng", 8000);

    let mut lib =
        Library::open_with_edit_store(&catalog_path, &asset_dir, None, &edit_store_path).unwrap();

    // Empty catalog does not create automatic backups.
    assert!(lib.maybe_run_auto_backup().unwrap().is_none());

    lib.import_folder(&photos_dir, &ImportOptions::default())
        .unwrap();

    // Plant a simulated crashed staging directory.
    let backup_root = lib.backup_dir().unwrap();
    let crashed_tmp = backup_root.join(".latent-backup-tmp-99999-1");
    fs::create_dir_all(&crashed_tmp).unwrap();
    fs::write(crashed_tmp.join("partial.latent"), b"incomplete").unwrap();

    // list_backups must ignore crashed staging directories.
    assert!(list_backups(&backup_root).unwrap().is_empty());

    // Policy round-trip.
    let policy = BackupPolicy {
        auto_backup_enabled: true,
        interval_hours: 12,
        retention_count: 2,
        custom_dir: None,
    };
    lib.set_backup_policy(&policy).unwrap();
    assert_eq!(lib.backup_policy().unwrap(), policy);

    // First auto backup runs, cleans crashed staging, and creates 1 auto backup.
    let first = lib.maybe_run_auto_backup().unwrap();
    assert!(first.is_some());
    assert!(!crashed_tmp.exists(), "crashed staging dir should be cleaned up");

    // Immediate second call respects interval and returns None.
    assert!(lib.maybe_run_auto_backup().unwrap().is_none());

    // Create 1 manual backup and 3 more auto backups, then prune auto backups to keep 2.
    let manual = lib.create_backup(None, BackupTrigger::Manual).unwrap();
    let _a2 = lib.create_backup(None, BackupTrigger::Auto).unwrap();
    let _a3 = lib.create_backup(None, BackupTrigger::Auto).unwrap();
    let _a4 = lib.create_backup(None, BackupTrigger::Auto).unwrap();

    let removed = prune_auto_backups(&backup_root, 2).unwrap();
    assert_eq!(removed.len(), 2, "4 auto backups pruned to 2 should remove 2");
    assert!(
        manual.path.is_dir(),
        "manual backups must never be pruned by auto retention"
    );
    let remaining = list_backups(&backup_root).unwrap();
    assert_eq!(remaining.len(), 3, "2 auto + 1 manual remaining");
    assert_eq!(cleanup_incomplete_backups(&backup_root).unwrap(), 0);
}
