//! Phase-2 behaviour: non-destructive edits, undo/redo, before/after, thumbnails,
//! export and preferences.
//!
//! Everything here runs against generated fixtures (see `docs/TEST_FIXTURES.md`); the
//! owner's real RAWs are exercised locally but never committed, so these tests stay
//! runnable in CI without third-party or private image data.

mod common;

use std::fs;
use std::path::Path;

use common::{mid_grey_spec, neutral_ramp_spec, primary_patches_spec, write_fixture, TestLibrary};
use latent_app::prefs::Preferences;
use latent_app::{Crop, EditParams, ExportFormat, ExportProfile, RenderRequest, TiffDepth};
use latent_color::ExposureMode;
use latent_meta::ExportMetadataOptions;
use latent_core::meta::PreviewKind;
use latent_render::export::{read_icc_from_jpeg, read_icc_from_tiff, read_tiff_tags};

fn import_one(t: &mut TestLibrary, name: &str) -> latent_core::PhotoId {
    write_fixture(&t.photos(), name, neutral_ramp_spec());
    let report = t.import();
    assert_eq!(report.imported.len(), 1, "{}", report.summary());
    report.imported[0].photo_id
}

fn mean_luma(img: &latent_core::image::ImageRgb8) -> f64 {
    img.data()
        .chunks_exact(3)
        .map(|px| 0.2126 * f64::from(px[0]) + 0.7152 * f64::from(px[1]) + 0.0722 * f64::from(px[2]))
        .sum::<f64>()
        / f64::from(img.width()) as f64
        / f64::from(img.height()) as f64
}

