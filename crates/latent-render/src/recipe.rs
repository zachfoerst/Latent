//! Export recipes (`latent-export-recipe/v1`): output profile, container & bit depth,
//! resize, output sharpening, text watermark, filename template, metadata & conflict policy (P4-5).

use std::fs;
use std::path::{Path, PathBuf};

use latent_color::ExportProfile;
use latent_core::error::{Error, Result};
use latent_core::image::ImageRgb8;
use latent_edit::slugify_preset_id;
use latent_meta::ExportMetadataOptions;
use serde::{Deserialize, Serialize};

use crate::export::{ExportFormat, TiffDepth};

/// Schema identifier written into every serialised `.latentrecipe` JSON file.
pub const RECIPE_SCHEMA: &str = "latent-export-recipe/v1";

/// Container format and bit depth for an export recipe.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "format", rename_all = "kebab-case")]
pub enum RecipeContainer {
    /// Baseline JPEG with quality 1..=100.
    Jpeg {
        /// JPEG quality (`1..=100`, default 92).
        quality: u8,
    },
    /// Uncompressed 8-bit TIFF.
    Tiff8,
    /// Uncompressed 16-bit TIFF.
    Tiff16,
}

impl Default for RecipeContainer {
    fn default() -> Self {
        RecipeContainer::Jpeg { quality: 92 }
    }
}

impl RecipeContainer {
    /// Convert to [`ExportFormat`].
    pub fn to_export_format(self) -> ExportFormat {
        match self {
            RecipeContainer::Jpeg { quality } => ExportFormat::Jpeg {
                quality: quality.clamp(1, 100),
            },
            RecipeContainer::Tiff8 => ExportFormat::Tiff { bits: TiffDepth::Eight },
            RecipeContainer::Tiff16 => ExportFormat::Tiff { bits: TiffDepth::Sixteen },
        }
    }

    /// Output file extension without leading dot.
    pub fn extension(self) -> &'static str {
        self.to_export_format().extension()
    }
}

/// Output ICC colour profile choice in an export recipe.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RecipeColorProfile {
    /// Standard sRGB (default for web/general delivery).
    #[default]
    Srgb,
    /// Display P3 wide gamut.
    DisplayP3,
    /// Adobe RGB (1998) for print workflows.
    AdobeRgb,
    /// ProPhoto RGB wide archival gamut.
    ProPhotoRgb,
}

impl RecipeColorProfile {
    /// Convert to [`ExportProfile`].
    pub fn to_export_profile(self) -> ExportProfile {
        match self {
            RecipeColorProfile::Srgb => ExportProfile::Srgb,
            RecipeColorProfile::DisplayP3 => ExportProfile::DisplayP3,
            RecipeColorProfile::AdobeRgb => ExportProfile::AdobeRgb,
            RecipeColorProfile::ProPhotoRgb => ExportProfile::ProPhotoRgb,
        }
    }
}

/// Resize constraint applied after full-resolution render and before output sharpening.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "kebab-case")]
pub enum ResizeSpec {
    /// Export at full rendered resolution (no resize).
    #[default]
    None,
    /// Constrain the longest edge to `px`.
    LongEdge {
        /// Target longest edge in pixels.
        px: u32,
        /// Allow upscaling smaller images (default `false`).
        #[serde(default)]
        allow_upscale: bool,
    },
    /// Constrain the shortest edge to `px`.
    ShortEdge {
        /// Target shortest edge in pixels.
        px: u32,
        /// Allow upscaling smaller images (default `false`).
        #[serde(default)]
        allow_upscale: bool,
    },
    /// Fit inside `max_width × max_height` preserving aspect ratio.
    FitBox {
        /// Maximum width in pixels.
        max_width: u32,
        /// Maximum height in pixels.
        max_height: u32,
        /// Allow upscaling smaller images (default `false`).
        #[serde(default)]
        allow_upscale: bool,
    },
    /// Uniform percentage scale (`1..=400`).
    ScalePercent {
        /// Scale percentage (e.g. `50.0` for half dimensions).
        percent: f32,
    },
}

