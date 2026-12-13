//! Integration tests for P2-8: import modes beyond add-in-place, folder organisation,
//! rename templates, sidecar preservation, collision/duplicate detection, live preview,
//! and post-import batch renaming.

mod common;

use std::fs;
use std::path::{Path, PathBuf};

use latent_app::{
    BatchRenameRequest, CollisionPolicy, EditParams, FolderOrganization, ImportMode,
    ImportOptions, PlannedImportAction, PlannedRenameAction, RenameContext, RenameTemplate,
    RenderRequest, SortOrder, TemplateItem,
};
use latent_core::hash_file;
use latent_dng_fixture::{Cfa, FixtureSpec, Pattern};

fn write_dng(dir: &Path, name: &str, max_level: u16, camera: &str) -> PathBuf {
    fs::create_dir_all(dir).unwrap();
    let path = dir.join(name);
    let spec = FixtureSpec {
        width: 32,
        height: 24,
        cfa: Cfa::Grbg,
        pattern: Pattern::NeutralRamp {
            bands: 4,
            max: max_level,
        },
        white_level: 16383,
        camera_model: camera.to_string(),
        ..Default::default()
    };
    latent_dng_fixture::write_dng(&path, &spec).unwrap();
    path
}

#[test]
fn rename_template_parses_renders_and_rejects_invalid_tokens() {
    let tpl = RenameTemplate::parse(
        "{date_iso}_{client}_{project}_{session}_{model}_{orig}_{custom}_{seq:3}",
    )
    .unwrap();
    let item = TemplateItem {
        file_name: "P1022703.RW2",
        captured_at_unix: Some(1_700_000_000), // 2023-11-14 22:13:20 UTC
        file_mtime_unix: None,
        make: "Panasonic",
        model: "DC-S1RM2",
    };
    let ctx = RenameContext {
        custom_text: "hero".into(),
        client: "Acme".into(),
        project: "Autumn".into(),
        session: "StudioA".into(),
        sequence_start: 7,
        sequence_padding: 4,
    };
    let out = tpl.render_filename(&item, &ctx, 2);
    assert_eq!(
        out,
        "2023-11-14_Acme_Autumn_StudioA_DC-S1RM2_P1022703_hero_009.RW2",
        "extension must be preserved verbatim and seq:3 must override default padding"
    );

    // Unknown token and syntax errors are rejected cleanly.
    assert!(RenameTemplate::parse("{unknown}").is_err());
    assert!(RenameTemplate::parse("{orig").is_err());
    assert!(RenameTemplate::parse("orig}").is_err());
    assert!(RenameTemplate::parse("{seq:99}").is_err());
    assert!(RenameTemplate::parse("").is_err());

    // Custom folder templates must reject path traversal.
    let bad_dir = RenameTemplate::parse("../escape/{project}").unwrap();
    assert!(bad_dir.render_relative_dir(&item, &ctx, 0).is_err());
    let abs_dir = RenameTemplate::parse("/etc/{project}").unwrap();
    assert!(abs_dir.render_relative_dir(&item, &ctx, 0).is_err());
    let good_dir = RenameTemplate::parse("{client}/{year}/{project}").unwrap();
    assert_eq!(
        good_dir.render_relative_dir(&item, &ctx, 0).unwrap(),
        PathBuf::from("Acme/2023/Autumn")
    );
}

