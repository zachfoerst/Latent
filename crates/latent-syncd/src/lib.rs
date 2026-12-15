//! Mac-side sync endpoint library: smart-preview generation from real originals, and
//! renders of synchronised edits (preview-size and full-resolution) for verification.
//!
//! The binary (`latent-syncd`) is a thin CLI over this and over `latent_sync`.

#![warn(clippy::all)]

pub mod bonjour;

use latent_app::Library;
use latent_color::exposure::analyse_default;
use latent_core::PhotoId;
use latent_edit::{EditParams, OutputSpace};
use latent_render::{decode_to_working_space, DecodeOptions};
use latent_smartpreview::SourceInfo;
use latent_sync::server_store::{NewAsset, ServerStore};
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Paths used by the endpoint.
#[derive(Clone, Debug)]
pub struct Paths {
    /// Catalog database.
    pub catalog: PathBuf,
    /// Catalog asset directory.
    pub assets: PathBuf,
    /// Sync state directory (`sync.sqlite`, `previews/`).
    pub state: PathBuf,
}

impl Default for Paths {
    fn default() -> Self {
        Paths {
            catalog: latent_app::default_catalog_path(),
            assets: latent_app::default_asset_dir(),
            state: latent_app::editing::default_sync_dir(&latent_app::default_catalog_path()),
        }
    }
}

impl Paths {
    /// `sync.sqlite`.
    pub fn store(&self) -> PathBuf {
        self.state.join("sync.sqlite")
    }
    /// Directory of generated `.lsp` files.
    pub fn previews(&self) -> PathBuf {
        self.state.join("previews")
    }
}

/// What a share produced.
#[derive(Clone, Debug)]
pub struct ShareReport {
    /// Asset id.
    pub asset_id: String,
    /// File name.
    pub file_name: String,
    /// Preview size.
    pub preview: (u32, u32),
    /// Original size.
    pub source: (u32, u32),
    /// `.lsp` bytes.
    pub bytes: u64,
    /// Decode time, ms.
    pub decode_ms: u128,
    /// Encode time, ms.
    pub encode_ms: u128,
    /// Reference white.
    pub reference_white: f32,
}

/// Build the smart preview for one original and return its bytes and report pieces.
pub fn build_smart_preview(path: &Path, asset_id: &str, long_edge: u32) -> Result<(Vec<u8>, ShareReport), String> {
    let t = Instant::now();
    // Same decode the desktop full-quality render uses, so the proxy carries the same light.
    let working = decode_to_working_space(path, &DecodeOptions::full_quality()).map_err(|e| e.to_string())?;
    let decode_ms = t.elapsed().as_millis();
    let stats = analyse_default(&working.image);
    let content_hash = latent_core::hash_file(path).map_err(|e| e.to_string())?;
    let m = &working.metadata;
    let info = SourceInfo {
        asset_id: asset_id.to_string(),
        reference_white: stats.reference_white,
        source_content_hash: content_hash.to_string(),
        source_file_name: path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        camera: m.camera(),
        lens: m.lens.clone(),
        iso: m.iso_speed,
        shutter_seconds: m.shutter_seconds,
        aperture: m.aperture,
        focal_length_mm: m.focal_length_mm,
        capture_time_unix: m.timestamp_unix,
        produced_by: format!("{} | {} | latent-syncd {}", working.decode_report.summary(), latent_color::WORKING_SPACE_VERSION, env!("CARGO_PKG_VERSION")),
        working_space: latent_color::WORKING_SPACE_NAME.into(),
        working_space_version: latent_color::WORKING_SPACE_VERSION.into(),
        mantissa_bits: 0, // v1 only; ignored for default v2
        as_shot_kelvin: working.as_shot_kelvin(),
        // Default is lossy log/Haar v2 (P3-7). Set LATENT_SMARTPREVIEW_FORCE_V1=1 for near-lossless v1.
        force_v1: std::env::var_os("LATENT_SMARTPREVIEW_FORCE_V1").is_some(),
        log_steps_per_stop: 0,
        detail_qstep: 0,
        dwt_levels: 0,
    };
    let t = Instant::now();
    let (w, h) = (working.image.width(), working.image.height());
    let bytes = latent_smartpreview::encode(working.image.data(), w, h, long_edge, &info).map_err(|e| e.to_string())?;
    let encode_ms = t.elapsed().as_millis();
    let meta = latent_smartpreview::read_metadata(&bytes).map_err(|e| e.to_string())?;
    let report = ShareReport {
        asset_id: asset_id.into(),
        file_name: info.source_file_name.clone(),
        preview: (meta.width, meta.height),
        source: (w, h),
        bytes: bytes.len() as u64,
        decode_ms,
        encode_ms,
        reference_white: stats.reference_white,
    };
    Ok((bytes, report))
}