impl ResizeSpec {
    /// Compute target `(width, height)` for an image of `(src_w, src_h)`.
    pub fn target_dimensions(self, src_w: u32, src_h: u32) -> (u32, u32) {
        if src_w == 0 || src_h == 0 {
            return (src_w, src_h);
        }
        let wf = f64::from(src_w);
        let hf = f64::from(src_h);
        let scale = match self {
            ResizeSpec::None => 1.0,
            ResizeSpec::LongEdge { px, allow_upscale } => {
                if px == 0 {
                    1.0
                } else {
                    let s = f64::from(px) / wf.max(hf);
                    if allow_upscale { s } else { s.min(1.0) }
                }
            }
            ResizeSpec::ShortEdge { px, allow_upscale } => {
                if px == 0 {
                    1.0
                } else {
                    let s = f64::from(px) / wf.min(hf);
                    if allow_upscale { s } else { s.min(1.0) }
                }
            }
            ResizeSpec::FitBox {
                max_width,
                max_height,
                allow_upscale,
            } => {
                if max_width == 0 || max_height == 0 {
                    1.0
                } else {
                    let s = (f64::from(max_width) / wf).min(f64::from(max_height) / hf);
                    if allow_upscale { s } else { s.min(1.0) }
                }
            }
            ResizeSpec::ScalePercent { percent } => {
                if !percent.is_finite() || percent <= 0.0 {
                    1.0
                } else {
                    f64::from(percent.clamp(1.0, 400.0)) / 100.0
                }
            }
        };
        if (scale - 1.0).abs() < 1e-6 {
            return (src_w, src_h);
        }
        let tw = (wf * scale).round().max(1.0) as u32;
        let th = (hf * scale).round().max(1.0) as u32;
        (tw, th)
    }
}

/// Post-resize output sharpening (luminance unsharp mask tailored to delivery pixel size).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OutputSharpening {
    /// Amount (`0..=100`, `0` disables output sharpening).
    pub amount: f32,
    /// Gaussian radius in pixels (`0.4..=2.5`, default `0.8`).
    pub radius: f32,
    /// Minimum 8-bit luma difference before sharpening triggers (`0..=20`, default `2`).
    pub threshold: u8,
}

impl Default for OutputSharpening {
    fn default() -> Self {
        OutputSharpening {
            amount: 0.0,
            radius: 0.8,
            threshold: 2,
        }
    }
}

/// Watermark anchor corner/centre.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WatermarkPosition {
    /// Bottom-right corner (default).
    #[default]
    BottomRight,
    /// Bottom-left corner.
    BottomLeft,
    /// Top-right corner.
    TopRight,
    /// Top-left corner.
    TopLeft,
    /// Centred on the frame.
    Center,
}

/// Deterministic text watermark overlay rendered directly onto the exported pixels.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WatermarkSpec {
    /// Text string to draw (ASCII printable characters; unsupported chars render as spaces).
    pub text: String,
    /// Anchor position on the image.
    pub position: WatermarkPosition,
    /// Opacity (`0.0..=1.0`, default `0.45`).
    pub opacity: f32,
    /// Edge margin as a percentage of the short edge (`0.0..=20.0`, default `3.0`).
    pub margin_pct: f32,
    /// Glyph height as a percentage of the short edge (`1.0..=15.0`, default `3.5`).
    pub size_pct: f32,
}

impl Default for WatermarkSpec {
    fn default() -> Self {
        WatermarkSpec {
            text: String::new(),
            position: WatermarkPosition::BottomRight,
            opacity: 0.45,
            margin_pct: 3.0,
            size_pct: 3.5,
        }
    }
}

/// Metadata embedding policy in an export recipe.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RecipeMetadataPolicy {
    /// Preserve EXIF, GPS, IPTC, copyright and XMP (default per spec §7).
    #[default]
    All,
    /// Preserve EXIF, IPTC and copyright, strip GPS/location coordinates.
    NoLocation,
    /// Embed copyright/creator notices only.
    CopyrightOnly,
    /// Strip all metadata (ICC colour profile is still embedded).
    None,
}