#[test]
fn copy_mode_copies_raws_and_sidecars_with_rename_and_leaves_originals_untouched() {
    let mut env = common::TestLibrary::new("copy-mode");
    let src_dir = env.dir.join("card");
    let dst_dir = env.dir.join("nas");

    let raw_a = write_dng(&src_dir, "IMG_0001.dng", 8000, "Lumix S9");
    let raw_b = write_dng(&src_dir, "IMG_0002.dng", 12000, "Lumix S9");
    let xmp_a = src_dir.join("IMG_0001.xmp");
    let full_xmp_a = src_dir.join("IMG_0001.dng.XMP");
    let dop_b = src_dir.join("IMG_0002.dop");
    fs::write(&xmp_a, b"<x:xmpmeta>sidecar-a</x:xmpmeta>").unwrap();
    fs::write(&full_xmp_a, b"<x:xmpmeta>sidecar-a-full</x:xmpmeta>").unwrap();
    fs::write(&dop_b, b"dxo-sidecar-b").unwrap();

    let hash_a = hash_file(&raw_a).unwrap();
    let hash_b = hash_file(&raw_b).unwrap();

    let opts = ImportOptions {
        mode: ImportMode::Copy,
        destination: Some(dst_dir.clone()),
        folder_organization: FolderOrganization::ByProject,
        rename_template: Some("{project}_{seq:3}".into()),
        rename_context: RenameContext {
            project: "Lookbook".into(),
            sequence_start: 10,
            ..Default::default()
        },
        ..Default::default()
    };

    // Live preview before importing touches nothing on disk.
    let preview = env.library.preview_import(&src_dir, &opts).unwrap();
    assert_eq!(preview.ready_count, 2);
    assert_eq!(preview.sidecar_count, 3);
    assert_eq!(preview.collision_count, 0);
    assert!(!dst_dir.exists(), "preview must not create destination directories");

    // Execute copy import.
    let report = env.library.import_folder(&src_dir, &opts).unwrap();
    assert_eq!(report.mode, ImportMode::Copy);
    assert_eq!(report.imported.len(), 2, "{}", report.summary());
    assert_eq!(report.sidecars_transferred, 3);
    assert_eq!(report.sources_deleted, 0);
    assert!(report.collisions.is_empty());
    assert!(report.failures.is_empty());

    // Sources still exist and are untouched.
    assert!(raw_a.is_file());
    assert!(raw_b.is_file());
    assert!(xmp_a.is_file());
    assert!(full_xmp_a.is_file());
    assert!(dop_b.is_file());

    // Destination RAWs and sidecars exist with renamed stems and matching bytes.
    let dest_a = dst_dir.join("Lookbook/Lookbook_010.dng");
    let dest_b = dst_dir.join("Lookbook/Lookbook_011.dng");
    assert_eq!(hash_file(&dest_a).unwrap(), hash_a);
    assert_eq!(hash_file(&dest_b).unwrap(), hash_b);
    assert_eq!(
        fs::read(dst_dir.join("Lookbook/Lookbook_010.xmp")).unwrap(),
        b"<x:xmpmeta>sidecar-a</x:xmpmeta>"
    );
    assert_eq!(
        fs::read(dst_dir.join("Lookbook/Lookbook_010.dng.XMP")).unwrap(),
        b"<x:xmpmeta>sidecar-a-full</x:xmpmeta>"
    );
    assert_eq!(
        fs::read(dst_dir.join("Lookbook/Lookbook_011.dop")).unwrap(),
        b"dxo-sidecar-b"
    );

    // Catalog points at destination and records Copy mode.
    let rec = env.library.catalog().photo(&report.imported[0].photo_id).unwrap().unwrap();
    assert_eq!(rec.import_mode, ImportMode::Copy);
    assert_eq!(rec.file_path, dest_a);
    assert_eq!(rec.file_name, "Lookbook_010.dng");

    // Re-importing the same card detects duplicates BEFORE copying anything again.
    let second_preview = env.library.preview_import(&src_dir, &opts).unwrap();
    assert_eq!(second_preview.ready_count, 0);
    assert_eq!(second_preview.duplicate_count, 2);
    let second = env.library.import_folder(&src_dir, &opts).unwrap();
    assert_eq!(second.imported.len(), 0);
    assert_eq!(second.duplicates.len(), 2);
}

