//! `--highlight` reaches every path that decodes an original, and leaving it alone
//! changes nothing.
//!
//! The hashes in [`BASE_COMMIT_HASHES`] were recorded by running this test on commit
//! 9c7fa6f, before the setting was routed anywhere but `latent render`.

mod common;

use common::{write_fixture, TestLibrary};
use latent_app::{ExportFormat, ExportProfile, HighlightMode, RenderRequest, TiffDepth};
use latent_core::{hash_bytes, PhotoId};
use latent_dng_fixture::{Cfa, FixtureSpec, Pattern};
use latent_meta::ExportMetadataOptions;
use latent_render::recipe::{builtin_recipes, RecipeMetadataPolicy};

/// Red and blue are recorded well above the level where the white-balance step cuts them,
/// so the default decode and the reconstruction must disagree about this file.
fn bright_colour_spec() -> FixtureSpec {
    FixtureSpec {
        width: 256,
        height: 192,
        cfa: Cfa::Grbg,
        pattern: Pattern::HueSweep { max: 16383 },
        white_level: 16383,
        as_shot_neutral: [0.5, 1.0, 0.6],
        ..Default::default()
    }
}

fn hash(bytes: &[u8]) -> String {
    hash_bytes(bytes).as_hex()[..16].to_string()
}

/// An exported file with the creation time in its ICC profile header zeroed. Little CMS stamps
/// that when the profile is built, so it is the one field that differs between two runs.
fn exported(path: &std::path::Path) -> String {
    let mut bytes = std::fs::read(path).unwrap();
    // ICC header: 12 bytes of date and time at offset 24, then the signature at offset 36.
    let at = bytes.windows(4).position(|w| w == b"acsp").expect("an embedded ICC profile");
    bytes[at - 12..at].fill(0);
    hash(&bytes)
}

/// Every output the library can make from an original, by path name. All CPU: GPU output
/// depends on the adapter.
fn outputs(t: &mut TestLibrary) -> Vec<(&'static str, String)> {
    write_fixture(&t.photos(), "a.dng", bright_colour_spec());
    let report = t.import();
    let id: PhotoId = report.imported[0].photo_id;
    let source = t.photos().join("a.dng");
    let mut out = Vec::new();

    let thumb = t.library.thumbnail(&id).unwrap().expect("the fixture has no camera preview");
    out.push(("import thumbnail", hash(&thumb.bytes)));

    let mode = t.library.highlight_mode();
    let full = t.library.render(&id, &RenderRequest::default().with_highlight(mode)).unwrap();
    out.push(("full render", hash(full.image.data())));
    let preview = t.library.render(&id, &RenderRequest::preview().with_highlight(mode)).unwrap();
    out.push(("preview render", hash(preview.image.data())));

    let none = ExportMetadataOptions::strip_all();
    for (name, file, format) in [
        ("jpeg export", "a.jpg", ExportFormat::Jpeg { quality: 92 }),
        ("tiff export", "a.tif", ExportFormat::Tiff { bits: TiffDepth::Sixteen }),
    ] {
        let dest = t.dir.join(file);
        t.library
            .export_photo_with_profile(&id, &dest, format, ExportProfile::Srgb, none)
            .unwrap();
        out.push((name, exported(&dest)));
    }

    let mut recipe = builtin_recipes().remove(0);
    recipe.metadata_policy = RecipeMetadataPolicy::None;
    let dest = t.dir.join("recipe.out");
    t.library
        .export_file_with_recipe(&source, &dest, &Default::default(), None, &recipe)
        .unwrap();
    out.push(("recipe export", exported(&dest)));

    let batch = t.library.batch_export(&[id], &t.dir.join("batch"), &recipe, 1).unwrap();
    assert_eq!(batch.exported, 1);
    let latent_app::BatchExportOutcome::Exported(item) = &batch.items[0].outcome else {
        panic!("batch export failed")
    };
    out.push(("batch export", exported(&item.path)));

    t.library.share_photo(&id.to_hex(), 128).unwrap();
    let lsp = std::fs::read(find_lsp(&t.dir.path).expect("a shared preview file")).unwrap();
    let shared = latent_smartpreview::decode(&lsp).unwrap();
    let scene = shared.scene();
    let mut bytes: Vec<u8> = scene.data.iter().flat_map(|v| v.to_le_bytes()).collect();
    bytes.extend(scene.reference_white.to_le_bytes());
    out.push(("shared smart preview", hash(&bytes)));
    out
}

fn find_lsp(dir: &std::path::Path) -> Option<std::path::PathBuf> {
    std::fs::read_dir(dir).ok()?.flatten().find_map(|e| {
        let p = e.path();
        if p.is_dir() { find_lsp(&p) } else { p.extension().is_some_and(|x| x == "lsp").then_some(p) }
    })
}

const BASE_COMMIT_HASHES: [(&str, &str); 8] = [
    ("import thumbnail", "5ca13d5ed495a2dd"),
    ("full render", "7a6391a8fca13013"),
    ("preview render", "6b2a5e26fb59223a"),
    ("jpeg export", "9feed1b13a024dce"),
    ("tiff export", "5c58dff45f2e101f"),
    ("recipe export", "57704f9947167fa1"),
    ("batch export", "57704f9947167fa1"),
    ("shared smart preview", "917dcdc8a1445993"),
];

/// The hashes hold for the decoder build and CPU family they were recorded with. After a
/// LibRaw upgrade, record new ones from a commit whose default output is known to be right.
fn hashes_apply() -> bool {
    cfg!(all(target_os = "macos", target_arch = "aarch64"))
        && latent_app::libraw_version() == "0.22.3-Release"
}

#[test]
fn default_output_is_byte_identical_to_the_base_commit() {
    let mut t = TestLibrary::new("highlight-default");
    assert_eq!(t.library.highlight_mode(), HighlightMode::Clip);
    let got = outputs(&mut t);
    if !hashes_apply() {
        eprintln!("skipped: hashes recorded with LibRaw 0.22.3 on Apple silicon");
        return;
    }
    let got: Vec<_> = got.iter().map(|(n, h)| (*n, h.as_str())).collect();
    assert_eq!(got, BASE_COMMIT_HASHES);
}

#[test]
fn raw_reconstruction_reaches_every_output() {
    let mut plain = TestLibrary::new("highlight-plain");
    let mut raw = TestLibrary::new("highlight-raw");
    raw.library.set_highlight_mode(HighlightMode::RawReconstruct);
    for ((name, before), (_, after)) in outputs(&mut plain).iter().zip(&outputs(&mut raw)) {
        assert_ne!(before, after, "{name} ignored the highlight mode");
    }
}

#[test]
fn switching_back_restores_the_default_output() {
    let mut t = TestLibrary::new("highlight-switch");
    write_fixture(&t.photos(), "a.dng", bright_colour_spec());
    let id = t.import().imported[0].photo_id;
    let compare = |t: &TestLibrary| t.library.compare_before_after(&id).unwrap().side_by_side;
    let before = compare(&t);
    t.library.set_highlight_mode(HighlightMode::RawReconstruct);
    assert_ne!(compare(&t).data(), before.data(), "a cached default render was reused");
    t.library.set_highlight_mode(HighlightMode::Clip);
    assert_eq!(compare(&t).data(), before.data());
}