impl RecipeMetadataPolicy {
    /// Convert to [`ExportMetadataOptions`].
    pub fn to_metadata_options(self) -> ExportMetadataOptions {
        match self {
            RecipeMetadataPolicy::All => ExportMetadataOptions::all(),
            RecipeMetadataPolicy::NoLocation => ExportMetadataOptions::no_location(),
            RecipeMetadataPolicy::CopyrightOnly => ExportMetadataOptions::copyright_only(),
            RecipeMetadataPolicy::None => ExportMetadataOptions::strip_all(),
        }
    }
}

/// How batch export handles an existing file at the computed output path.
///
/// Overwriting a source RAW file is **always** refused regardless of policy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExportConflictPolicy {
    /// Record an error for the colliding item without overwriting (default).
    #[default]
    Fail,
    /// Leave the existing file untouched and skip the item.
    Skip,
    /// Append `_001`, `_002`, … until a free filename is found.
    AutoSuffix,
    /// Atomically replace an existing non-RAW output file.
    Overwrite,
}

impl ExportConflictPolicy {
    /// Parse a CLI policy name.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "fail" => Some(ExportConflictPolicy::Fail),
            "skip" => Some(ExportConflictPolicy::Skip),
            "auto-suffix" | "suffix" | "rename" => Some(ExportConflictPolicy::AutoSuffix),
            "overwrite" | "replace" => Some(ExportConflictPolicy::Overwrite),
            _ => None,
        }
    }
}

/// A complete, reusable export recipe (`latent-export-recipe/v1`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExportRecipe {
    /// Schema identifier (`latent-export-recipe/v1`).
    pub schema: String,
    /// Stable slug ID (e.g. `"web-srgb-2048"`).
    pub id: String,
    /// Human-readable recipe name.
    pub name: String,
    /// Short description.
    pub description: String,
    /// Output container and bit depth.
    pub container: RecipeContainer,
    /// Output ICC colour profile.
    pub profile: RecipeColorProfile,
    /// Optional delivery resize specification.
    pub resize: ResizeSpec,
    /// Post-resize luminance output sharpening.
    pub sharpen: OutputSharpening,
    /// Optional text watermark.
    pub watermark: Option<WatermarkSpec>,
    /// Output filename template (without extension). Supports `{orig}`, `{recipe}`,
    /// `{camera}`, `{model}`, `{seq}`, and `{seq:N}`.
    pub naming_template: String,
    /// Metadata preservation / stripping policy.
    pub metadata_policy: RecipeMetadataPolicy,
    /// Filename collision policy for batch exports.
    pub conflict_policy: ExportConflictPolicy,
}

impl Default for ExportRecipe {
    fn default() -> Self {
        ExportRecipe {
            schema: RECIPE_SCHEMA.to_string(),
            id: "default-jpeg".to_string(),
            name: "Default Full-Res JPEG".to_string(),
            description: "Full-resolution sRGB JPEG quality 92 with full metadata.".to_string(),
            container: RecipeContainer::Jpeg { quality: 92 },
            profile: RecipeColorProfile::Srgb,
            resize: ResizeSpec::None,
            sharpen: OutputSharpening::default(),
            watermark: None,
            naming_template: "{orig}".to_string(),
            metadata_policy: RecipeMetadataPolicy::All,
            conflict_policy: ExportConflictPolicy::Fail,
        }
    }
}

impl ExportRecipe {
    /// Parse and validate an export recipe from JSON text.
    pub fn from_json(text: &str) -> Result<Self> {
        let recipe: ExportRecipe = serde_json::from_str(text)
            .map_err(|e| Error::engine("export recipe", format!("invalid JSON: {e}")))?;
        if recipe.schema != RECIPE_SCHEMA {
            return Err(Error::engine(
                "export recipe",
                format!(
                    "unsupported recipe schema `{}` (expected `{RECIPE_SCHEMA}`)",
                    recipe.schema
                ),
            ));
        }
        if recipe.id.trim().is_empty() || recipe.name.trim().is_empty() {
            return Err(Error::engine(
                "export recipe",
                "export recipe must have non-empty `id` and `name`",
            ));
        }
        Ok(recipe)
    }

    /// Serialise this recipe to pretty JSON.
    pub fn to_json_pretty(&self) -> Result<String> {
        serde_json::to_string_pretty(self)
            .map_err(|e| Error::engine("export recipe", format!("JSON serialisation failed: {e}")))
    }

