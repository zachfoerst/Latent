//! The guarantee the specification asks to be *tested*, not asserted: importing and
//! rendering a RAW file must leave the original byte-for-byte unchanged.
//!
//! Spec section 2, acceptance step 2: "Verify original bytes are unchanged." Spec section
//! 5: "Keep originals immutable." Spec section 7: import modes default to a safe
//! add-in-place that never rewrites the source.
//!
//! These tests drive the real pipeline against a real DNG file on a real filesystem, and
//! check the hash, size, modification time, permissions and the *contents of the
//! containing directory* before and after. The directory check matters as much as the file
//! check: a tool that leaves sidecars, lock files or `.tmp` droppings next to a
//! photographer's originals has modified their library even if it never touched the bytes.

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use common::{mid_grey_spec, neutral_ramp_spec, primary_patches_spec, write_fixture, TempDir};
use latent_app::{ImportOptions, Library, RenderRequest};
use latent_core::hash_file;

/// Everything about a file and its directory that a read-only pipeline must not change.
#[derive(Debug, PartialEq)]
struct FileState {
    hash: String,
    size: u64,
    mtime: std::time::SystemTime,
    mode: u32,
    directory_listing: Vec<String>,
}

fn snapshot(path: &Path) -> FileState {
    let meta = fs::metadata(path).expect("the original must still exist");
    let dir = path.parent().expect("fixture has a parent directory");
    let mut listing: Vec<String> = fs::read_dir(dir)
        .expect("can list the photo directory")
        .map(|e| {
            let e = e.expect("directory entry reads");
            format!(
                "{}:{}:{}",
                e.file_name().to_string_lossy(),
                e.metadata().map(|m| m.len()).unwrap_or(0),
                e.file_type().map(|t| t.is_dir()).unwrap_or(false)
            )
        })
        .collect();
    listing.sort();
    FileState {
        hash: hash_file(path).expect("can hash the original").as_hex().to_string(),
        size: meta.len(),
        mtime: meta.modified().expect("mtime available"),
        mode: meta.permissions().mode(),
        directory_listing: listing,
    }
}

/// Assert nothing at all changed, with a message that says what did.
fn assert_unchanged(before: &FileState, after: &FileState, what: &str) {
    assert_eq!(
        before.hash, after.hash,
        "{what}: the original's contents changed (BLAKE3 {} -> {})",
        before.hash, after.hash
    );
    assert_eq!(before.size, after.size, "{what}: file size changed");
    assert_eq!(before.mtime, after.mtime, "{what}: modification time changed");
    assert_eq!(before.mode, after.mode, "{what}: permissions changed");
    assert_eq!(
        before.directory_listing, after.directory_listing,
        "{what}: the photo directory changed — Latent must not write sidecars, locks or \
         temporary files next to an original"
    );
}

#[test]
fn import_render_and_preview_leave_the_original_byte_identical() {
    let dir = TempDir::new("nondestructive");
    let photos = dir.photos();
    let ramp = write_fixture(&photos, "ramp.dng", neutral_ramp_spec());
    let patches = write_fixture(&photos, "patches.dng", primary_patches_spec());
    let grey = write_fixture(&photos, "grey.dng", mid_grey_spec());

    let before: Vec<(std::path::PathBuf, FileState)> = [
        (&ramp, snapshot(&ramp)),
        (&patches, snapshot(&patches)),
        (&grey, snapshot(&grey)),
    ]
    .into_iter()
    .map(|(p, s)| (p.clone(), s))
    .collect();

    // The catalog and its preview cache live somewhere else entirely, so any write into
    // the photo directory would be visible.
    let catalog_dir = dir.join("catalog");
    fs::create_dir_all(&catalog_dir).unwrap();
    let mut library = Library::open(
        &catalog_dir.join("test.latent"),
        &catalog_dir.join("assets"),
        None,
    )
    .expect("library opens");

    let report = library
        .import_folder(&photos, &ImportOptions::default())
        .expect("import succeeds");
    assert_eq!(report.imported.len(), 3, "{}", report.summary());

    // Render every photo through the real pipeline, at both full and preview quality.
    let ids: Vec<_> = report.imported.iter().map(|p| p.photo_id).collect();
    for id in &ids {
        let full = library.render(id, &RenderRequest::default()).expect("full render");
        assert!(full.provenance.is_latent_render());
        let preview = library.render(id, &RenderRequest::preview()).expect("preview render");
        assert!(preview.provenance.is_latent_render());
        // The grid path too.
        let _ = library.thumbnail(id);
    }

    // And again, to be sure a second pass does not write anything either.
    let second = library
        .import_folder(&photos, &ImportOptions::default())
        .expect("re-import succeeds");
    assert_eq!(second.imported.len(), 0, "re-import must not add rows");
    assert_eq!(second.duplicates.len(), 3);

    for (path, before) in &before {
        assert_unchanged(before, &snapshot(path), &format!("after import+render of {}", path.display()));
    }
}

