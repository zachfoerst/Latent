//! `latent-syncd --highlight` changes smart previews and full renders; without it both are
//! byte-identical to commit 9c7fa6f, where the hashes below were recorded.

use latent_app::HighlightMode;
use latent_dng_fixture::{write_dng, Cfa, FixtureSpec, Pattern};
use latent_edit::EditParams;

fn fixture() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("latent-syncd-highlight-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("a.dng");
    // White balance gains of 2.0 and 1.7: red and blue hold data the default decode cuts.
    let spec = FixtureSpec {
        width: 256,
        height: 192,
        cfa: Cfa::Grbg,
        pattern: Pattern::HueSweep { max: 16383 },
        white_level: 16383,
        as_shot_neutral: [0.5, 1.0, 0.6],
        ..Default::default()
    };
    write_dng(&path, &spec).unwrap();
    path
}

fn hash(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex()[..16].to_string()
}

fn outputs(path: &std::path::Path, mode: HighlightMode) -> [String; 2] {
    let (lsp, _) = latent_syncd::build_smart_preview(path, &"ab".repeat(16), 128, mode).unwrap();
    let shared = latent_smartpreview::decode(&lsp).unwrap();
    let scene = shared.scene();
    let mut bytes: Vec<u8> = scene.data.iter().flat_map(|v| v.to_le_bytes()).collect();
    bytes.extend(scene.reference_white.to_le_bytes());
    let full = latent_syncd::render_full(path, &EditParams::default(), mode).unwrap();
    [hash(&bytes), hash(&full.rgba)]
}

#[test]
fn only_the_flag_changes_smart_previews_and_full_renders() {
    let path = fixture();
    let default = outputs(&path, HighlightMode::default());
    let raw = outputs(&path, HighlightMode::RawReconstruct);
    assert_ne!(default[0], raw[0], "smart preview ignored the highlight mode");
    assert_ne!(default[1], raw[1], "full render ignored the highlight mode");
    // Same conditions as the recorded hashes in latent-app's highlight_routing test.
    if cfg!(all(target_os = "macos", target_arch = "aarch64"))
        && latent_app::libraw_version() == "0.22.3-Release"
    {
        assert_eq!(default, ["917dcdc8a1445993", "6a2264b74b476452"]);
    }
}