    /// Format the output filename (including extension) for one photo in a batch.
    pub fn render_filename(
        &self,
        orig_stem: &str,
        camera: &str,
        model: &str,
        seq: u32,
    ) -> String {
        let tpl = if self.naming_template.trim().is_empty() {
            "{orig}"
        } else {
            self.naming_template.as_str()
        };
        let mut out = String::with_capacity(tpl.len() + 32);
        let mut rest = tpl;
        while let Some(open) = rest.find('{') {
            out.push_str(&rest[..open]);
            let after = &rest[open + 1..];
            if let Some(close) = after.find('}') {
                let token = &after[..close];
                match token {
                    "orig" => out.push_str(orig_stem),
                    "recipe" => out.push_str(&self.id),
                    "camera" => out.push_str(&sanitise_token(camera)),
                    "model" => out.push_str(&sanitise_token(model)),
                    "seq" => out.push_str(&format!("{seq:04}")),
                    t if t.starts_with("seq:") => {
                        let pad: usize = t[4..].parse().unwrap_or(4).clamp(1, 10);
                        out.push_str(&format!("{seq:0pad$}"));
                    }
                    other => {
                        out.push('{');
                        out.push_str(other);
                        out.push('}');
                    }
                }
                rest = &after[close + 1..];
            } else {
                out.push_str(&rest[open..]);
                rest = "";
            }
        }
        out.push_str(rest);
        let stem = sanitise_filename(&out);
        let stem = if stem.is_empty() {
            orig_stem.to_string()
        } else {
            stem
        };
        format!("{stem}.{}", self.container.extension())
    }
}

fn sanitise_token(s: &str) -> String {
    s.trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect::<String>()
        .trim_matches('_')
        .to_string()
}

fn sanitise_filename(s: &str) -> String {
    s.chars()
        .filter(|&c| c != '/' && c != '\\' && c != '\0' && !c.is_control())
        .collect::<String>()
        .trim()
        .to_string()
}

/// Built-in delivery recipes covering web, archive, print, and client proofing.
pub fn builtin_recipes() -> Vec<ExportRecipe> {
    vec![
        ExportRecipe {
            schema: RECIPE_SCHEMA.into(),
            id: "web-srgb-2048".into(),
            name: "Web sRGB (2048px JPEG)".into(),
            description: "2048px long-edge sRGB JPEG q90, subtle screen sharpening, GPS stripped."
                .into(),
            container: RecipeContainer::Jpeg { quality: 90 },
            profile: RecipeColorProfile::Srgb,
            resize: ResizeSpec::LongEdge {
                px: 2048,
                allow_upscale: false,
            },
            sharpen: OutputSharpening {
                amount: 25.0,
                radius: 0.7,
                threshold: 2,
            },
            watermark: None,
            naming_template: "{orig}_web".into(),
            metadata_policy: RecipeMetadataPolicy::NoLocation,
            conflict_policy: ExportConflictPolicy::AutoSuffix,
        },
        ExportRecipe {
            schema: RECIPE_SCHEMA.into(),
            id: "archive-tiff16-prophoto".into(),
            name: "Archive 16-bit TIFF (ProPhoto)".into(),
            description: "Full-resolution 16-bit uncompressed ProPhoto RGB TIFF with all metadata."
                .into(),
            container: RecipeContainer::Tiff16,
            profile: RecipeColorProfile::ProPhotoRgb,
            resize: ResizeSpec::None,
            sharpen: OutputSharpening::default(),
            watermark: None,
            naming_template: "{orig}".into(),
            metadata_policy: RecipeMetadataPolicy::All,
            conflict_policy: ExportConflictPolicy::Fail,
        },
        ExportRecipe {
            schema: RECIPE_SCHEMA.into(),
            id: "print-tiff8-adobergb".into(),
            name: "Print 8-bit TIFF (Adobe RGB)".into(),
            description: "Full-resolution Adobe RGB TIFF with gentle print sharpening.".into(),
            container: RecipeContainer::Tiff8,
            profile: RecipeColorProfile::AdobeRgb,
            resize: ResizeSpec::None,
            sharpen: OutputSharpening {
                amount: 20.0,
                radius: 1.0,
                threshold: 2,
            },
            watermark: None,
            naming_template: "{orig}_print".into(),
            metadata_policy: RecipeMetadataPolicy::All,
            conflict_policy: ExportConflictPolicy::Fail,
        },
        ExportRecipe {
            schema: RECIPE_SCHEMA.into(),
            id: "proof-watermarked".into(),
            name: "Client Proof (Watermarked 1600px)".into(),
            description: "1600px sRGB JPEG q85 with corner proof watermark and copyright only."
                .into(),
            container: RecipeContainer::Jpeg { quality: 85 },
            profile: RecipeColorProfile::Srgb,
            resize: ResizeSpec::LongEdge {
                px: 1600,
                allow_upscale: false,
            },
            sharpen: OutputSharpening {
                amount: 20.0,
                radius: 0.7,
                threshold: 2,
            },
            watermark: Some(WatermarkSpec {
                text: "PROOF".into(),
                position: WatermarkPosition::BottomRight,
                opacity: 0.45,
                margin_pct: 3.0,
                size_pct: 3.5,
            }),
            naming_template: "{orig}_proof_{seq:3}".into(),
            metadata_policy: RecipeMetadataPolicy::CopyrightOnly,
            conflict_policy: ExportConflictPolicy::AutoSuffix,
        },
    ]
}