#[test]
fn import_succeeds_on_a_read_only_original() {
    // The strongest form of the guarantee: if Latent never needs to write, a file with no
    // write permission at all must import and render fine. If any part of the pipeline
    // tried to open the original for writing, this test fails.
    let dir = TempDir::new("readonly");
    let photos = dir.photos();
    let file = write_fixture(&photos, "locked.dng", neutral_ramp_spec());
    let before = snapshot(&file);

    fs::set_permissions(&file, fs::Permissions::from_mode(0o444)).expect("can chmod");
    let readonly = snapshot(&file);
    assert_eq!(readonly.mode & 0o777, 0o444, "fixture should be read-only");

    let mut library = Library::open(
        &dir.join("test.latent"),
        &dir.join("assets"),
        None,
    )
    .expect("library opens");

    let report = library
        .import_folder(&photos, &ImportOptions::default())
        .expect("import succeeds on a read-only file");
    assert_eq!(report.imported.len(), 1, "{}", report.summary());
    assert!(report.failures.is_empty(), "failures: {:?}", report.failures);

    let id = report.imported[0].photo_id;
    let rendered = library.render(&id, &RenderRequest::default()).expect("renders read-only");
    assert!(rendered.image.width() > 0);

    // Restore write permission so the TempDir cleanup can remove the file.
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(snapshot(&file).hash, before.hash, "contents changed");
}

#[test]
fn a_failed_import_still_leaves_the_original_untouched() {
    // A malformed file must be reported clearly and must not be "repaired", truncated or
    // rewritten in place by anything along the way.
    let dir = TempDir::new("failed-import");
    let photos = dir.photos();
    let good = write_fixture(&photos, "good.dng", neutral_ramp_spec());
    let broken_path = photos.join("broken.dng");
    let full = fs::read(&good).unwrap();
    fs::write(&broken_path, &full[..full.len() / 3]).unwrap();
    let before = snapshot(&broken_path);

    let mut library = Library::open(&dir.join("t.latent"), &dir.join("assets"), None).unwrap();
    // Verification on, so the damage is caught during import. With the default header-only
    // import the truncated file would be catalogued and only fail at render time; that
    // behaviour is covered by its own test in `decoder_pipeline.rs`.
    let report = library
        .import_folder(
            &photos,
            &ImportOptions {
                verify_decode: true,
                ..ImportOptions::default()
            },
        )
        .expect("the run itself succeeds");

    // Both files get a catalog row: the truncated one does exist on disk, and hiding it
    // would be worse than reporting it. What matters is that it is flagged.
    assert_eq!(report.imported.len(), 2, "{}", report.summary());
    assert_eq!(report.failures.len(), 0, "its headers were fine, so it was not rejected");
    assert_eq!(
        report.decode_failures.len(),
        1,
        "the broken file must be reported: {}",
        report.summary()
    );
    let failure = &report.decode_failures[0];
    assert_eq!(failure.path, broken_path);
    assert!(
        !failure.reason.is_empty(),
        "a rejected file must come with a reason a photographer can act on"
    );

    assert_unchanged(
        &before,
        &snapshot(&broken_path),
        "after a failed decode of a malformed file",
    );
}

#[test]
fn the_catalog_and_preview_cache_live_outside_the_photo_directory() {
    let dir = TempDir::new("no-sidecars");
    let photos = dir.photos();
    write_fixture(&photos, "a.dng", neutral_ramp_spec());
    let before = snapshot(&photos.join("a.dng"));

    let mut library = Library::open(&dir.join("t.latent"), &dir.join("assets"), None).unwrap();
    let report = library
        .import_folder(&photos, &ImportOptions::default())
        .unwrap();
    assert_eq!(report.imported.len(), 1);

    let after = snapshot(&photos.join("a.dng"));
    assert_eq!(
        before.directory_listing, after.directory_listing,
        "the photo directory gained or lost an entry: {:?} -> {:?}",
        before.directory_listing, after.directory_listing
    );
    assert_eq!(
        after.directory_listing,
        vec!["a.dng:393786:false".to_string()],
        "expected exactly the one original in the photo directory"
    );
}
