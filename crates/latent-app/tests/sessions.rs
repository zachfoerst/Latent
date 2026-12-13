//! Capture One–style Session: create, import into Capture, move to Selects.

mod common;

use common::{neutral_ramp_spec, write_fixture, TempDir};
use latent_app::{ImportOptions, Library, SessionFolder};

#[test]
fn session_import_and_move_between_folders() {
    let dir = TempDir::new("session");
    let root = dir.join("Sessions");
    let mut lib = Library::create_and_open_session(&root, "Shoot", None).expect("create session");
    assert_eq!(lib.session_name(), Some("Shoot"));
    assert!(lib.session_id().is_some());

    let src = dir.join("card");
    std::fs::create_dir_all(&src).unwrap();
    write_fixture(&src, "img.dng", neutral_ramp_spec());

    let report = lib
        .import_into_capture(&src, &ImportOptions::default())
        .expect("import into Capture");
    assert_eq!(report.imported.len(), 1);

    let capture = lib
        .photos_in_folder(SessionFolder::Capture, latent_app::SortOrder::FileNameAsc)
        .unwrap();
    assert_eq!(capture.len(), 1);
    assert!(capture[0].path.ends_with("Capture/img.dng") || capture[0].path.to_string_lossy().contains("/Capture/"));

    let id = capture[0].photo_id;
    lib.move_to_folder(&id, SessionFolder::Selects).unwrap();

    assert!(lib
        .photos_in_folder(SessionFolder::Capture, latent_app::SortOrder::FileNameAsc)
        .unwrap()
        .is_empty());
    let selects = lib
        .photos_in_folder(SessionFolder::Selects, latent_app::SortOrder::FileNameAsc)
        .unwrap();
    assert_eq!(selects.len(), 1);
    assert!(selects[0]
        .path
        .to_string_lossy()
        .contains("/Selects/"));
    assert!(selects[0].path.exists());
}

#[test]
fn list_sessions_finds_created() {
    let dir = TempDir::new("session-list");
    let root = dir.join("Sessions");
    Library::create_and_open_session(&root, "A", None).unwrap();
    Library::create_and_open_session(&root, "B", None).unwrap();
    let listed = latent_app::list_sessions(&root).unwrap();
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].name, "A");
    assert_eq!(listed[1].name, "B");
}