/// Default macOS directory for user-saved export recipes.
pub fn default_recipes_dir() -> PathBuf {
    if let Ok(home) = std::env::var("HOME") {
        PathBuf::from(home)
            .join("Library")
            .join("Application Support")
            .join("Latent")
            .join("ExportRecipes")
    } else {
        PathBuf::from("ExportRecipes")
    }
}

/// Directory-backed store combining built-in and user export recipes.
#[derive(Clone, Debug)]
pub struct RecipeLibrary {
    dir: PathBuf,
}

impl RecipeLibrary {
    /// Open (or create on save) a recipe library rooted at `dir`.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        RecipeLibrary { dir: dir.into() }
    }

    /// Root directory where user `.latentrecipe` files are stored.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn path_for(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{}.latentrecipe", slugify_preset_id(id)))
    }

    /// List all available recipes (user recipes first, then built-ins not shadowed by ID).
    pub fn list(&self) -> Result<Vec<ExportRecipe>> {
        let mut user = Vec::new();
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
                if ext == "latentrecipe" || ext == "json" {
                    if let Ok(text) = fs::read_to_string(&path) {
                        if let Ok(r) = ExportRecipe::from_json(&text) {
                            user.push(r);
                        }
                    }
                }
            }
        }
        user.sort_by(|a, b| a.id.cmp(&b.id));
        let mut all = user;
        for b in builtin_recipes() {
            if !all.iter().any(|u| u.id.eq_ignore_ascii_case(&b.id)) {
                all.push(b);
            }
        }
        Ok(all)
    }

    /// Resolve a recipe by ID (case-insensitive) or by file path on disk.
    pub fn resolve(&self, id_or_path: &str) -> Result<ExportRecipe> {
        let p = Path::new(id_or_path);
        if p.exists() && p.is_file() {
            let text = fs::read_to_string(p).map_err(|e| Error::io(p, e))?;
            return ExportRecipe::from_json(&text);
        }
        self.list()?
            .into_iter()
            .find(|r| r.id.eq_ignore_ascii_case(id_or_path) || r.name.eq_ignore_ascii_case(id_or_path))
            .ok_or_else(|| {
                Error::engine(
                    "export recipe",
                    format!("export recipe `{id_or_path}` not found (run `latent recipe list`)"),
                )
            })
    }

    /// Save a user export recipe inside the library directory.
    pub fn save(&self, recipe: &ExportRecipe) -> Result<PathBuf> {
        fs::create_dir_all(&self.dir).map_err(|e| Error::io(&self.dir, e))?;
        let dest = self.path_for(&recipe.id);
        let json = recipe.to_json_pretty()?;
        fs::write(&dest, json).map_err(|e| Error::io(&dest, e))?;
        Ok(dest)
    }

    /// Import an external `.latentrecipe` JSON file into the library.
    pub fn import(&self, src: &Path) -> Result<(ExportRecipe, PathBuf)> {
        let text = fs::read_to_string(src).map_err(|e| Error::io(src, e))?;
        let recipe = ExportRecipe::from_json(&text)?;
        let dest = self.save(&recipe)?;
        Ok((recipe, dest))
    }

    /// Export a recipe to `dest`.
    pub fn export(&self, id: &str, dest: &Path) -> Result<ExportRecipe> {
        let recipe = self.resolve(id)?;
        if let Some(parent) = dest.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|e| Error::io(parent, e))?;
            }
        }
        fs::write(dest, recipe.to_json_pretty()?).map_err(|e| Error::io(dest, e))?;
        Ok(recipe)
    }

    /// Delete a user recipe by ID.
    pub fn delete(&self, id: &str) -> Result<()> {
        let p = self.path_for(id);
        if !p.exists() {
            return Err(Error::engine(
                "recipe delete",
                format!("no user recipe `{id}` exists at {}", p.display()),
            ));
        }
        fs::remove_file(&p).map_err(|e| Error::io(&p, e))
    }
}