/// Find a catalog photo by id or unique id prefix.
pub fn find_photo(lib: &Library, needle: &str) -> Result<latent_app::PhotoSummary, String> {
    let photos = lib.photos(latent_app::SortOrder::ImportOrderAsc).map_err(|e| e.to_string())?;
    if let Some(id) = PhotoId::parse(needle) {
        if let Some(p) = photos.iter().find(|p| p.photo_id == id) {
            return Ok(p.clone());
        }
    }
    let m: Vec<_> = photos.into_iter().filter(|p| p.photo_id.to_hex().starts_with(needle) || p.file_name == needle).collect();
    match m.len() {
        1 => Ok(m.into_iter().next().unwrap()),
        0 => Err(format!("no catalog photo matches `{needle}`")),
        n => Err(format!("{n} catalog photos match `{needle}`; use a longer id")),
    }
}

/// Generate a smart preview for a catalog photo and share it with paired devices.
pub fn share_photo(paths: &Paths, lib: &Library, needle: &str, long_edge: u32) -> Result<ShareReport, String> {
    let photo = find_photo(lib, needle)?;
    let id = photo.photo_id.to_hex();
    let (bytes, report) = build_smart_preview(&photo.path, &id, long_edge)?;
    latent_sync::create_state_dir(&paths.previews()).map_err(|e| e.to_string())?;
    let out = paths.previews().join(format!("{id}.lsp"));
    // Write-then-rename so a device never downloads a half-written preview.
    let tmp = out.with_extension("lsp.tmp");
    std::fs::write(&tmp, &bytes).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &out).map_err(|e| e.to_string())?;
    let keywords = lib.keywords(&photo.photo_id).unwrap_or_default();
    let mut store = ServerStore::open(&paths.store()).map_err(|e| e.to_string())?;
    store
        .share_asset(&NewAsset {
            asset_id: id,
            file_name: photo.file_name.clone(),
            camera: photo.camera.clone(),
            capture_time_unix: photo.captured_at_unix,
            preview_path: out,
            preview_hash: blake3::hash(&bytes).to_hex().to_string(),
            preview_size: bytes.len() as u64,
            preview_width: report.preview.0,
            preview_height: report.preview.1,
            source_width: report.source.0,
            source_height: report.source.1,
            session_id: lib.session_id().unwrap_or("").to_string(),
            session_name: lib.session_name().unwrap_or("").to_string(),
            folder: lib
                .session()
                .and_then(|s| latent_app::folder_of(&s.paths.root, &photo.path))
                .map(|f| f.wire_name().to_string())
                .unwrap_or_default(),
            rating: photo.rating,
            color_label: photo.color_label,
            pick_flag: photo.pick_flag,
            keywords,
        })
        .map_err(|e| e.to_string())?;
    Ok(report)
}

/// Render the synchronised edits of an asset on its smart preview (what the phone shows).
pub fn render_preview(lsp: &Path, params: &EditParams, max: u32) -> Result<latent_edit::Rendered, String> {
    let bytes = std::fs::read(lsp).map_err(|e| e.to_string())?;
    let sp = latent_smartpreview::decode(&bytes).map_err(|e| e.to_string())?;
    Ok(latent_edit::render(&sp.scene(), params, max, max, OutputSpace::Srgb))
}

/// Render the synchronised edits of an asset from its **original** at full resolution,
/// through the same edit kernel. This is the Mac-side proof that a phone edit lands on the
/// real RAW (spec §2 acceptance step 6), pending the desktop export path from phase 2.
pub fn render_full(original: &Path, params: &EditParams) -> Result<latent_edit::Rendered, String> {
    let working = decode_to_working_space(original, &DecodeOptions::full_quality()).map_err(|e| e.to_string())?;
    let rw = analyse_default(&working.image).reference_white;
    let scene = latent_edit::SceneImage { width: working.image.width(), height: working.image.height(), data: working.image.data(), reference_white: rw };
    Ok(latent_edit::render(&scene, params, u32::MAX, u32::MAX, OutputSpace::Srgb))
}

/// Write an RGBA render as an sRGB-tagged PNG.
pub fn write_png(path: &Path, r: &latent_edit::Rendered) -> Result<(), String> {
    let f = std::fs::File::create(path).map_err(|e| e.to_string())?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(f), r.width, r.height);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
    let mut w = enc.write_header().map_err(|e| e.to_string())?;
    w.write_image_data(&r.rgba).map_err(|e| e.to_string())?;
    Ok(())
}
