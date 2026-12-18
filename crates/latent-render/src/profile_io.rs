//! Loading and saving camera input profiles (`.json` AP1 calibration profiles and
//! `.icc`/`.icm` input profiles passed to LibRaw).

use std::fs;
use std::path::{Path, PathBuf};

use latent_color::{CameraProfile, CameraProfileSource, IccProfile, ProfileSource};
use latent_core::error::{Error, Result};
use serde::{Deserialize, Serialize};

/// A validated camera profile ready to pass into the decode/working-space stage.
#[derive(Clone, Debug)]
pub enum CameraProfileFile {
    /// External ICC/ICM camera input profile handed to LibRaw (`-p`).
    Icc(PathBuf),
    /// Calibrated scene-linear AP1 3×3 colour correction profile loaded from JSON.
    CalibratedJson(CameraProfile),
}

impl CameraProfileFile {
    /// Short display label for reports and CLI diagnostics.
    pub fn label(&self) -> String {
        match self {
            CameraProfileFile::Icc(p) => format!("ICC input profile ({})", p.display()),
            CameraProfileFile::CalibratedJson(c) => format!("AP1 camera profile ({})", c.name),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct CameraProfileJson {
    #[serde(default = "default_schema")]
    schema: String,
    name: String,
    #[serde(default)]
    make: String,
    #[serde(default)]
    model: String,
    ap1_matrix: [[f64; 3]; 3],
    #[serde(default)]
    exposure_offset_ev: f32,
}

fn default_schema() -> String {
    "latent-camera-profile/v1".to_string()
}

/// Load and validate a camera profile from disk.
///
/// Dispatches by file extension:
/// - `.icc` / `.icm`: validated via Little CMS (`IccProfile::from_file`) and handed to LibRaw.
/// - `.json`: parsed as `latent-camera-profile/v1` and validated for invertibility and
///   neutral-grey preservation.
pub fn load_camera_profile(path: &Path) -> Result<CameraProfileFile> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    match ext.as_str() {
        "icc" | "icm" => {
            // Validate the ICC profile header/tags through Little CMS before handing the
            // path to LibRaw so corrupt profiles fail with a clear error.
            let bytes = fs::read(path).map_err(|e| Error::io(path, e))?;
            let _ = IccProfile::from_icc(bytes, ProfileSource::Explicit)?;
            Ok(CameraProfileFile::Icc(path.to_path_buf()))
        }
        "json" => {
            let text = fs::read_to_string(path).map_err(|e| Error::io(path, e))?;
            let raw: CameraProfileJson = serde_json::from_str(&text).map_err(|e| {
                Error::engine(
                    format!("camera profile {}", path.display()),
                    format!("invalid JSON camera profile: {e}"),
                )
            })?;
            let profile = CameraProfile::validated(
                raw.name,
                raw.make,
                raw.model,
                raw.ap1_matrix,
                raw.exposure_offset_ev,
                CameraProfileSource::CustomJson(path.to_path_buf()),
            )?;
            Ok(CameraProfileFile::CalibratedJson(profile))
        }
        other => Err(Error::engine(
            format!("camera profile {}", path.display()),
            format!("unsupported camera profile extension `.{other}` (expected .icc, .icm, or .json)"),
        )),
    }
}

/// Save a calibrated AP1 [`CameraProfile`] as `latent-camera-profile/v1` JSON.
pub fn save_camera_profile_json(profile: &CameraProfile, path: &Path) -> Result<()> {
    let payload = CameraProfileJson {
        schema: default_schema(),
        name: profile.name.clone(),
        make: profile.make.clone(),
        model: profile.model.clone(),
        ap1_matrix: [
            profile.ap1_matrix.row(0),
            profile.ap1_matrix.row(1),
            profile.ap1_matrix.row(2),
        ],
        exposure_offset_ev: profile.exposure_offset_ev,
    };
    let json = serde_json::to_string_pretty(&payload).map_err(|e| {
        Error::engine(
            format!("save camera profile {}", path.display()),
            format!("JSON serialization failed: {e}"),
        )
    })?;
    fs::write(path, json).map_err(|e| Error::io(path, e))
}

/// Load a custom lens profile (`latent-lens-profile/v1` JSON) from disk.
pub fn load_lens_profile(path: &Path) -> Result<latent_edit::LensProfile> {
    let text = fs::read_to_string(path).map_err(|e| Error::io(path, e))?;
    let mut profile: latent_edit::LensProfile = serde_json::from_str(&text).map_err(|e| {
        Error::engine(
            format!("lens profile {}", path.display()),
            format!("invalid JSON lens profile: {e}"),
        )
    })?;
    if profile.stops.is_empty() {
        return Err(Error::engine(
            format!("lens profile {}", path.display()),
            "lens profile must contain at least one focal stop",
        ));
    }
    for s in &mut profile.stops {
        s.optics = s.optics.sanitised();
    }
    Ok(profile)
}

/// Save a [`latent_edit::LensProfile`] to disk as pretty-printed JSON.
pub fn save_lens_profile(profile: &latent_edit::LensProfile, path: &Path) -> Result<()> {
    let json = serde_json::to_string_pretty(profile).map_err(|e| {
        Error::engine(
            format!("save lens profile {}", path.display()),
            format!("JSON serialization failed: {e}"),
        )
    })?;
    fs::write(path, json).map_err(|e| Error::io(path, e))
}