/// Apply delivery post-processing defined by an [`ExportRecipe`]:
/// 1. Resize (high-quality box downscale / bilinear upscale)
/// 2. Output luminance sharpening (unsharp mask at final delivery resolution)
/// 3. Optional text watermark overlay
pub fn apply_recipe_postprocess(image: &ImageRgb8, recipe: &ExportRecipe) -> Result<ImageRgb8> {
    let (tw, th) = recipe.resize.target_dimensions(image.width(), image.height());
    let mut out = if (tw, th) == (image.width(), image.height()) {
        image.clone()
    } else if tw <= image.width() && th <= image.height() {
        image.downscale_box(tw, th)?
    } else {
        upscale_bilinear(image, tw, th)?
    };

    if recipe.sharpen.amount > 0.0 && out.width() >= 3 && out.height() >= 3 {
        apply_output_sharpening(&mut out, recipe.sharpen);
    }

    if let Some(ref wm) = recipe.watermark {
        if !wm.text.trim().is_empty() && wm.opacity > 0.0 {
            apply_text_watermark(&mut out, wm);
        }
    }

    Ok(out)
}

fn upscale_bilinear(src: &ImageRgb8, tw: u32, th: u32) -> Result<ImageRgb8> {
    let sw = src.width() as usize;
    let sh = src.height() as usize;
    let dw = tw as usize;
    let dh = th as usize;
    let sdata = src.data();
    let mut out = vec![0u8; dw * dh * 3];

    let sx_scale = if dw > 1 { (sw - 1) as f32 / (dw - 1) as f32 } else { 0.0 };
    let sy_scale = if dh > 1 { (sh - 1) as f32 / (dh - 1) as f32 } else { 0.0 };

    for y in 0..dh {
        let fy = y as f32 * sy_scale;
        let y0 = (fy.floor() as usize).min(sh - 1);
        let y1 = (y0 + 1).min(sh - 1);
        let ty = fy - y0 as f32;
        for x in 0..dw {
            let fx = x as f32 * sx_scale;
            let x0 = (fx.floor() as usize).min(sw - 1);
            let x1 = (x0 + 1).min(sw - 1);
            let tx = fx - x0 as f32;

            let i00 = (y0 * sw + x0) * 3;
            let i10 = (y0 * sw + x1) * 3;
            let i01 = (y1 * sw + x0) * 3;
            let i11 = (y1 * sw + x1) * 3;
            let di = (y * dw + x) * 3;

            for c in 0..3 {
                let top = sdata[i00 + c] as f32 * (1.0 - tx) + sdata[i10 + c] as f32 * tx;
                let bot = sdata[i01 + c] as f32 * (1.0 - tx) + sdata[i11 + c] as f32 * tx;
                let v = top * (1.0 - ty) + bot * ty;
                out[di + c] = v.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    ImageRgb8::from_raw(tw, th, out)
}

/// Separable Gaussian luminance unsharp mask on an 8-bit display-referred image.
fn apply_output_sharpening(image: &mut ImageRgb8, spec: OutputSharpening) {
    let w = image.width() as usize;
    let h = image.height() as usize;
    let amount = (spec.amount.clamp(0.0, 100.0) / 100.0) * 1.5;
    let sigma = spec.radius.clamp(0.4, 2.5);
    let thresh = spec.threshold as f32;

    let half = (sigma * 2.5).ceil() as usize;
    let mut kernel = Vec::with_capacity(half * 2 + 1);
    let mut ksum = 0.0f32;
    for i in -(half as isize)..=(half as isize) {
        let g = (-(i * i) as f32 / (2.0 * sigma * sigma)).exp();
        kernel.push(g);
        ksum += g;
    }
    for k in &mut kernel {
        *k /= ksum;
    }

    let data = image.data();
    let mut luma = vec![0.0f32; w * h];
    for (idx, px) in data.chunks_exact(3).enumerate() {
        luma[idx] = 0.2126 * px[0] as f32 + 0.7152 * px[1] as f32 + 0.0722 * px[2] as f32;
    }

    // Horizontal pass.
    let mut tmp = vec![0.0f32; w * h];
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let mut acc = 0.0f32;
            for (ki, &kw) in kernel.iter().enumerate() {
                let sx = (x as isize + ki as isize - half as isize).clamp(0, (w - 1) as isize) as usize;
                acc += luma[row + sx] * kw;
            }
            tmp[row + x] = acc;
        }
    }

    // Vertical pass + thresholded unsharp mask applied evenly across RGB channels (preserves hue).
    let out = image.data_mut();
    for y in 0..h {
        for x in 0..w {
            let mut blur = 0.0f32;
            for (ki, &kw) in kernel.iter().enumerate() {
                let sy = (y as isize + ki as isize - half as isize).clamp(0, (h - 1) as isize) as usize;
                blur += tmp[sy * w + x] * kw;
            }
            let diff = luma[y * w + x] - blur;
            if diff.abs() > thresh {
                let delta = diff * amount;
                let p = (y * w + x) * 3;
                for c in 0..3 {
                    let v = out[p + c] as f32 + delta;
                    out[p + c] = v.round().clamp(0.0, 255.0) as u8;
                }
            }
        }
    }
}

/// Crisp deterministic 5×7 ASCII bitmap font (uppercase/digits/punctuation) for watermarks.
fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch.to_ascii_uppercase() {
        'A' => [0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'B' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110],
        'C' => [0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110],
        'D' => [0b11100, 0b10010, 0b10001, 0b10001, 0b10001, 0b10010, 0b11100],
        'E' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111],
        'F' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000],
        'G' => [0b01110, 0b10001, 0b10000, 0b10111, 0b10001, 0b10001, 0b01110],
        'H' => [0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'I' => [0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        'J' => [0b00111, 0b00010, 0b00010, 0b00010, 0b10010, 0b10010, 0b01100],
        'K' => [0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001],
        'L' => [0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111],
        'M' => [0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001],
        'N' => [0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001],
        'O' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        'P' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000],
        'Q' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101],
        'R' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001],
        'S' => [0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110],
        'T' => [0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100],
        'U' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        'V' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100],
        'W' => [0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b11011, 0b10001],
        'X' => [0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001],
        'Y' => [0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100],
        'Z' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111],
        '0' => [0b01110, 0b10011, 0b10101, 0b10101, 0b11001, 0b10001, 0b01110],
        '1' => [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        '2' => [0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111],
        '3' => [0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110],
        '4' => [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010],
        '5' => [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110],
        '6' => [0b01110, 0b10000, 0b11110, 0b10001, 0b10001, 0b10001, 0b01110],
        '7' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000],
        '8' => [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110],
        '9' => [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00001, 0b01110],
        '.' => [0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b01100, 0b01100],
        '-' => [0b00000, 0b00000, 0b00000, 0b11111, 0b00000, 0b00000, 0b00000],
        '/' => [0b00001, 0b00010, 0b00010, 0b00100, 0b01000, 0b01000, 0b10000],
        '@' | '©' => [0b01110, 0b10001, 0b10110, 0b10100, 0b10110, 0b10001, 0b01110],
        _ => [0; 7],
    }
}

