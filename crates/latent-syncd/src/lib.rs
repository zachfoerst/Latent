//! Mac-side sync endpoint library: smart-preview generation from real originals, and
//! renders of synchronised edits (preview-size and full-resolution) for verification.
//!
//! Share / unshare / pairing / conflict administration lives in [`latent_app::Library`]
//! (`sync_admin`); this crate keeps preview render helpers and the Bonjour/serve wiring
//! used by the `latent-syncd` binary.

#![warn(clippy::all)]

pub mod bonjour;

use latent_app::Library;
use latent_color::exposure::analyse_default;
use latent_core::PhotoId;
use latent_edit::{EditParams, OutputSpace};
use latent_render::{decode_to_working_space, DecodeOptions};
use std::path::{Path, PathBuf};

pub use latent_app::{ShareReport, DEFAULT_LONG_EDGE};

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

/// Find a catalog photo by id or unique id prefix.
pub fn find_photo(lib: &Library, needle: &str) -> Result<latent_app::PhotoSummary, String> {
    let photos = lib.photos(latent_app::SortOrder::ImportOrderAsc).map_err(|e| e.to_string())?;
    if let Some(id) = PhotoId::parse(needle) {
        if let Some(p) = photos.iter().find(|p| p.photo_id == id) {
            return Ok(p.clone());
        }
    }
    let m: Vec<_> = photos
        .into_iter()
        .filter(|p| p.photo_id.to_hex().starts_with(needle) || p.file_name == needle)
        .collect();
    match m.len() {
        1 => Ok(m.into_iter().next().unwrap()),
        0 => Err(format!("no catalog photo matches `{needle}`")),
        n => Err(format!("{n} catalog photos match `{needle}`; use a longer id")),
    }
}

/// Generate a smart preview for a catalog photo and share it with paired devices.
pub fn share_photo(paths: &Paths, lib: &mut Library, needle: &str, long_edge: u32) -> Result<ShareReport, String> {
    let _ = paths; // catalog/state already bound into `lib`'s edit store
    let photo = find_photo(lib, needle)?;
    lib.share_photo(&photo.photo_id, long_edge).map_err(|e| e.to_string())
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
    let scene = latent_edit::SceneImage {
        width: working.image.width(),
        height: working.image.height(),
        data: working.image.data(),
        reference_white: rw,
    };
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
