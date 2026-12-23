//! P2-7: memory budget, disk-cache limit, and background concurrency enforcement.

mod common;

use common::{neutral_ramp_spec, write_fixture, TestLibrary};
use latent_app::{EditParams, ImportOptions, Preferences, RenderRequest};

#[test]
fn disk_cache_limit_evicts_oldest_previews() {
    let mut t = TestLibrary::new("disk-limit");
    // Distinct patterns so content hashes differ (identical fixtures would be duplicates).
    for (i, name) in ["a.dng", "b.dng", "c.dng"].iter().enumerate() {
        let mut spec = neutral_ramp_spec();
        spec.width = 512 + i * 16;
        write_fixture(&t.photos(), name, spec);
    }
    let report = t
        .library
        .import_folder(
            &t.photos(),
            &ImportOptions {
                extract_previews: false,
                render_missing_thumbnails: false,
                ..ImportOptions::default()
            },
        )
        .unwrap();
    assert_eq!(
        report.imported.len(),
        3,
        "duplicates={}, failures={}",
        report.duplicates.len(),
        report.failures.len()
    );

    // Store three large synthetic preview payloads so eviction is deterministic.
    let chunk = vec![0xABu8; 200_000];
    for photo in &report.imported {
        t.library
            .catalog_mut_for_test()
            .save_preview(
                &photo.photo_id,
                "test-preview",
                "JPEG",
                64,
                64,
                &chunk,
                "test",
            )
            .unwrap();
    }
    let before = t.library.cache_stats().unwrap();
    assert_eq!(before.rows, 3);
    assert!(before.bytes >= 600_000);

    // Limit just under two payloads → must drop to a single entry.
    let evicted = t
        .library
        .catalog_mut_for_test()
        .enforce_disk_cache_limit(250_000)
        .unwrap();
    assert!(evicted >= 2, "evicted {evicted}");
    let after = t.library.cache_stats().unwrap();
    assert_eq!(after.rows, 1);
    assert!(after.bytes <= 250_000);
}

#[test]
fn memory_budget_is_reflected_in_render_cache_stats() {
    let mut t = TestLibrary::new("mem-budget");
    t.library
        .set_preferences(&Preferences {
            memory_budget_mb: Some(64),
            ..Preferences::default()
        })
        .unwrap();

    let stats = t.library.memory_cache_stats();
    assert_eq!(stats.budget_bytes, 64 * 1024 * 1024);
    assert!(t
        .library
        .diagnostics()
        .unwrap()
        .contains("enforced by render cache"));
}

#[test]
fn render_cache_hits_on_identical_request() {
    let mut t = TestLibrary::new("render-cache");
    write_fixture(&t.photos(), "a.dng", neutral_ramp_spec());
    let report = t
        .library
        .import_folder(&t.photos(), &ImportOptions::default())
        .unwrap();
    let id = report.imported[0].photo_id;

    let req = RenderRequest::preview();
    let first = t.library.render(&id, &req).unwrap();
    let mid = t.library.memory_cache_stats();
    assert_eq!(mid.entries, 1);
    assert!(mid.bytes > 0);

    let second = t.library.render(&id, &req).unwrap();
    assert_eq!(first.image.width(), second.image.width());
    assert_eq!(first.image.height(), second.image.height());
    assert_eq!(first.image.data(), second.image.data());
    assert_eq!(
        t.library.memory_cache_stats().entries,
        1,
        "identical request must reuse the cached entry"
    );
}

#[test]
fn background_concurrency_preference_round_trips_and_clamps() {
    let mut t = TestLibrary::new("concurrency");
    t.library
        .set_preferences(&Preferences {
            background_concurrency: 100,
            ..Preferences::default()
        })
        .unwrap();
    let prefs = t.library.preferences().unwrap();
    assert_eq!(prefs.background_concurrency, latent_app::MAX_BACKGROUND_CONCURRENCY);
    assert_eq!(
        t.library.background_concurrency(),
        latent_app::MAX_BACKGROUND_CONCURRENCY
    );

    t.library
        .set_preferences(&Preferences {
            background_concurrency: 3,
            ..Preferences::default()
        })
        .unwrap();
    assert_eq!(t.library.background_concurrency(), 3);
}

#[test]
fn an_edit_reuses_the_decoded_scene_and_matches_a_fresh_render() {
    let mut t = TestLibrary::new("scene-reuse");
    write_fixture(&t.photos(), "a.dng", neutral_ramp_spec());
    let report = t
        .library
        .import_folder(&t.photos(), &ImportOptions::default())
        .unwrap();
    let id = report.imported[0].photo_id;

    assert!(!t.library.render(&id, &RenderRequest::preview()).unwrap().report.decode_reused);
    let edited = RenderRequest {
        edits_override: Some(EditParams { exposure: 1.0, contrast: 30.0, ..Default::default() }),
        ..RenderRequest::preview()
    };
    let reused = t.library.render(&id, &edited).unwrap();
    assert!(reused.report.decode_reused);
    assert!(reused.report.describe().contains("decode reused from memory"));
    assert_eq!(reused.report.timings.decode, std::time::Duration::ZERO);
    let stats = t.library.memory_cache_stats();
    assert_eq!((stats.entries, stats.scenes), (1, 1), "a slider override must not be cached");

    t.library.clear_render_cache();
    let fresh = t.library.render(&id, &edited).unwrap();
    assert!(!fresh.report.decode_reused);
    assert_eq!(fresh.image.data(), reused.image.data());
}

#[test]
fn a_changed_or_missing_original_is_never_served_from_memory() {
    let mut t = TestLibrary::new("scene-stale");
    write_fixture(&t.photos(), "a.dng", neutral_ramp_spec());
    let report = t
        .library
        .import_folder(&t.photos(), &ImportOptions::default())
        .unwrap();
    let id = report.imported[0].photo_id;
    let req = RenderRequest::preview();
    let first = t.library.render(&id, &req).unwrap();

    let mut other = neutral_ramp_spec();
    other.width /= 2;
    write_fixture(&t.photos(), "a.dng", other);
    let second = t.library.render(&id, &req).unwrap();
    assert!(second.image.width() < first.image.width());

    std::fs::remove_file(t.photos().join("a.dng")).unwrap();
    assert!(t.library.render(&id, &req).is_err());
}

#[test]
fn a_scene_larger_than_the_budget_is_not_kept() {
    let mut t = TestLibrary::new("scene-budget");
    let mut spec = neutral_ramp_spec();
    (spec.width, spec.height) = (3200, 2400); // 92 MB as a full-size scene
    let file = write_fixture(&t.photos(), "a.dng", spec);
    t.library
        .set_preferences(&Preferences { memory_budget_mb: Some(64), ..Preferences::default() })
        .unwrap();
    t.library.render_path(&file, &RenderRequest::default()).unwrap();
    let stats = t.library.memory_cache_stats();
    assert_eq!((stats.entries, stats.scenes), (1, 0));
    assert!(stats.bytes <= stats.budget_bytes);
}