#[test]
fn move_mode_requires_explicit_consent_and_verifies_before_deleting_source() {
    let mut env = common::TestLibrary::new("move-mode");
    let src_dir = env.dir.join("card");
    let dst_dir = env.dir.join("archive");

    let raw = write_dng(&src_dir, "SHOT_01.dng", 9000, "GR IV");
    let xmp = src_dir.join("SHOT_01.xmp");
    fs::write(&xmp, b"xmp-move-data").unwrap();
    let expected_hash = hash_file(&raw).unwrap();

    // Without allow_delete_source, Move must be refused before touching anything.
    let mut opts = ImportOptions {
        mode: ImportMode::Move,
        destination: Some(dst_dir.clone()),
        rename_template: Some("moved_{orig}".into()),
        allow_delete_source: false,
        ..Default::default()
    };
    let preview = env.library.preview_import(&src_dir, &opts).unwrap();
    assert!(preview.requires_move_consent);
    let err = env.library.import_folder(&src_dir, &opts).unwrap_err();
    assert!(err.to_string().contains("consent"), "unexpected error: {err}");
    assert!(raw.is_file(), "source must not be touched when consent is missing");
    assert!(!dst_dir.exists());

    // With explicit consent, Move copies + verifies RAW and sidecar, catalogs, then deletes source.
    opts.allow_delete_source = true;
    let report = env.library.import_folder(&src_dir, &opts).unwrap();
    assert_eq!(report.mode, ImportMode::Move);
    assert_eq!(report.imported.len(), 1, "{}", report.summary());
    assert_eq!(report.sources_deleted, 1);
    assert_eq!(report.sidecars_transferred, 1);
    assert!(!raw.exists(), "verified source RAW should be removed after Move");
    assert!(!xmp.exists(), "verified source sidecar should be removed after Move");

    let moved_raw = dst_dir.join("moved_SHOT_01.dng");
    let moved_xmp = dst_dir.join("moved_SHOT_01.xmp");
    assert_eq!(hash_file(&moved_raw).unwrap(), expected_hash);
    assert_eq!(fs::read(&moved_xmp).unwrap(), b"xmp-move-data");

    let rec = env.library.catalog().photo(&report.imported[0].photo_id).unwrap().unwrap();
    assert_eq!(rec.import_mode, ImportMode::Move);
    assert_eq!(rec.file_path, moved_raw);

    // Duplicates in Move mode must NEVER delete their source file.
    let dup_dir = env.dir.join("card-dup");
    let dup_raw = write_dng(&dup_dir, "DUP_COPY.dng", 9000, "GR IV");
    let dup_report = env.library.import_folder(&dup_dir, &opts).unwrap();
    assert_eq!(dup_report.imported.len(), 0);
    assert_eq!(dup_report.duplicates.len(), 1);
    assert_eq!(dup_report.sources_deleted, 0);
    assert!(
        dup_raw.is_file(),
        "a duplicate source must never be deleted by Move mode"
    );
}

#[test]
fn managed_mode_organises_by_custom_template_and_preserves_sources() {
    let mut env = common::TestLibrary::new("managed-mode");
    let src_dir = env.dir.join("incoming");
    let managed_root = env.dir.join("ManagedOriginals");

    let raw = write_dng(&src_dir, "A001.dng", 7000, "Canon V1");

    let opts = ImportOptions {
        mode: ImportMode::Managed,
        destination: Some(managed_root.clone()),
        folder_organization: FolderOrganization::Custom("{client}/{project}/{camera}".into()),
        rename_template: Some("{session}_{seq:4}".into()),
        rename_context: RenameContext {
            client: "Studio".into(),
            project: "Editorial".into(),
            session: "Roll1".into(),
            sequence_start: 1,
            sequence_padding: 4,
            ..Default::default()
        },
        ..Default::default()
    };

    let report = env.library.import_folder(&src_dir, &opts).unwrap();
    assert_eq!(report.mode, ImportMode::Managed);
    assert_eq!(report.imported.len(), 1);
    let expected = managed_root.join("Studio/Editorial/Canon V1/Roll1_0001.dng");
    assert_eq!(report.imported[0].path, expected);
    assert!(expected.is_file());
    assert!(raw.is_file(), "managed mode copies and leaves source intact");
    let rec = env.library.catalog().photo(&report.imported[0].photo_id).unwrap().unwrap();
    assert_eq!(rec.import_mode, ImportMode::Managed);
}