#[test]
fn an_unedited_photo_renders_identically_to_an_identity_edit() {
    let mut t = TestLibrary::new("identity-edit");
    let id = import_one(&mut t, "a.dng");
    let plain = t.library.render(&id, &RenderRequest::default()).unwrap();
    let with_identity = t
        .library
        .render(
            &id,
            &RenderRequest {
                edits_override: Some(EditParams::default()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(plain.image, with_identity.image);
    assert!(
        plain.report.edits.is_neutral(),
        "the report must say no edits were applied: {}",
        plain.report.edits.to_json()
    );
}

#[test]
fn exposure_edits_persist_and_change_the_render() {
    let mut t = TestLibrary::new("exposure-edit");
    let id = import_one(&mut t, "a.dng");

    let request = |stops: f32| RenderRequest {
        exposure_mode: ExposureMode::Fixed(1.0),
        edits_override: Some(EditParams {
            exposure: stops,
            ..EditParams::default()
        }),
        ..Default::default()
    };
    let base = t.library.render(&id, &request(0.0)).unwrap();
    let up = t.library.render(&id, &request(1.0)).unwrap();
    assert!(
        mean_luma(&up.image) > mean_luma(&base.image) + 5.0,
        "+1 stop must brighten: {} -> {}",
        mean_luma(&base.image),
        mean_luma(&up.image)
    );

    // Commit it and confirm it survives a reopen of the library.
    t.library
        .set_edit(
            &id,
            &EditParams {
                exposure: 1.0,
                ..EditParams::default()
            },
        )
        .unwrap();
    let dir = t.dir.path.clone();
    let reopened = latent_app::Library::open(&dir.join("test.latent"), &dir.join("assets"), None)
        .expect("reopens");
    assert_eq!(reopened.edit(&id).unwrap().exposure, 1.0);
    let stored = reopened
        .render(&id, &RenderRequest {
            exposure_mode: ExposureMode::Fixed(1.0),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(stored.image, up.image, "the stored edit must reproduce the override render");
}

#[test]
fn white_balance_shifts_the_channel_balance_in_the_documented_directions() {
    let mut t = TestLibrary::new("wb-edit");
    let id = import_one(&mut t, "a.dng");
    let channel_means = |img: &latent_core::image::ImageRgb8| -> (f64, f64, f64) {
        let (mut r, mut g, mut b) = (0.0, 0.0, 0.0);
        for px in img.data().chunks_exact(3) {
            r += f64::from(px[0]);
            g += f64::from(px[1]);
            b += f64::from(px[2]);
        }
        let n = f64::from(img.width()) * f64::from(img.height());
        (r / n, g / n, b / n)
    };
    let render = |t: &TestLibrary, temp: f32, tint: f32| {
        t.library
            .render(
                &id,
                &RenderRequest {
                    exposure_mode: ExposureMode::Fixed(1.0),
                    edits_override: Some(EditParams {
                        temperature: temp,
                        tint,
                        ..EditParams::default()
                    }),
                    ..Default::default()
                },
            )
            .unwrap()
    };
    let neutral = channel_means(&render(&t, 0.0, 0.0).image);
    let warm = channel_means(&render(&t, 80.0, 0.0).image);
    let cool = channel_means(&render(&t, -80.0, 0.0).image);
    let magenta = channel_means(&render(&t, 0.0, 80.0).image);

    assert!(
        warm.0 / warm.2 > neutral.0 / neutral.2,
        "warm must raise the red/blue ratio: {} vs {}",
        warm.0 / warm.2,
        neutral.0 / neutral.2
    );
    assert!(
        cool.0 / cool.2 < neutral.0 / neutral.2,
        "cool must lower the red/blue ratio"
    );
    assert!(
        magenta.1 / (magenta.0 + magenta.2) < neutral.1 / (neutral.0 + neutral.2),
        "magenta tint must reduce green relative to red+blue"
    );
}

#[test]
fn saturation_minus_one_hundred_produces_a_monochrome_render() {
    let mut t = TestLibrary::new("saturation-edit");
    let photos = t.photos();
    write_fixture(&photos, "patches.dng", primary_patches_spec());
    let report = t.import();
    let id = report.imported[0].photo_id;

    let mono = t
        .library
        .render(
            &id,
            &RenderRequest {
                exposure_mode: ExposureMode::Fixed(1.0),
                edits_override: Some(EditParams {
                    saturation: -100.0,
                    ..EditParams::default()
                }),
                ..Default::default()
            },
        )
        .unwrap();
    let mut worst = 0i32;
    for px in mono.image.data().chunks_exact(3) {
        let spread = px.iter().max().unwrap() - px.iter().min().unwrap();
        worst = worst.max(i32::from(spread));
    }
    assert!(
        worst <= 2,
        "saturation -100 must be monochrome; worst channel spread {worst}"
    );

    let vivid = t
        .library
        .render(
            &id,
            &RenderRequest {
                exposure_mode: ExposureMode::Fixed(1.0),
                edits_override: Some(EditParams {
                    saturation: 60.0,
                    ..EditParams::default()
                }),
                ..Default::default()
            },
        )
        .unwrap();
    let spread_at = |img: &latent_core::image::ImageRgb8, x: usize, y: usize| {
        let i = (y * img.width() as usize + x) * 3;
        i32::from(*img.data()[i..i + 3].iter().max().unwrap())
            - i32::from(*img.data()[i..i + 3].iter().min().unwrap())
    };
    let (x, y) = (vivid.image.width() as usize / 6, vivid.image.height() as usize / 2);
    assert!(
        spread_at(&vivid.image, x, y) >= spread_at(&mono.image, x, y),
        "raising saturation must widen the channel spread"
    );
}

#[test]
fn contrast_moves_mid_tones_apart_and_reset_returns_to_identity() {
    let mut t = TestLibrary::new("contrast-edit");
    let id = import_one(&mut t, "a.dng");
    let render = |t: &mut TestLibrary, contrast: f32| {
        t.library
            .render(
                &id,
                &RenderRequest {
                    exposure_mode: ExposureMode::Fixed(1.0),
                    edits_override: Some(EditParams {
                        contrast,
                        ..EditParams::default()
                    }),
                    ..Default::default()
                },
            )
            .unwrap()
    };
    let flat = render(&mut t, 0.0);
    let punchy = render(&mut t, 70.0);
    // The ramp fixture has both dark and bright bands; contrast must widen their gap.
    let band = |img: &latent_core::image::ImageRgb8, frac: f64| -> f64 {
        let x = (f64::from(img.width()) * frac) as usize;
        let y = img.height() as usize / 2;
        let i = (y * img.width() as usize + x) * 3;
        f64::from(img.data()[i])
    };
    let gap_before = band(&flat.image, 0.9) - band(&flat.image, 0.1);
    let gap_after = band(&punchy.image, 0.9) - band(&punchy.image, 0.1);
    assert!(
        gap_after > gap_before,
        "contrast must widen the gap between dark and bright bands: {gap_before} -> {gap_after}"
    );

    t.library
        .set_edit(&id, &EditParams { contrast: 0.7, ..EditParams::default() })
        .unwrap();
    let revision = t.library.reset_edit(&id).unwrap();
    assert!(revision >= 2);
    assert!(t.library.edit(&id).unwrap().is_neutral());
    let after_reset = t.library.render(&id, &RenderRequest {
        exposure_mode: ExposureMode::Fixed(1.0),
        ..Default::default()
    }).unwrap();
    assert_eq!(after_reset.image, flat.image, "reset must reproduce the unedited render");
}

#[test]
fn crop_changes_the_output_dimensions_and_persists() {
    let mut t = TestLibrary::new("crop-edit");
    let id = import_one(&mut t, "a.dng");
    let full = t.library.render(&id, &RenderRequest::default()).unwrap();
    let cropped = t
        .library
        .render(
            &id,
            &RenderRequest {
                edits_override: Some(EditParams {
                    crop: Crop { x: 0.25, y: 0.25, w: 0.5, h: 0.5 },
                    ..EditParams::default()
                }),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(cropped.image.width(), full.image.width() / 2);
    assert_eq!(cropped.image.height(), full.image.height() / 2);

    t.library
        .set_edit(
            &id,
            &EditParams {
                crop: Crop { x: 0.25, y: 0.25, w: 0.5, h: 0.5 },
                ..EditParams::default()
            },
        )
        .unwrap();
    let stored = t.library.render(&id, &RenderRequest::default()).unwrap();
    assert_eq!(stored.image, cropped.image);

    // Clearing the crop persists the full frame.
    let mut state = t.library.edit(&id).unwrap();
    state.crop = Crop::default();
    t.library.set_edit(&id, &state).unwrap();
    let off = t.library.render(&id, &RenderRequest::default()).unwrap();
    assert_eq!(off.image.width(), full.image.width());
    assert_eq!(t.library.edit(&id).unwrap().crop, Crop::default());
}

#[test]
fn undo_and_redo_walk_the_persisted_history() {
    let mut t = TestLibrary::new("undo-redo");
    let id = import_one(&mut t, "a.dng");

    assert!(t.library.undo(&id).unwrap().is_none(), "nothing to undo yet");
    let pos = t.library.edit_position(&id).unwrap();
    assert!(!pos.can_undo() && !pos.can_redo());

    t.library
        .set_edit(&id, &EditParams { exposure: 1.0, ..EditParams::default() })
        .unwrap();
    t.library
        .set_edit(&id, &EditParams { exposure: 2.0, ..EditParams::default() })
        .unwrap();
    assert_eq!(t.library.edit(&id).unwrap().exposure, 2.0);

    let undone = t.library.undo(&id).unwrap().expect("undo works");
    assert_eq!(undone.exposure, 1.0);
    assert_eq!(t.library.edit(&id).unwrap().exposure, 1.0);

    let undone = t.library.undo(&id).unwrap().expect("second undo works");
    assert!(undone.is_neutral(), "undoing the first edit returns to identity");
    assert!(t.library.undo(&id).unwrap().is_none(), "cannot undo past identity");

    let redone = t.library.redo(&id).unwrap().expect("redo works");
    assert_eq!(redone.exposure, 1.0);
    let redone = t.library.redo(&id).unwrap().expect("second redo works");
    assert_eq!(redone.exposure, 2.0);
    assert!(t.library.redo(&id).unwrap().is_none(), "cannot redo past the newest state");

    // Editing after an undo discards the forward history.
    t.library.undo(&id).unwrap();
    t.library
        .set_edit(&id, &EditParams { contrast: 0.5, ..EditParams::default() })
        .unwrap();
    assert!(t.library.redo(&id).unwrap().is_none(), "redo must be gone after a new edit");
    let history = t.library.edit_history(&id).unwrap();
    assert_eq!(history.len(), 2, "history: +1 stop, then contrast");
    assert_eq!(history[1].params.contrast, 0.5);
}

#[test]
fn undo_and_redo_survive_reopening_the_library() {
    let mut t = TestLibrary::new("undo-redo-reopen");
    let id = import_one(&mut t, "a.dng");
    t.library
        .set_edit(&id, &EditParams { exposure: 1.0, ..EditParams::default() })
        .unwrap();
    t.library
        .set_edit(&id, &EditParams { exposure: 2.0, ..EditParams::default() })
        .unwrap();
    t.library.undo(&id).unwrap().expect("undo to +1 stop");

    // A fresh session (app restart, next CLI invocation) resumes at the persisted current
    // state, so redo is still available instead of snapping to the newest state.
    let dir = t.dir.path.clone();
    let mut session2 =
        latent_app::Library::open(&dir.join("test.latent"), &dir.join("assets"), None)
            .expect("reopens");
    let pos = session2.edit_position(&id).unwrap();
    assert_eq!(pos.cursor, 1, "the new session must resume at +1 stop");
    assert!(pos.can_redo(), "redo must survive a restart");
    let redone = session2.redo(&id).unwrap().expect("redo in the new session");
    assert_eq!(redone.exposure, 2.0);
    assert_eq!(session2.edit(&id).unwrap().exposure, 2.0);
}

#[test]
fn a_commit_after_an_undo_in_a_new_session_discards_the_forward_history() {
    let mut t = TestLibrary::new("undo-truncate-reopen");
    let id = import_one(&mut t, "a.dng");
    t.library
        .set_edit(&id, &EditParams { exposure: 1.0, ..EditParams::default() })
        .unwrap();
    t.library
        .set_edit(&id, &EditParams { exposure: 2.0, ..EditParams::default() })
        .unwrap();
    t.library.undo(&id).unwrap().expect("undo to +1 stop");

    let dir = t.dir.path.clone();
    let mut session2 =
        latent_app::Library::open(&dir.join("test.latent"), &dir.join("assets"), None)
            .expect("reopens");
    session2
        .set_edit(&id, &EditParams { contrast: 0.5, ..EditParams::default() })
        .unwrap();

    let history = session2.edit_history(&id).unwrap();
    assert_eq!(history.len(), 2, "the undone +2 stop state must be gone");
    assert_eq!(history[0].params.exposure, 1.0);
    assert_eq!(history[1].params.contrast, 0.5);
    let revisions: Vec<i64> = history.iter().map(|r| r.revision).collect();
    let mut unique = revisions.clone();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(revisions, unique, "revision numbers must stay unique and ordered");
    assert!(session2.redo(&id).unwrap().is_none(), "redo must be gone after the new edit");
}

#[test]
fn before_and_after_differ_exactly_by_the_stored_edits() {
    let mut t = TestLibrary::new("before-after");
    let id = import_one(&mut t, "a.dng");
    t.library
        .set_edit(&id, &EditParams { exposure: 1.5, ..EditParams::default() })
        .unwrap();

    let before = t
        .library
        .render(
            &id,
            &RenderRequest {
                edits_override: Some(t.library.before_state()),
                ..Default::default()
            },
        )
        .unwrap();
    let after = t.library.render(&id, &RenderRequest::default()).unwrap();
    assert_ne!(before.image, after.image);
    assert!(mean_luma(&after.image) > mean_luma(&before.image));
    assert!(after.report.edits.exposure > 0.0);
    assert!(before.report.edits.is_neutral());
}

#[test]
fn an_edit_override_does_not_write_to_the_catalog() {
    let mut t = TestLibrary::new("override-no-write");
    let id = import_one(&mut t, "a.dng");
    t.library
        .render(
            &id,
            &RenderRequest {
                edits_override: Some(EditParams { contrast: 0.9, ..EditParams::default() }),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(
        t.library.edit(&id).unwrap().is_neutral(),
        "a slider drag must not commit; only an explicit set_edit writes"
    );
    assert!(t.library.edit_history(&id).unwrap().is_empty());
}

#[test]
fn import_generates_labelled_render_thumbnails_when_no_preview_exists() {
    let mut t = TestLibrary::new("render-thumbnails");
    let id = import_one(&mut t, "a.dng");

    let thumb = t.library.thumbnail(&id).unwrap().expect("a render thumbnail was generated");
    assert_eq!(thumb.provenance, PreviewKind::LatentRender);
    assert!(
        thumb.provenance_label.contains("Latent render preview"),
        "a generated thumbnail must say what it is: {:?}",
        thumb.provenance_label
    );
    assert!(
        thumb.provenance_label.contains("reduced resolution"),
        "and must not pretend to be export quality: {:?}",
        thumb.provenance_label
    );
    assert_eq!(thumb.format, "JPEG");
    assert!(thumb.width <= 320 && thumb.height <= 320, "thumbnail {}x{}", thumb.width, thumb.height);
    // And it is a real JPEG.
    assert_eq!(&thumb.bytes[..2], &[0xff, 0xd8]);

    // The preference can turn generation off.
    let mut t2 = TestLibrary::new("render-thumbnails-off");
    t2.library
        .set_preferences(&Preferences {
            render_thumbnails_on_import: false,
            ..Preferences::default()
        })
        .unwrap();
    let id2 = import_one_with(&mut t2, "a.dng", false);
    assert!(t2.library.thumbnail(&id2).unwrap().is_none());
}

fn import_one_with(t: &mut TestLibrary, name: &str, thumbs: bool) -> latent_core::PhotoId {
    write_fixture(&t.photos(), name, neutral_ramp_spec());
    let report = t
        .library
        .import_folder(
            &t.photos(),
            &latent_app::ImportOptions {
                render_missing_thumbnails: thumbs,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(report.imported.len(), 1);
    report.imported[0].photo_id
}

#[test]
fn jpeg_export_embeds_the_srgb_profile_and_matches_full_resolution() {
    let mut t = TestLibrary::new("export-jpeg");
    let photos = t.photos();
    write_fixture(&photos, "grey.dng", mid_grey_spec());
    let report = t.import();
    let id = report.imported[0].photo_id;

    let dest = t.dir.join("export.jpg");
    let out = t
        .library
        .export_photo(&id, &dest, ExportFormat::Jpeg { quality: 95 })
        .unwrap();
    let bytes = fs::read(&dest).unwrap();
    assert_eq!(bytes.len() as u64, out.bytes);
    assert_eq!(&bytes[..2], &[0xff, 0xd8]);
    assert_eq!(
        out.width, 128,
        "export must be full resolution, not a preview size"
    );

    let icc = read_icc_from_jpeg(&bytes).expect("an exported JPEG must carry its profile");
    assert_eq!(icc, latent_color::srgb_profile_bytes().unwrap());
    assert!(out.embedded_profile.contains("sRGB"), "{}", out.embedded_profile);
    assert!(out.summary().contains("High"), "export must say it used the high-precision path");

    // The exported pixels must match what the detail view shows for the same photo and the
    // same (automatic) exposure mode, within JPEG's lossy tolerance. A flat grey frame is a
    // degenerate case for auto exposure — the grey IS the reference white — so the absolute
    // value here is not 118; agreement with the view is the invariant that matters.
    let view = t.library.render(&id, &RenderRequest::default()).unwrap();
    let decoded = decode_jpeg_luma(&bytes);
    let view_luma = mean_luma(&view.image);
    assert!(
        (decoded - view_luma).abs() <= 4.0,
        "export measured {decoded} but the view renders {view_luma}; export must match the view"
    );
    assert!(out.width == view.image.width());
}

#[test]
fn wide_gamut_export_profiles_embed_matching_icc_bytes() {
    let mut t = TestLibrary::new("export-profiles");
    write_fixture(&t.photos(), "patches.dng", primary_patches_spec());
    let id = t.import().imported[0].photo_id;
    let profiles = [
        ExportProfile::Srgb,
        ExportProfile::DisplayP3,
        ExportProfile::AdobeRgb,
        ExportProfile::ProPhotoRgb,
    ];
    for profile in profiles {
        let dest = t.dir.join(format!("export-{}.jpg", profile.as_str()));
        let out = t
            .library
            .export_photo_with_profile(
                &id,
                &dest,
                ExportFormat::Jpeg { quality: 95 },
                profile,
                ExportMetadataOptions::strip_all(),
            )
            .unwrap();
        assert_eq!(out.export_profile, profile);
        let bytes = fs::read(&dest).unwrap();
        let icc = read_icc_from_jpeg(&bytes).expect("exported JPEG must embed its profile");
        assert_eq!(
            icc,
            profile.icc_bytes().unwrap(),
            "embedded ICC must match the profile used for {}",
            profile.label()
        );
        assert!(
            out.embedded_profile.contains(profile.label())
                || out.embedded_profile.to_ascii_lowercase().contains("prophoto")
                || out.embedded_profile.to_ascii_lowercase().contains("adobe")
                || out.embedded_profile.to_ascii_lowercase().contains("p3")
                || out.embedded_profile.contains("sRGB"),
            "report label {} for {}",
            out.embedded_profile,
            profile.label()
        );
    }
}

#[test]
fn tiff_export_is_uncompressed_and_carries_the_profile_at_both_depths() {
    let mut t = TestLibrary::new("export-tiff");
    let id = import_one(&mut t, "a.dng");

    let dest8 = t.dir.join("export8.tif");
    let out8 = t
        .library
        .export_photo(&id, &dest8, ExportFormat::Tiff { bits: TiffDepth::Eight })
        .unwrap();
    let bytes = fs::read(&dest8).unwrap();
    let tags = read_tiff_tags(&bytes).unwrap();
    assert_eq!(tags[&259].2, 1, "exports are uncompressed");
    assert_eq!(tags[&277].2, 3);
    assert_eq!(read_icc_from_tiff(&bytes).unwrap(), latent_color::srgb_profile_bytes().unwrap());
    assert_eq!(
        tags[&279].2 as usize,
        (out8.width * out8.height * 3) as usize,
        "8-bit strip size"
    );

    let dest16 = t.dir.join("export16.tif");
    let out16 = t
        .library
        .export_photo(&id, &dest16, ExportFormat::Tiff { bits: TiffDepth::Sixteen })
        .unwrap();
    let bytes16 = fs::read(&dest16).unwrap();
    let tags16 = read_tiff_tags(&bytes16).unwrap();
    assert_eq!(
        tags16[&279].2 as usize,
        (out16.width * out16.height * 3 * 2) as usize,
        "16-bit strip size"
    );
    assert!(out16.format.contains("16-bit"), "{}", out16.format);
}

#[test]
fn export_applies_stored_edits_and_crop() {
    let mut t = TestLibrary::new("export-edits");
    let id = import_one(&mut t, "a.dng");
    t.library
        .set_edit(
            &id,
            &EditParams {
                exposure: 1.0,
                crop: Crop { x: 0.0, y: 0.0, w: 0.5, h: 0.5 },
                ..EditParams::default()
            },
        )
        .unwrap();
    let dest = t.dir.join("edited.tif");
    let out = t
        .library
        .export_photo(&id, &dest, ExportFormat::Tiff { bits: TiffDepth::Eight })
        .unwrap();
    let full = t.library.render(&id, &RenderRequest {
        edits_override: Some(EditParams {
            exposure: 1.0,
            ..EditParams::default()
        }),
        ..Default::default()
    }).unwrap();
    assert_eq!(out.width, full.image.width() / 2, "the stored crop must apply to exports");
    assert_eq!(out.edits.exposure, 1.0);
}

#[test]
fn preferences_round_trip_and_cache_accounting_works() {
    let mut t = TestLibrary::new("prefs");
    let defaults = t.library.preferences().unwrap();
    assert_eq!(defaults, Preferences::default());

    let prefs = Preferences {
        memory_budget_mb: Some(4096),
        thumbnail_max_edge: 512,
        thumbnail_quality: 70,
        render_thumbnails_on_import: false,
        disk_cache_limit_mb: Some(256),
        background_concurrency: 4,
    };
    t.library.set_preferences(&prefs).unwrap();
    assert_eq!(t.library.preferences().unwrap(), prefs);
    assert!(t.library.diagnostics().unwrap().contains("4096 MB"));

    let id = import_one_with(&mut t, "a.dng", true);
    let stats = t.library.cache_stats().unwrap();
    assert_eq!(stats.rows, 1);
    assert!(stats.bytes > 0);
    assert!(stats.files >= 1);

    let before = t.library.clear_cache().unwrap();
    assert_eq!(before.rows, 1);
    assert_eq!(t.library.cache_stats().unwrap().bytes, 0);
    assert!(
        t.library.thumbnail(&id).unwrap().is_none(),
        "after clearing, the thumbnail is gone and can be regenerated"
    );
    assert_eq!(t.library.photo_count().unwrap(), 1, "clearing the cache must not touch photos");
}

/// Decode an exported JPEG and return its mean luma.
///
/// Uses `jpeg-decoder` as a dev-dependency so the export test verifies actual pixels with an
/// independent decoder, rather than trusting the encoder that wrote them.
fn decode_jpeg_luma(bytes: &[u8]) -> f64 {
    let mut decoder = jpeg_decoder::Decoder::new(bytes);
    let pixels = decoder.decode().expect("the exported JPEG must decode");
    let info = decoder.info().expect("decoder reports info after decode");
    assert_eq!(info.pixel_format, jpeg_decoder::PixelFormat::RGB24);
    let mut sum = 0.0f64;
    for px in pixels.chunks_exact(3) {
        sum += 0.2126 * f64::from(px[0]) + 0.7152 * f64::from(px[1]) + 0.0722 * f64::from(px[2]);
    }
    sum / (pixels.len() / 3) as f64
}

#[test]
fn export_refuses_an_unknown_photo() {
    let t = TestLibrary::new("export-missing");
    let bogus = latent_core::PhotoId::derive("x", "y", Path::new("/z"));
    let err = t
        .library
        .export_photo(&bogus, &t.dir.join("x.jpg"), ExportFormat::Jpeg { quality: 90 })
        .unwrap_err();
    assert!(format!("{err}").contains("no photo with id"), "{err}");
    assert!(
        !t.dir.join("x.jpg").exists(),
        "a failed export must not leave a file behind"
    );
}

#[test]
fn phone_changes_reach_an_open_library_and_both_exporters() {
    use latent_app::Field;
    use latent_sync::{protocol::Op, server_store::NewAsset, ServerStore};

    let mut t = TestLibrary::new("synced-export");
    let id = import_one(&mut t, "a.dng");
    let asset = id.to_hex();
    let mut endpoint = ServerStore::open(t.library.edit_store_path()).unwrap();
    endpoint.share_asset(&NewAsset {
        asset_id: asset.clone(), file_name: "a.dng".into(), camera: "test".into(),
        capture_time_unix: None, preview_path: t.dir.join("a.lsp"), preview_hash: "test".into(),
        preview_size: 1, preview_width: 128, preview_height: 96, source_width: 512, source_height: 384,
        ..Default::default()
    }).unwrap();
    let base = t.library.edit(&id).unwrap();
    let phone = EditParams {
        exposure: 1.25, crop: Crop { w: 0.5, h: 0.5, ..Default::default() }, ..base
    };
    let seq = t.library.edit_change_seq().unwrap();
    let op = Op {
        asset_id: asset.clone(), op_id: latent_sync::client::random_id(), base_revision: 0,
        changes: base.diff(&phone).into_iter().map(|f| (f.name().into(), phone.get_field(f))).collect(),
        resolves: vec![], device_time_unix: 0,
    };
    assert_eq!(endpoint.apply_op("test-phone", &op).unwrap().status, "applied");
    assert!(t.library.edit_change_seq().unwrap() > seq);
    let state = t.library.edit_state(&id).unwrap();
    assert_eq!((state.current, state.origin.as_str()), (phone, "test-phone"));
    let expected = t.library.render(&id, &RenderRequest {
        edits_override: Some(phone), precision: latent_app::DisplayPrecision::High, ..Default::default()
    }).unwrap();
    for (name, format) in [("view.jpg", ExportFormat::Jpeg { quality: 98 }),
                            ("view.tif", ExportFormat::Tiff { bits: TiffDepth::Eight })] {
        let path = t.dir.join(name);
        let export = t.library.export_photo(&id, &path, format).unwrap();
        assert_eq!((export.width, export.height, export.edits), (256, 192, phone));
        let bytes = fs::read(path).unwrap();
        if name.ends_with("tif") {
            let offset = read_tiff_tags(&bytes).unwrap()[&273].2 as usize;
            let rgb = expected.image.data();
            assert_eq!(&bytes[offset..offset + rgb.len()], rgb);
        } else {
            assert!((decode_jpeg_luma(&bytes) - mean_luma(&expected.image)).abs() < 2.0);
        }
    }
    // A desktop gesture started before the phone upload keeps the newly arrived crop.
    let mac = EditParams { tint: 12.5, ..base };
    t.library.set_edit_from(&id, Some(&base), &mac).unwrap();
    let (merged, _) = endpoint.edit_state(&asset).unwrap();
    assert_eq!(merged, EditParams { tint: 12.5, ..phone });
    assert!(t.library.set_edit_from(&id, Some(&base), &EditParams { exposure: -0.5, ..base }).is_err());
    let (changes, _) = endpoint.changes_since(seq).unwrap();
    assert_eq!(EditParams::from_json(&changes[0].params).unwrap().get_field(Field::Tint), mac.get_field(Field::Tint));
    assert_eq!(t.library.undo(&id).unwrap(), Some(phone));
    assert_eq!(t.library.edit_state(&id).unwrap().origin, "desktop");

    let original = t.photos().join("a.dng");
    let bytes = fs::read(&original).unwrap();
    assert!(t.library.export_photo(&id, &original, ExportFormat::Jpeg { quality: 90 }).is_err());
    assert_eq!(fs::read(original).unwrap(), bytes);
}

#[test]
fn optics_corrections_render_persist_and_lens_profiles_round_trip() {
    let mut t = TestLibrary::new("p43-optics");
    let photos = t.photos();
    write_fixture(&photos, "grey.dng", mid_grey_spec());
    let report = t.import();
    let id = report.imported[0].photo_id;

    // 1. Custom lens profile JSON round-trip and focal interpolation.
    let reg = latent_app::LensProfileRegistry::with_builtins();
    let prof = reg.by_id("panasonic-s-20-60mm").unwrap().clone();
    let prof_path = t.dir.join("lumix_20_60.json");
    latent_render::save_lens_profile(&prof, &prof_path).unwrap();
    let loaded = latent_render::load_lens_profile(&prof_path).unwrap();
    assert_eq!(loaded, prof);
    let optics = loaded.evaluate(20.0);
    assert!(optics.distortion > 0.0 && optics.vignette > 0.0);

    // 2. Committing optics edits persists, brightens corners via scene-linear vignette,
    // and keeps neutral centre neutral.
    let params = EditParams {
        optics,
        ..EditParams::default()
    };
    t.library.set_edit(&id, &params).unwrap();
    assert_eq!(t.library.edit(&id).unwrap(), params.sanitised());

    let req = RenderRequest {
        exposure_mode: ExposureMode::Fixed(1.0),
        ..Default::default()
    };
    let baseline = t
        .library
        .render(
            &id,
            &RenderRequest {
                edits_override: Some(EditParams::default()),
                ..req
            },
        )
        .unwrap();
    let corrected = t.library.render(&id, &req).unwrap();

    // Positive vignette correction (+42) must brighten the corner pixel noticeably relative
    // to baseline while keeping R == G == B on a neutral frame.
    let base_corner = baseline.image.data()[0];
    let corr_corner = &corrected.image.data()[0..3];
    assert!(
        corr_corner[0] > base_corner + 8,
        "corner should brighten with vignette correction: {base_corner} -> {}",
        corr_corner[0]
    );
    assert!(
        corr_corner[0].abs_diff(corr_corner[1]) <= 1 && corr_corner[1].abs_diff(corr_corner[2]) <= 1,
        "neutral corner tinted by optics: {corr_corner:?}"
    );

    // 3. Undo returns to neutral optics cleanly.
    assert_eq!(t.library.undo(&id).unwrap(), Some(EditParams::default()));
}

#[test]
fn preset_library_create_export_import_apply_and_delete() {
    let mut t = TestLibrary::new("p44-presets");
    let photos = t.photos();
    write_fixture(&photos, "ramp.dng", neutral_ramp_spec());
    let report = t.import();
    let id = report.imported[0].photo_id;

    let presets_dir = t.dir.join("presets");
    let lib = latent_render::PresetLibrary::new(&presets_dir);
    assert!(lib.list().unwrap().len() >= 5, "built-in presets present");

    // Set edits on the photo including exposure + crop, then create a preset (excluding crop).
    let src_edits = EditParams {
        look: latent_app::Look::Vivid,
        exposure: 0.75,
        contrast: 18.0,
        saturation: -25.0,
        crop: Crop { x: 0.1, y: 0.1, w: 0.8, h: 0.8 },
        ..EditParams::default()
    };
    let custom = latent_app::EditPreset::from_params(
        "street-punch",
        "Street Punch",
        "User",
        "Test custom preset",
        &src_edits,
        false,
        false,
    );
    lib.save(&custom).unwrap();

    // Export to external .latentpreset, delete from library, re-import cleanly.
    let exported_path = t.dir.join("street_punch.latentpreset");
    lib.export("street-punch", &exported_path).unwrap();
    lib.delete("street-punch").unwrap();
    assert!(lib.resolve("street-punch").is_err());

    let (reimported, _) = lib.import(&exported_path).unwrap();
    assert_eq!(reimported, custom);

    // Apply onto a photo that has its own crop — crop must be preserved!
    let existing = EditParams {
        crop: Crop { x: 0.2, y: 0.2, w: 0.6, h: 0.6 },
        ..EditParams::default()
    };
    t.library.set_edit(&id, &existing).unwrap();
    let merged = reimported.apply_to(&t.library.edit(&id).unwrap());
    t.library.set_edit(&id, &merged).unwrap();
    let stored = t.library.edit(&id).unwrap();
    assert_eq!(stored.look, latent_app::Look::Vivid);
    assert_eq!(stored.contrast, 18.0);
    assert_eq!(stored.crop, existing.crop);
}

#[test]
fn lut_cube_and_3dl_render_intensity_and_gpu_parity() {
    let dir = common::TempDir::new("p44-luts");
    let file = write_fixture(&dir.photos(), "grey.dng", mid_grey_spec());

    // Build a 5x5x5 warm-shift 3D .cube LUT (lifts R, lowers B) and an identity .cube LUT.
    let mut warm_cube = String::from("TITLE \"Warm Test\"\nLUT_3D_SIZE 5\n");
    let mut id_cube = String::from("TITLE \"Identity Test\"\nLUT_3D_SIZE 5\n");
    for b in 0..5 {
        for g in 0..5 {
            for r in 0..5 {
                let rf = r as f32 / 4.0;
                let gf = g as f32 / 4.0;
                let bf = b as f32 / 4.0;
                id_cube.push_str(&format!("{rf:.6} {gf:.6} {bf:.6}\n"));
                let rw = (rf * 1.15).min(1.0);
                let bw = (bf * 0.80).max(0.0);
                warm_cube.push_str(&format!("{rw:.6} {gf:.6} {bw:.6}\n"));
            }
        }
    }
    let warm_path = dir.join("warm.cube");
    let id_path = dir.join("identity.cube");
    let bad_path = dir.join("broken.cube");
    fs::write(&warm_path, warm_cube).unwrap();
    fs::write(&id_path, id_cube).unwrap();
    fs::write(&bad_path, "LUT_3D_SIZE 17\n0 0 0\n").unwrap();

    assert!(latent_render::load_lut_file(&bad_path, latent_app::LutColorSpace::DisplaySrgb).is_err());
    let id_lut =
        latent_render::load_lut_file(&id_path, latent_app::LutColorSpace::DisplaySrgb).unwrap();
    let warm_lut =
        latent_render::load_lut_file(&warm_path, latent_app::LutColorSpace::DisplaySrgb).unwrap();

    let display = latent_color::DisplayProfile::srgb_fallback();
    let opts = latent_render::RenderOptions {
        exposure_mode: ExposureMode::Fixed(1.0),
        ..Default::default()
    };

    let base = latent_render::render(&file, &display, &opts).unwrap();
    let with_id = latent_render::render_with_camera_profile_and_lut(
        &file,
        &display,
        &opts,
        None,
        Some((&id_lut, 1.0)),
    )
    .unwrap();
    let with_half = latent_render::render_with_camera_profile_and_lut(
        &file,
        &display,
        &opts,
        None,
        Some((&warm_lut, 0.5)),
    )
    .unwrap();
    let with_full = latent_render::render_with_camera_profile_and_lut(
        &file,
        &display,
        &opts,
        None,
        Some((&warm_lut, 1.0)),
    )
    .unwrap();

    // Identity LUT matches baseline within 1 8-bit level.
    let c = (base.image.height() as usize / 2 * base.image.width() as usize
        + base.image.width() as usize / 2)
        * 3;
    for ch in 0..3 {
        assert!(
            base.image.data()[c + ch].abs_diff(with_id.image.data()[c + ch]) <= 1,
            "identity LUT drifted channel {ch}"
        );
    }

    // Warm LUT raises R, lowers B, and 50% intensity sits strictly between 0% and 100%.
    let r0 = base.image.data()[c];
    let r50 = with_half.image.data()[c];
    let r100 = with_full.image.data()[c];
    assert!(r0 < r50 && r50 < r100, "warm LUT R progression: {r0} -> {r50} -> {r100}");
    let b0 = base.image.data()[c + 2];
    let b50 = with_half.image.data()[c + 2];
    let b100 = with_full.image.data()[c + 2];
    assert!(b0 > b50 && b50 > b100, "warm LUT B progression: {b0} -> {b50} -> {b100}");

    // GPU + LUT matches CPU + LUT within 1 8-bit level.
    let gpu_opts = latent_render::RenderOptions {
        mode: latent_render::RenderMode::Gpu,
        ..opts
    };
    let with_gpu = latent_render::render_with_camera_profile_and_lut(
        &file,
        &display,
        &gpu_opts,
        None,
        Some((&warm_lut, 1.0)),
    )
    .unwrap();
    let worst = with_full
        .image
        .data()
        .iter()
        .zip(with_gpu.image.data())
        .map(|(&a, &b)| a.abs_diff(b))
        .max()
        .unwrap_or(0);
    assert!(worst <= 1, "GPU+LUT vs CPU+LUT worst delta {worst} levels");
}

#[test]
fn export_recipes_and_batch_export_conflict_policies() {
    let mut t = TestLibrary::new("recipes-batch");
    write_fixture(&t.photos(), "shot_a.dng", neutral_ramp_spec());
    write_fixture(&t.photos(), "shot_b.dng", primary_patches_spec());
    let imported_report = t.import();
    assert_eq!(imported_report.imported.len(), 2);

    let all = t
        .library
        .photos(latent_app::SortOrder::FileNameAsc)
        .unwrap();
    assert_eq!(all.len(), 2);
    let ids: Vec<_> = all.iter().map(|p| p.photo_id).collect();

    // Exercise RecipeLibrary save / export / import / resolve / delete.
    let rlib = latent_render::RecipeLibrary::new(t.dir.path.join("recipes"));
    let builtins = rlib.list().unwrap();
    assert!(builtins.len() >= 4, "expected 4+ built-in export recipes");

    let mut recipe = rlib.resolve("web-srgb-2048").unwrap();
    recipe.id = "client-proof".to_string();
    recipe.name = "Client Proof".to_string();
    recipe.resize = latent_render::ResizeSpec::LongEdge {
        px: 32,
        allow_upscale: false,
    };
    recipe.sharpen = latent_render::OutputSharpening {
        amount: 0.35,
        radius: 1.0,
        threshold: 0,
    };
    recipe.watermark = Some(latent_render::WatermarkSpec {
        text: "PROOF".to_string(),
        ..Default::default()
    });
    recipe.naming_template = "{orig}_{recipe}_{seq:3}".to_string();
    rlib.save(&recipe).unwrap();

    let exported_json = t.dir.path.join("client-proof.json");
    rlib.export("client-proof", &exported_json).unwrap();
    rlib.delete("client-proof").unwrap();
    assert!(rlib.resolve("client-proof").is_err());
    let (imported, _) = rlib.import(&exported_json).unwrap();
    assert_eq!(imported.id, "client-proof");

    // Batch export run 1: fresh output directory -> 2 exported, resized to long edge 32.
    let out_dir = t.dir.path.join("exports");
    let rep1 = t.library.batch_export(&ids, &out_dir, &imported, 1).unwrap();
    assert_eq!(rep1.exported, 2);
    assert_eq!(rep1.skipped, 0);
    assert_eq!(rep1.failed, 0);
    for item in &rep1.items {
        match &item.outcome {
            latent_app::BatchExportOutcome::Exported(r) => {
                assert_eq!(r.width.max(r.height), 32);
                assert!(r.path.exists());
                assert!(r
                    .path
                    .file_name()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .contains("client-proof"));
            }
            other => panic!("expected Exported, got {other:?}"),
        }
    }

    // Run 2 with Fail -> both collide and fail without touching existing files.
    let mut fail_recipe = imported.clone();
    fail_recipe.conflict_policy = latent_render::ExportConflictPolicy::Fail;
    let rep_fail = t
        .library
        .batch_export(&ids, &out_dir, &fail_recipe, 1)
        .unwrap();
    assert_eq!(rep_fail.exported, 0);
    assert_eq!(rep_fail.failed, 2);

    // Run 3 with Skip -> both skipped cleanly.
    let mut skip_recipe = imported.clone();
    skip_recipe.conflict_policy = latent_render::ExportConflictPolicy::Skip;
    let rep_skip = t
        .library
        .batch_export(&ids, &out_dir, &skip_recipe, 1)
        .unwrap();
    assert_eq!(rep_skip.exported, 0);
    assert_eq!(rep_skip.skipped, 2);
    assert_eq!(rep_skip.failed, 0);

    // Run 4 with AutoSuffix -> creates `_001` suffixed outputs alongside originals.
    let mut auto_recipe = imported.clone();
    auto_recipe.conflict_policy = latent_render::ExportConflictPolicy::AutoSuffix;
    let rep_auto = t
        .library
        .batch_export(&ids, &out_dir, &auto_recipe, 1)
        .unwrap();
    assert_eq!(rep_auto.exported, 2);
    assert_eq!(rep_auto.failed, 0);
    for item in &rep_auto.items {
        match &item.outcome {
            latent_app::BatchExportOutcome::Exported(r) => {
                assert!(r
                    .path
                    .file_name()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .contains("_001."));
            }
            other => panic!("expected Exported with _001 suffix, got {other:?}"),
        }
    }

    // Run 5 with Overwrite -> replaces existing JPEG outputs atomically.
    let mut over_recipe = imported.clone();
    over_recipe.conflict_policy = latent_render::ExportConflictPolicy::Overwrite;
    let rep_over = t
        .library
        .batch_export(&ids, &out_dir, &over_recipe, 1)
        .unwrap();
    assert_eq!(rep_over.exported, 2);
    assert_eq!(rep_over.failed, 0);
}

#[test]
fn presets_luts_virtual_copies_snapshots_and_compare() {
    let mut t = TestLibrary::new("workflow-p5");
    let id = import_one(&mut t, "a.dng");

    t.library
        .set_edit(
            &id,
            &EditParams {
                exposure: 0.5,
                contrast: 12.0,
                ..EditParams::default()
            },
        )
        .unwrap();
    let preset = t
        .library
        .save_preset_from_photo(&id, "Workflow Punch", false, false)
        .unwrap();
    t.library.reset_edit(&id).unwrap();
    t.library.apply_preset(&id, &preset.id).unwrap();
    let applied = t.library.edit(&id).unwrap();
    assert!((applied.exposure - 0.5).abs() < 1e-5);
    assert!((applied.contrast - 12.0).abs() < 1e-5);

    let mut warm_cube = String::from("TITLE \"Warm Test\"\nLUT_3D_SIZE 5\n");
    for b in 0..5 {
        for g in 0..5 {
            for r in 0..5 {
                let rf = (r as f32 / 4.0 * 1.1).min(1.0);
                let gf = g as f32 / 4.0;
                let bf = (b as f32 / 4.0 * 0.9).min(1.0);
                warm_cube.push_str(&format!("{rf:.6} {gf:.6} {bf:.6}\n"));
            }
        }
    }
    let lut_path = t.dir.join("warm.cube");
    fs::write(&lut_path, warm_cube).unwrap();
    t.library
        .set_photo_lut(&id, &lut_path, 1.0, "srgb")
        .unwrap();

    let snap = t.library.save_snapshot(&id, "graded").unwrap();
    t.library.reset_edit(&id).unwrap();
    t.library.clear_photo_lut(&id).unwrap();
    t.library.restore_snapshot(&id, &snap.snapshot_id).unwrap();
    assert!((t.library.edit(&id).unwrap().exposure - 0.5).abs() < 1e-5);
    assert!(t.library.photo_lut(&id).unwrap().is_some());

    let copy = t.library.create_virtual_copy(&id).unwrap();
    assert_ne!(copy, id);
    assert_eq!(t.library.photos(latent_app::SortOrder::FileNameAsc).unwrap().len(), 2);
    t.library
        .set_edit(
            &copy,
            &EditParams {
                exposure: -1.0,
                ..EditParams::default()
            },
        )
        .unwrap();
    assert!((t.library.edit(&id).unwrap().exposure - 0.5).abs() < 1e-5);
    assert!((t.library.edit(&copy).unwrap().exposure + 1.0).abs() < 1e-5);

    let cmp = t.library.compare_before_after(&id).unwrap();
    assert_eq!(cmp.side_by_side.height(), cmp.heatmap.height());
    assert!(cmp.side_by_side.width() > cmp.heatmap.width());
}
