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
use latent_app::{CropRect, EditState, ExportFormat, RenderRequest, TiffDepth};
use latent_color::ExposureMode;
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
                edits_override: Some(EditState::identity()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(plain.image, with_identity.image);
    assert!(
        plain.report.edits.is_identity(),
        "the report must say no edits were applied: {}",
        plain.report.edits.describe()
    );
}

#[test]
fn exposure_edits_persist_and_change_the_render() {
    let mut t = TestLibrary::new("exposure-edit");
    let id = import_one(&mut t, "a.dng");

    let request = |stops: f32| RenderRequest {
        exposure_mode: ExposureMode::Fixed(1.0),
        edits_override: Some(EditState {
            exposure_stops: stops,
            ..EditState::identity()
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
            &EditState {
                exposure_stops: 1.0,
                ..EditState::identity()
            },
        )
        .unwrap();
    let dir = t.dir.path.clone();
    let reopened = latent_app::Library::open(&dir.join("test.latent"), &dir.join("assets"), None)
        .expect("reopens");
    assert_eq!(reopened.edit(&id).unwrap().exposure_stops, 1.0);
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
                    edits_override: Some(EditState {
                        temperature: temp,
                        tint,
                        ..EditState::identity()
                    }),
                    ..Default::default()
                },
            )
            .unwrap()
    };
    let neutral = channel_means(&render(&t, 0.0, 0.0).image);
    let warm = channel_means(&render(&t, 0.8, 0.0).image);
    let cool = channel_means(&render(&t, -0.8, 0.0).image);
    let magenta = channel_means(&render(&t, 0.0, 0.8).image);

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
fn saturation_minus_one_produces_a_monochrome_render() {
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
                edits_override: Some(EditState {
                    saturation: -1.0,
                    ..EditState::identity()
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
        "saturation -1 must be monochrome; worst channel spread {worst}"
    );

    let vivid = t
        .library
        .render(
            &id,
            &RenderRequest {
                exposure_mode: ExposureMode::Fixed(1.0),
                edits_override: Some(EditState {
                    saturation: 0.6,
                    ..EditState::identity()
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
                    edits_override: Some(EditState {
                        contrast,
                        ..EditState::identity()
                    }),
                    ..Default::default()
                },
            )
            .unwrap()
    };
    let flat = render(&mut t, 0.0);
    let punchy = render(&mut t, 0.7);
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
        .set_edit(&id, &EditState { contrast: 0.7, ..EditState::identity() })
        .unwrap();
    let revision = t.library.reset_edit(&id).unwrap();
    assert!(revision >= 2);
    assert!(t.library.edit(&id).unwrap().is_identity());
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
                edits_override: Some(EditState {
                    crop: CropRect { x: 0.25, y: 0.25, width: 0.5, height: 0.5 },
                    crop_enabled: true,
                    ..EditState::identity()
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
            &EditState {
                crop: CropRect { x: 0.25, y: 0.25, width: 0.5, height: 0.5 },
                crop_enabled: true,
                ..EditState::identity()
            },
        )
        .unwrap();
    let stored = t.library.render(&id, &RenderRequest::default()).unwrap();
    assert_eq!(stored.image, cropped.image);

    // Switching the crop off keeps the rectangle but stops applying it.
    let mut state = t.library.edit(&id).unwrap();
    state.crop_enabled = false;
    t.library.set_edit(&id, &state).unwrap();
    let off = t.library.render(&id, &RenderRequest::default()).unwrap();
    assert_eq!(off.image.width(), full.image.width());
    assert_eq!(t.library.edit(&id).unwrap().crop.width, 0.5, "the parked crop must survive");
}

#[test]
fn undo_and_redo_walk_the_persisted_history() {
    let mut t = TestLibrary::new("undo-redo");
    let id = import_one(&mut t, "a.dng");

    assert!(t.library.undo(&id).unwrap().is_none(), "nothing to undo yet");
    let pos = t.library.edit_position(&id).unwrap();
    assert!(!pos.can_undo() && !pos.can_redo());

    t.library
        .set_edit(&id, &EditState { exposure_stops: 1.0, ..EditState::identity() })
        .unwrap();
    t.library
        .set_edit(&id, &EditState { exposure_stops: 2.0, ..EditState::identity() })
        .unwrap();
    assert_eq!(t.library.edit(&id).unwrap().exposure_stops, 2.0);

    let undone = t.library.undo(&id).unwrap().expect("undo works");
    assert_eq!(undone.exposure_stops, 1.0);
    assert_eq!(t.library.edit(&id).unwrap().exposure_stops, 1.0);

    let undone = t.library.undo(&id).unwrap().expect("second undo works");
    assert!(undone.is_identity(), "undoing the first edit returns to identity");
    assert!(t.library.undo(&id).unwrap().is_none(), "cannot undo past identity");

    let redone = t.library.redo(&id).unwrap().expect("redo works");
    assert_eq!(redone.exposure_stops, 1.0);
    let redone = t.library.redo(&id).unwrap().expect("second redo works");
    assert_eq!(redone.exposure_stops, 2.0);
    assert!(t.library.redo(&id).unwrap().is_none(), "cannot redo past the newest state");

    // Editing after an undo discards the forward history.
    t.library.undo(&id).unwrap();
    t.library
        .set_edit(&id, &EditState { contrast: 0.5, ..EditState::identity() })
        .unwrap();
    assert!(t.library.redo(&id).unwrap().is_none(), "redo must be gone after a new edit");
    let history = t.library.edit_history(&id).unwrap();
    assert_eq!(history.len(), 2, "history: +1 stop, then contrast");
    assert_eq!(history[1].state.contrast, 0.5);
}

#[test]
fn undo_and_redo_survive_reopening_the_library() {
    let mut t = TestLibrary::new("undo-redo-reopen");
    let id = import_one(&mut t, "a.dng");
    t.library
        .set_edit(&id, &EditState { exposure_stops: 1.0, ..EditState::identity() })
        .unwrap();
    t.library
        .set_edit(&id, &EditState { exposure_stops: 2.0, ..EditState::identity() })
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
    assert_eq!(redone.exposure_stops, 2.0);
    assert_eq!(session2.edit(&id).unwrap().exposure_stops, 2.0);
}

#[test]
fn a_commit_after_an_undo_in_a_new_session_discards_the_forward_history() {
    let mut t = TestLibrary::new("undo-truncate-reopen");
    let id = import_one(&mut t, "a.dng");
    t.library
        .set_edit(&id, &EditState { exposure_stops: 1.0, ..EditState::identity() })
        .unwrap();
    t.library
        .set_edit(&id, &EditState { exposure_stops: 2.0, ..EditState::identity() })
        .unwrap();
    t.library.undo(&id).unwrap().expect("undo to +1 stop");

    let dir = t.dir.path.clone();
    let mut session2 =
        latent_app::Library::open(&dir.join("test.latent"), &dir.join("assets"), None)
            .expect("reopens");
    session2
        .set_edit(&id, &EditState { contrast: 0.5, ..EditState::identity() })
        .unwrap();

    let history = session2.edit_history(&id).unwrap();
    assert_eq!(history.len(), 2, "the undone +2 stop state must be gone");
    assert_eq!(history[0].state.exposure_stops, 1.0);
    assert_eq!(history[1].state.contrast, 0.5);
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
        .set_edit(&id, &EditState { exposure_stops: 1.5, ..EditState::identity() })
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
    assert!(after.report.edits.exposure_stops > 0.0);
    assert!(before.report.edits.is_identity());
}

#[test]
fn an_edit_override_does_not_write_to_the_catalog() {
    let mut t = TestLibrary::new("override-no-write");
    let id = import_one(&mut t, "a.dng");
    t.library
        .render(
            &id,
            &RenderRequest {
                edits_override: Some(EditState { contrast: 0.9, ..EditState::identity() }),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(
        t.library.edit(&id).unwrap().is_identity(),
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
            &EditState {
                exposure_stops: 1.0,
                crop: CropRect { x: 0.0, y: 0.0, width: 0.5, height: 0.5 },
                crop_enabled: true,
                ..EditState::identity()
            },
        )
        .unwrap();
    let dest = t.dir.join("edited.tif");
    let out = t
        .library
        .export_photo(&id, &dest, ExportFormat::Tiff { bits: TiffDepth::Eight })
        .unwrap();
    let full = t.library.render(&id, &RenderRequest {
        edits_override: Some(EditState {
            exposure_stops: 1.0,
            ..EditState::identity()
        }),
        ..Default::default()
    }).unwrap();
    assert_eq!(out.width, full.image.width() / 2, "the stored crop must apply to exports");
    assert_eq!(out.edits.exposure_stops, 1.0);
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