#[test]
fn collisions_are_detected_and_never_silently_overwritten() {
    let mut env = common::TestLibrary::new("collisions");
    let src_dir = env.dir.join("src");
    let dst_dir = env.dir.join("dst");
    fs::create_dir_all(&dst_dir).unwrap();

    write_dng(&src_dir, "a.dng", 6000, "Cam");
    write_dng(&src_dir, "b.dng", 9000, "Cam");
    // Pre-existing file at destination that must NEVER be overwritten.
    let existing = dst_dir.join("same.dng");
    fs::write(&existing, b"precious existing bytes").unwrap();

    // Policy::Fail blocks both files when template maps them to `same.dng`.
    let fail_opts = ImportOptions {
        mode: ImportMode::Copy,
        destination: Some(dst_dir.clone()),
        rename_template: Some("same".into()),
        collision_policy: CollisionPolicy::Fail,
        ..Default::default()
    };
    let preview = env.library.preview_import(&src_dir, &fail_opts).unwrap();
    assert_eq!(preview.collision_count, 2);
    assert!(preview
        .items
        .iter()
        .all(|i| matches!(i.action, PlannedImportAction::Collision { .. })));

    let report = env.library.import_folder(&src_dir, &fail_opts).unwrap();
    assert_eq!(report.imported.len(), 0);
    assert_eq!(report.collisions.len(), 2);
    assert_eq!(
        fs::read(&existing).unwrap(),
        b"precious existing bytes",
        "existing file must never be overwritten"
    );

    // Policy::AutoSuffix safely disambiguates to same_1.dng and same_2.dng.
    let suffix_opts = ImportOptions {
        collision_policy: CollisionPolicy::AutoSuffix,
        ..fail_opts
    };
    let report2 = env.library.import_folder(&src_dir, &suffix_opts).unwrap();
    assert_eq!(report2.imported.len(), 2, "{}", report2.summary());
    assert_eq!(report2.collisions.len(), 0);
    assert_eq!(fs::read(&existing).unwrap(), b"precious existing bytes");
    assert!(dst_dir.join("same_1.dng").is_file());
    assert!(dst_dir.join("same_2.dng").is_file());
}

