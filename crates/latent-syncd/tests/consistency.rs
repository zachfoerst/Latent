//! Mobile/desktop rendering consistency (spec §2 acceptance step 6, measured on fixtures).
//!
//! 1. The pure-Rust output encoding used on iOS agrees with Little CMS (the desktop display
//!    path) for sRGB, within one 8-bit level.
//! 2. A render of a smart preview (decoded → half-float → encoded → decoded) agrees with a
//!    render of the full-resolution original with the same edits, at the same output size.

use latent_color::display::{DisplayPrecision, DisplayProfile};
use latent_color::{ExposureMode, RenderIntent};
use latent_dng_fixture::{write_dng, FixtureSpec, Pattern};
use latent_edit::{Crop, EditParams, OutputSpace, SceneImage};
use latent_render::{decode_to_working_space, DecodeOptions};
use latent_smartpreview::SourceInfo;

fn fixture(name: &str, pattern: Pattern, w: usize, h: usize) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("latent-syncd-consistency-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let p = dir.join(name);
    write_dng(&p, &FixtureSpec { width: w, height: h, pattern, ..Default::default() }).unwrap();
    p
}

fn max_diff(a: &[u8], b_rgb: &[u8]) -> (u8, f64) {
    let mut worst = 0u8;
    let mut sum = 0u64;
    let mut n = 0u64;
    for (pa, pb) in a.chunks(4).zip(b_rgb.chunks(3)) {
        for c in 0..3 {
            let d = pa[c].abs_diff(pb[c]);
            worst = worst.max(d);
            sum += d as u64;
            n += 1;
        }
    }
    (worst, sum as f64 / n as f64)
}

#[test]
fn ios_output_encoding_matches_little_cms_srgb() {
    let path = fixture("hue.dng", Pattern::HueSweep { max: 15000 }, 256, 192);
    let w = decode_to_working_space(&path, &DecodeOptions::full_quality()).unwrap();
    let rw = latent_color::exposure::analyse_default(&w.image).reference_white;
    for ev in [0.0f32, 1.0, -1.5] {
        let mut hsl = latent_edit::HslAdjustments::default();
        hsl.blue = latent_edit::HslBand { hue: -10.0, saturation: 20.0, luminance: -5.0 };
        let mut curves = latent_edit::ToneCurve::default();
        curves.luma = latent_edit::CurveChannel::from_points(&[[0.0, 0.0], [0.3, 0.25], [0.7, 0.76], [1.0, 1.0]]);
        let params = EditParams {
            look: latent_edit::Look::Portrait,
            exposure: ev, temperature: 18.0, tint: -7.5, contrast: 12.0,
            highlights: -30.0, shadows: 25.0, whites: 10.0, blacks: -10.0,
            levels: latent_edit::Levels { black: 0.02, gamma: 1.05, white: 0.98 },
            curves,
            hsl,
            saturation: 24.0,
            clarity: 15.0,
            sharpen_amount: 40.0,
            sharpen_radius: 1.0,
            sharpen_threshold: 2.0,
            luma_nr: 10.0,
            chroma_nr: 15.0,
            optics: latent_edit::OpticsParams {
                distortion: 12.0,
                vignette: 25.0,
                vignette_midpoint: 48.0,
                ca_red: -4.0,
                ca_blue: 3.0,
                defringe_purple: 20.0,
                ..Default::default()
            },
            crop: Crop { x: 0.25, y: 0.25, w: 0.5, h: 0.5 },
        };
        let desktop = latent_render::render_scene_with_edits(
            &w.image, &DisplayProfile::srgb_fallback(), &params, ExposureMode::Auto,
            RenderIntent::RelativeColorimetric, DisplayPrecision::High,
        ).unwrap().image;
        let scene = SceneImage { width: w.image.width(), height: w.image.height(), data: w.image.data(), reference_white: rw };
        let mobile = latent_edit::render(&scene, &params, 10_000, 10_000, OutputSpace::Srgb);
        assert_eq!((mobile.width, mobile.height), (desktop.width(), desktop.height()));
        let (worst, mean) = max_diff(&mobile.rgba, desktop.data());
        println!("ev {ev:+}: worst {worst} levels, mean {mean:.4}");
        assert!(worst <= 1, "ev {ev}: worst difference {worst} levels (mean {mean:.4})");
    }
}

fn preview_vs_full(force_v1: bool, mean_limit: f64, worst_limit: u8) {
    let tag = if force_v1 { "v1" } else { "v2" };
    let path = fixture(
        &format!("hue-large-{tag}.dng"),
        Pattern::HueSweep { max: 15000 },
        1600,
        1200,
    );
    let w = decode_to_working_space(&path, &DecodeOptions::full_quality()).unwrap();
    let rw = latent_color::exposure::analyse_default(&w.image).reference_white;
    let info = SourceInfo {
        asset_id: "ab".repeat(16),
        reference_white: rw,
        force_v1,
        ..Default::default()
    };
    let lsp = latent_smartpreview::encode(w.image.data(), w.image.width(), w.image.height(), 400, &info).unwrap();
    let sp = latent_smartpreview::decode(&lsp).unwrap();
    assert_eq!((sp.meta.width, sp.meta.height), (400, 300));
    if force_v1 {
        assert_eq!(sp.meta.encoding, latent_smartpreview::ENCODING_V1);
    } else {
        assert_eq!(sp.meta.encoding, latent_smartpreview::ENCODING_V2);
    }
    let full = SceneImage {
        width: w.image.width(),
        height: w.image.height(),
        data: w.image.data(),
        reference_white: rw,
    };
    let edits = [
        EditParams::default(),
        EditParams { exposure: 1.3, temperature: 35.0, tint: -12.0, ..Default::default() },
        EditParams { exposure: -2.0, contrast: 40.0, saturation: -50.0, ..Default::default() },
        EditParams { crop: Crop { x: 0.25, y: 0.2, w: 0.5, h: 0.5 }, exposure: 0.5, ..Default::default() },
    ];
    for p in edits {
        let a = latent_edit::render(&sp.scene(), &p, 400, 400, OutputSpace::Srgb);
        let b = latent_edit::render(&full, &p, a.width, a.height, OutputSpace::Srgb);
        assert_eq!((a.width, a.height), (b.width, b.height));
        let rgb_b: Vec<u8> = b.rgba.chunks(4).flat_map(|px| [px[0], px[1], px[2]]).collect();
        let (worst, mean) = max_diff(&a.rgba, &rgb_b);
        println!("{tag} {}: preview vs full worst {worst}, mean {mean:.4}", p.to_json());
        assert!(
            mean < mean_limit && worst <= worst_limit,
            "{tag} {p:?}: worst {worst}, mean {mean} (limits mean<{mean_limit}, worst<={worst_limit})"
        );
    }
}

#[test]
fn smart_preview_v1_render_matches_full_resolution_render() {
    // Near-lossless v1: worst case is a saturated hue whose smallest channel is near zero after
    // the WB matrix; 8-bit-mantissa rounding becomes a few levels where sRGB's slope near black
    // is steepest. Measured: worst 6, mean < 0.05.
    preview_vs_full(true, 0.25, 8);
}

#[test]
fn smart_preview_render_matches_full_resolution_render() {
    // Default lossy v2 (signed log₂ + Haar). Log quantisation dominates; measured on this
    // hue-sweep fixture: mean typically < 0.3, worst ≤ ~12.
    preview_vs_full(false, 0.5, 16);
}