fn apply_text_watermark(image: &mut ImageRgb8, spec: &WatermarkSpec) {
    let w = image.width() as usize;
    let h = image.height() as usize;
    if w < 16 || h < 16 {
        return;
    }
    let short = w.min(h) as f32;
    let target_h = (short * (spec.size_pct.clamp(1.0, 15.0) / 100.0)).max(7.0);
    let scale = (target_h / 7.0).round().max(1.0) as usize;
    let chars: Vec<char> = spec.text.chars().collect();
    if chars.is_empty() {
        return;
    }
    let text_w = chars.len() * 6 * scale - scale;
    let text_h = 7 * scale;
    let margin = (short * (spec.margin_pct.clamp(0.0, 20.0) / 100.0)).round() as usize;

    let (x0, y0) = match spec.position {
        WatermarkPosition::TopLeft => (margin, margin),
        WatermarkPosition::TopRight => (w.saturating_sub(text_w + margin), margin),
        WatermarkPosition::BottomLeft => (margin, h.saturating_sub(text_h + margin)),
        WatermarkPosition::BottomRight => (
            w.saturating_sub(text_w + margin),
            h.saturating_sub(text_h + margin),
        ),
        WatermarkPosition::Center => (w.saturating_sub(text_w) / 2, h.saturating_sub(text_h) / 2),
    };

    let alpha = spec.opacity.clamp(0.0, 1.0);
    let shadow_alpha = (alpha * 0.6).clamp(0.0, 1.0);
    let data = image.data_mut();

    let blend_pixel = |data: &mut [u8], px: usize, py: usize, fg: f32, a: f32| {
        if px >= w || py >= h {
            return;
        }
        let i = (py * w + px) * 3;
        for c in 0..3 {
            let bg = data[i + c] as f32;
            data[i + c] = (bg * (1.0 - a) + fg * a).round().clamp(0.0, 255.0) as u8;
        }
    };

    for (ci, &ch) in chars.iter().enumerate() {
        let bits = glyph_5x7(ch);
        let gx0 = x0 + ci * 6 * scale;
        for (row, &mask) in bits.iter().enumerate() {
            for col in 0..5usize {
                if (mask & (1 << (4 - col))) != 0 {
                    for dy in 0..scale {
                        for dx in 0..scale {
                            let px = gx0 + col * scale + dx;
                            let py = y0 + row * scale + dy;
                            // 1-scale-px drop shadow for legibility on bright backgrounds.
                            blend_pixel(data, px + scale.max(1), py + scale.max(1), 0.0, shadow_alpha);
                            blend_pixel(data, px, py, 255.0, alpha);
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recipe_resize_and_filename_template_work() {
        let r = builtin_recipes().into_iter().find(|r| r.id == "web-srgb-2048").unwrap();
        assert_eq!(r.resize.target_dimensions(4000, 3000), (2048, 1536));
        // Never upscales when allow_upscale == false.
        assert_eq!(r.resize.target_dimensions(1000, 750), (1000, 750));
        assert_eq!(r.render_filename("DSC0001", "Panasonic", "DC-S9", 7), "DSC0001_web.jpg");

        let proof = builtin_recipes().into_iter().find(|r| r.id == "proof-watermarked").unwrap();
        assert_eq!(proof.render_filename("IMG_42", "Ricoh", "GR IV", 3), "IMG_42_proof_003.jpg");
    }

    #[test]
    fn postprocess_resizes_sharpens_and_watermarks_cleanly() {
        let img = ImageRgb8::from_raw(120, 80, vec![100u8; 120 * 80 * 3]).unwrap();
        let recipe = ExportRecipe {
            resize: ResizeSpec::LongEdge { px: 60, allow_upscale: false },
            sharpen: OutputSharpening { amount: 40.0, radius: 0.8, threshold: 1 },
            watermark: Some(WatermarkSpec {
                text: "LATENT".into(),
                position: WatermarkPosition::Center,
                opacity: 0.8,
                margin_pct: 2.0,
                size_pct: 12.0,
            }),
            ..ExportRecipe::default()
        };
        let out = apply_recipe_postprocess(&img, &recipe).unwrap();
        assert_eq!((out.width(), out.height()), (60, 40));
        // Watermark drew bright white glyphs over the flat 100-grey background.
        assert!(out.data().iter().any(|&v| v > 180), "watermark pixels should brighten");
    }
}