#[test]
fn batch_rename_updates_disk_sidecars_and_catalog_while_preserving_edits_and_handling_shifts() {
    let mut env = common::TestLibrary::new("batch-rename");
    let photos = env.dir.photos();

    let f1 = write_dng(&photos, "shoot_001.dng", 5000, "Lumix S1RII");
    let f2 = write_dng(&photos, "shoot_002.dng", 9000, "Lumix S1RII");
    let f3 = write_dng(&photos, "shoot_003.dng", 13000, "Lumix S1RII");
    fs::write(photos.join("shoot_001.xmp"), b"xmp-1").unwrap();
    fs::write(photos.join("shoot_002.xmp"), b"xmp-2").unwrap();

    let imp = env
        .library
        .import_folder(&photos, &ImportOptions::default())
        .unwrap();
    assert_eq!(imp.imported.len(), 3);

    // Store an edit and a star rating on photo 1 to verify identity preservation across rename.
    let ordered = env.library.photos(SortOrder::FileNameAsc).unwrap();
    let ids: Vec<_> = ordered.iter().map(|p| p.photo_id).collect();
    let edited = EditParams {
        exposure: 1.25,
        ..Default::default()
    };
    env.library.set_edit(&ids[0], &edited).unwrap();
    env.library.set_rating(&ids[0], 5).unwrap();

    // Shift sequence numbers: shoot_001 -> shoot_002, shoot_002 -> shoot_003, shoot_003 -> shoot_004!
    // This overlaps the existing filenames and tests two-phase rename + transactional DB update.
    let shift_req = BatchRenameRequest {
        template: "shoot_{seq:3}".into(),
        context: RenameContext {
            sequence_start: 2,
            sequence_padding: 3,
            ..Default::default()
        },
        collision_policy: CollisionPolicy::Fail,
    };

    let preview = env.library.preview_batch_rename(&ids, &shift_req).unwrap();
    assert_eq!(preview.rename_count, 3, "{}", preview.summary());
    assert_eq!(preview.collision_count, 0);
    assert_eq!(preview.sidecar_count, 2);
    assert!(preview
        .items
        .iter()
        .all(|i| i.action == PlannedRenameAction::Rename));

    let result = env.library.batch_rename(&ids, &shift_req).unwrap();
    assert_eq!(result.renamed.len(), 3, "{}", result.summary());
    assert_eq!(result.sidecars_renamed, 2);
    assert!(result.failures.is_empty());

    assert!(!f1.exists());
    assert!(f2.is_file());
    assert!(f3.is_file());
    assert!(photos.join("shoot_004.dng").is_file());
    assert_eq!(fs::read(photos.join("shoot_002.xmp")).unwrap(), b"xmp-1");
    assert_eq!(fs::read(photos.join("shoot_003.xmp")).unwrap(), b"xmp-2");

    // Verify catalog paths, photo_id stability, stored edits, rating, and renderability!
    let p0 = env.library.catalog().photo(&ids[0]).unwrap().unwrap();
    assert_eq!(p0.file_name, "shoot_002.dng");
    assert_eq!(p0.file_path, photos.join("shoot_002.dng"));
    assert_eq!(p0.rating, 5);
    assert_eq!(env.library.edit(&ids[0]).unwrap().exposure, 1.25);
    env.library
        .render(&ids[0], &RenderRequest::preview())
        .expect("renamed photo must still render through its stable photo_id");

    // Verify collision with an unrelated file on disk is blocked cleanly.
    let blocker = photos.join("blocked_001.dng");
    fs::write(&blocker, b"do not clobber").unwrap();
    let collide_req = BatchRenameRequest {
        template: "blocked_{seq:3}".into(),
        context: RenameContext {
            sequence_start: 1,
            sequence_padding: 3,
            ..Default::default()
        },
        collision_policy: CollisionPolicy::Fail,
    };
    let collide_res = env.library.batch_rename(&[ids[0]], &collide_req).unwrap();
    assert_eq!(collide_res.renamed.len(), 0);
    assert_eq!(collide_res.failures.len(), 1);
    assert_eq!(fs::read(&blocker).unwrap(), b"do not clobber");
    assert!(photos.join("shoot_002.dng").is_file());
}

#[test]
fn copy_preview_and_import_agree_on_explicit_duplicates() {
    let mut env = common::TestLibrary::new("copy-duplicates");
    let src = env.dir.join("card");
    let first = write_dng(&src, "first.dng", 8000, "Lumix S9");
    fs::copy(&first, src.join("second.dng")).unwrap();
    let mut opts = ImportOptions {
        mode: ImportMode::Copy,
        destination: Some(env.dir.join("destination")),
        ..Default::default()
    };
    assert_eq!(env.library.preview_import(&src, &opts).unwrap().ready_count, 1);
    opts.allow_duplicates = true;
    assert_eq!(env.library.preview_import(&src, &opts).unwrap().ready_count, 2);
    let report = env.library.import_folder(&src, &opts).unwrap();
    assert_eq!(report.imported.len(), 2, "{}", report.summary());
    assert_eq!(report.sources_deleted, 0);
}
