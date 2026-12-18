//! Disk I/O for `.latentpreset` files, user preset libraries, and `.cube`/`.3dl` LUTs (P4-4).

use std::fs;
use std::path::{Path, PathBuf};

use latent_core::error::{Error, Result};
use latent_edit::{builtin_presets, slugify_preset_id, EditPreset, Lut, LutColorSpace};

/// Load and strictly validate a `.cube` (1D or 3D) or `.3dl` (3D) LUT file from disk.
pub fn load_lut_file(path: &Path, color_space: LutColorSpace) -> Result<Lut> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let text = fs::read_to_string(path).map_err(|e| Error::io(path, e))?;
    match ext.as_str() {
        "cube" => Lut::parse_cube(&text, color_space)
            .map_err(|e| Error::engine(format!("LUT {}", path.display()), e.to_string())),
        "3dl" => Lut::parse_3dl(&text, color_space)
            .map_err(|e| Error::engine(format!("LUT {}", path.display()), e.to_string())),
        other => Err(Error::engine(
            format!("LUT {}", path.display()),
            format!("unsupported LUT extension `.{other}` (expected .cube or .3dl)"),
        )),
    }
}

/// Load and validate a single `.latentpreset` (JSON) file.
pub fn load_preset_file(path: &Path) -> Result<EditPreset> {
    let text = fs::read_to_string(path).map_err(|e| Error::io(path, e))?;
    EditPreset::from_json(&text)
        .map_err(|e| Error::engine(format!("preset {}", path.display()), e))
}

/// Write an [`EditPreset`] to disk as pretty-printed JSON.
pub fn save_preset_file(preset: &EditPreset, path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| Error::io(parent, e))?;
        }
    }
    let json = preset
        .to_json_pretty()
        .map_err(|e| Error::engine(format!("preset {}", path.display()), e))?;
    fs::write(path, json).map_err(|e| Error::io(path, e))
}

/// Default macOS user preset directory (`~/Library/Application Support/Latent/Presets`).
pub fn default_presets_dir() -> PathBuf {
    if let Ok(home) = std::env::var("HOME") {
        PathBuf::from(home)
            .join("Library")
            .join("Application Support")
            .join("Latent")
            .join("Presets")
    } else {
        PathBuf::from("Presets")
    }
}

/// Directory-backed preset store combining built-in presets with user-created/imported presets.
#[derive(Clone, Debug)]
pub struct PresetLibrary {
    dir: PathBuf,
}

impl PresetLibrary {
    /// Open (or create on write) a preset library rooted at `dir`.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        PresetLibrary { dir: dir.into() }
    }

    /// Root directory where user `.latentpreset` files are stored.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn path_for(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{}.latentpreset", slugify_preset_id(id)))
    }

    /// List all available presets: user presets first (sorted by ID), followed by built-ins
    /// not shadowed by a user preset of the same ID.
    pub fn list(&self) -> Result<Vec<EditPreset>> {
        let mut user: Vec<EditPreset> = Vec::new();
        if self.dir.exists() {
            let entries = fs::read_dir(&self.dir).map_err(|e| Error::io(&self.dir, e))?;
            for entry in entries {
                let entry = entry.map_err(|e| Error::io(&self.dir, e))?;
                let path = entry.path();
                let ext = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|s| s.to_ascii_lowercase())
                    .unwrap_or_default();
                if ext == "latentpreset" || ext == "json" {
                    if let Ok(p) = load_preset_file(&path) {
                        user.push(p);
                    }
                }
            }
        }
        user.sort_by(|a, b| a.id.cmp(&b.id));
        let mut all = user;
        for b in builtin_presets() {
            if !all.iter().any(|u| u.id.eq_ignore_ascii_case(&b.id)) {
                all.push(b);
            }
        }
        Ok(all)
    }

    /// Resolve a preset by ID (case-insensitive) or by file path on disk.
    pub fn resolve(&self, id_or_path: &str) -> Result<EditPreset> {
        let as_path = Path::new(id_or_path);
        if as_path.exists() && as_path.is_file() {
            return load_preset_file(as_path);
        }
        let all = self.list()?;
        all.into_iter()
            .find(|p| p.id.eq_ignore_ascii_case(id_or_path) || p.name.eq_ignore_ascii_case(id_or_path))
            .ok_or_else(|| {
                Error::engine(
                    "preset",
                    format!("preset `{id_or_path}` not found (run `latent preset list`)"),
                )
            })
    }

    /// Save (create or overwrite) a user preset inside the library directory.
    pub fn save(&self, preset: &EditPreset) -> Result<PathBuf> {
        let dest = self.path_for(&preset.id);
        save_preset_file(preset, &dest)?;
        Ok(dest)
    }

    /// Import an external `.latentpreset` file into the library (validating it first).
    pub fn import(&self, src_path: &Path) -> Result<(EditPreset, PathBuf)> {
        let preset = load_preset_file(src_path)?;
        let dest = self.save(&preset)?;
        Ok((preset, dest))
    }

    /// Export any preset (built-in or user) to `dest_path`.
    pub fn export(&self, id: &str, dest_path: &Path) -> Result<EditPreset> {
        let preset = self.resolve(id)?;
        save_preset_file(&preset, dest_path)?;
        Ok(preset)
    }

    /// Delete a user preset by ID. Built-in presets cannot be deleted.
    pub fn delete(&self, id: &str) -> Result<()> {
        let p = self.path_for(id);
        if !p.exists() {
            return Err(Error::engine(
                "preset delete",
                format!("no user preset `{id}` exists at {}", p.display()),
            ));
        }
        fs::remove_file(&p).map_err(|e| Error::io(&p, e))
    }
}
