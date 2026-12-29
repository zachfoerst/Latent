//! The shared Latent application API.
//!
//! Spec section 3 requires one application API used by the desktop UI, mobile sync and a
//! future MCP server, and forbids integrations writing to the database directly. This
//! crate is that API: everything above it (the Qt shell via `latent-capi`, the CLI, and
//! later sync) goes through [`Library`] and never touches `latent-catalog`.
//!
//! Phase 1 covers the Foundation milestone only: import a folder in place, list what was
//! imported, produce a real decode for a photo, and produce a labelled embedded preview
//! for the grid. Editing, export and sync are backlog.

#![deny(missing_docs)]
#![warn(clippy::all)]

pub mod backup;
pub mod concurrency;
pub mod editing;
pub mod exporting;
pub mod importing;
pub mod memory_cache;
pub mod metadata;
pub mod prefs;
pub mod sessions;
pub mod syncing;
pub mod workflow;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use latent_catalog::{Catalog, ImportDecision, ImportLogEntry, PhotoInput, PhotoRecord};
use latent_color::display::DisplayProfile;
use latent_color::{ExposureMode, RenderIntent};
use latent_core::error::{Error, Result};
use latent_core::meta::{ImportOutcome, PreviewKind};
use latent_core::{hash_file, ContentHash, PhotoId};
use latent_render::{
    embedded_preview, identify, looks_like_raw, RenderOptions, RenderReport, RenderResult,
};

// Re-exported so that consumers of the application API (the C ABI, the CLI, later sync) can
// record the same engine identity, order the grid and configure a decode without depending
// on the catalog or decoder crates directly.
pub use latent_catalog::{
    sqlite_version, ImportLogEntry as CatalogImportLogEntry, ImportMode, SortOrder, ENGINE_VERSION,
};
pub use importing::{
    default_managed_originals_dir, find_sidecars, looks_like_sidecar, BatchRenamePlan,
    BatchRenameReport, BatchRenameRequest, CollisionPolicy, FolderOrganization, ImportCandidate,
    ImportCollision, ImportPlan, ImportScan, PlannedImportAction, PlannedImportItem,
    PlannedRenameAction, PlannedRenameItem, RenameContext, RenameTemplate, RenamedPhoto,
    SidecarFile, SidecarStyle, TemplateItem, KNOWN_SIDECAR_EXTENSIONS,
};
pub use latent_color::display::DisplayPrecision;
pub use latent_edit::{
    builtin_presets, slugify_preset_id, Crop, CurveChannel, EditParams, EditPreset, Field,
    HslAdjustments, HslBand, HslColor, LensFocalStop, LensProfile, LensProfileRegistry, Levels,
    Look, Lut, LutColorSpace, LutFormat, OpticsParams, ToneCurve, EDIT_SCHEMA, PRESET_SCHEMA,
};
pub use sessions::{
    create_session, default_sessions_root, folder_of, list_sessions, open_session_paths,
    session_paths, unique_dest, validate_session_name, SessionFolder, SessionInfo, SessionPaths,
    SESSION_CATALOG_NAME, SESSION_PREVIEWS_NAME, SESSION_SYNC_NAME,
};
pub use latent_meta::{
    DescriptiveMetadata, Exif, ExportMetadataOptions, Gps, GpsPosition, PhotoMetadata, Rational,
    XmpCulling,
};
pub use latent_color::ExportProfile;
pub use latent_render::export::{ExportFormat, TiffDepth};
pub use backup::{
    cleanup_incomplete_backups, default_backup_dir, list_backups, prune_auto_backups,
    restore_backup, verify_backup, BackupManifest, BackupPolicy, BackupRecord, BackupTrigger,
    BackupVerification, HealthReport, RestoreReport, BACKUP_FORMAT_VERSION,
};
pub use exporting::{BatchExportItem, BatchExportOutcome, BatchExportReport, ExportReport};
pub use workflow::{CompareView, SnapshotSummary};
pub use concurrency::{
    clamp_concurrency, ConcurrencyLimit, DEFAULT_BACKGROUND_CONCURRENCY,
    MAX_BACKGROUND_CONCURRENCY, MIN_BACKGROUND_CONCURRENCY,
};
pub use memory_cache::{
    effective_memory_budget_bytes, MemoryCacheStats, AUTOMATIC_MEMORY_BUDGET_MB,
};
pub use prefs::Preferences;
pub use syncing::{ShareReport, default_share_long_edge};
pub use latent_render::{
    camera_count, camera_list, decoder_summary, dng_version_text, libraw_version, DecodeOptions,
    Demosaic, HighlightMode, OutputSpace, RawFileInfo, RenderMode,
};

/// Where Latent keeps its catalog and disposable caches when the caller has no opinion.
///
/// On macOS this is `~/Library/Application Support/Latent`. The catalog lives on a local
/// disk by design: spec section 7 warns that a live SQLite database on a network
/// filesystem is unsafe. Originals may live anywhere, including a NAS — Latent only ever
/// reads them.
pub fn default_data_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("LATENT_DATA_DIR") {
        return PathBuf::from(dir);
    }
    let home = std::env::var("HOME").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from("."));
    home.join("Library").join("Application Support").join("Latent")
}

/// Path of the default catalog file.
pub fn default_catalog_path() -> PathBuf {
    default_data_dir().join("default.latent")
}

/// Directory for disposable preview payloads belonging to the default catalog.
pub fn default_asset_dir() -> PathBuf {
    default_data_dir().join("default.previews")
}

/// How to walk a folder and handle originals during import.
#[derive(Clone, Debug)]
pub struct ImportOptions {
    /// Import byte-identical copies at different paths as separate photos.
    pub allow_duplicates: bool,
    /// Descend into subdirectories.
    pub recursive: bool,
    /// Include entries whose name starts with `.`.
    pub include_hidden: bool,
    /// Extract and cache each imported file's embedded preview. Off makes import faster
    /// but leaves the grid without thumbnails.
    pub extract_previews: bool,
    /// Attempt files whose extension is not in the known-RAW list. Off by default so a
    /// folder full of sidecars and documents does not produce thousands of logged
    /// failures; those files are counted as skipped instead.
    pub attempt_unknown_extensions: bool,
    /// Decode every imported file at preview quality to confirm the pixel data is really
    /// readable, not just the headers.
    ///
    /// Off by default because it costs a full decompression per file. Without it, import
    /// validates headers only, which means a file truncated *after* its IFD — a damaged
    /// card, an interrupted copy — is catalogued successfully and only fails when it is
    /// first rendered. With it, such a file is reported at import time in
    /// [`ImportReport::decode_failures`] while still being catalogued, because the file
    /// does exist and hiding it would be worse.
    pub verify_decode: bool,
    /// For files with no embedded preview, generate a thumbnail by rendering at preview
    /// quality and box-downsampling. Costs a preview-quality decode per such file at import
    /// time; without it the grid shows a labelled placeholder instead.
    pub render_missing_thumbnails: bool,
    /// How originals enter the catalog (`AddInPlace` by default).
    pub mode: ImportMode,
    /// Destination root folder for `Copy` / `Move`, or custom managed root for `Managed`.
    /// Must be `None` (or omitted) for `AddInPlace`.
    pub destination: Option<PathBuf>,
    /// Subfolder layout inside `destination` for `Copy`, `Move`, and `Managed`.
    pub folder_organization: FolderOrganization,
    /// Optional filename template (e.g. `"{date}_{project}_{seq}"`) for `Copy`, `Move`,
    /// or `Managed`. Extensions and sidecars are always preserved automatically.
    pub rename_template: Option<String>,
    /// Context values substituted into `rename_template` and `folder_organization`.
    pub rename_context: RenameContext,
    /// How to handle destination filename collisions (`Fail` by default; never overwrites).
    pub collision_policy: CollisionPolicy,
    /// Explicit consent required by [`ImportMode::Move`] before any verified source file
    /// may be deleted. Ignored by all other modes.
    pub allow_delete_source: bool,
}

impl Default for ImportOptions {
    fn default() -> Self {
        ImportOptions {
            allow_duplicates: false,
            recursive: true,
            include_hidden: false,
            extract_previews: true,
            attempt_unknown_extensions: false,
            verify_decode: false,
            render_missing_thumbnails: true,
            mode: ImportMode::AddInPlace,
            destination: None,
            folder_organization: FolderOrganization::Flat,
            rename_template: None,
            rename_context: RenameContext::default(),
            collision_policy: CollisionPolicy::Fail,
            allow_delete_source: false,
        }
    }
}

/// One file Latent declined to import.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportFailure {
    /// The file.
    pub path: PathBuf,
    /// Why, in words the user can act on.
    pub reason: String,
}

/// The result of an import run.
#[derive(Clone, Debug, Default)]
pub struct ImportReport {
    /// Import mode that ran.
    pub mode: ImportMode,
    /// Regular files found by the walk (before the extension filter).
    pub visited: usize,
    /// Files newly added to the catalog.
    pub imported: Vec<ImportedPhoto>,
    /// Files already present, by path or by identical content.
    pub duplicates: Vec<DuplicatePhoto>,
    /// Files skipped because the destination (or a sidecar target) collided.
    pub collisions: Vec<ImportCollision>,
    /// Files that were attempted and rejected at header level or transfer time, so no
    /// catalog row exists.
    pub failures: Vec<ImportFailure>,
    /// Files that were catalogued but whose pixel data could not be decoded. The row is
    /// kept — the file does exist — and the reason is reported here and in the import log.
    pub decode_failures: Vec<ImportFailure>,
    /// Files that imported fine but whose embedded preview Latent could not use, e.g. an
    /// H.265 or JPEG XL preview. The photo is fine; only the grid thumbnail is missing.
    pub preview_failures: Vec<ImportFailure>,
    /// Files not attempted because their extension is not a known RAW type.
    pub skipped_not_raw: usize,
    /// Embedded previews successfully cached.
    pub previews_cached: usize,
    /// Previews the file did not have, or Latent cannot display.
    pub previews_unavailable: usize,
    /// Associated sidecar files copied or moved alongside imported RAWs.
    pub sidecars_transferred: usize,
    /// Source RAW files removed after verified copy + catalog commit (only non-zero in
    /// [`ImportMode::Move`]).
    pub sources_deleted: usize,
    /// Wall-clock time for the whole run.
    pub elapsed: Duration,
}

/// A photo that was newly added.
#[derive(Clone, Debug, PartialEq)]
pub struct ImportedPhoto {
    /// Stable id assigned.
    pub photo_id: PhotoId,
    /// Catalogued path of the photo (equals `source_path` for `AddInPlace`, or the
    /// destination path for `Copy`, `Move`, and `Managed`).
    pub path: PathBuf,
    /// Original source path from which this photo was imported.
    pub source_path: PathBuf,
    /// Destination paths of any associated sidecars transferred alongside this photo.
    pub sidecars: Vec<PathBuf>,
    /// Content hash of its bytes.
    pub content_hash: ContentHash,
    /// Byte size.
    pub file_size: u64,
    /// Camera as recorded in the file.
    pub camera: String,
    /// Pixel dimensions of the visible image.
    pub dimensions: (u32, u32),
}

/// A file that was already catalogued.
#[derive(Clone, Debug, PartialEq)]
pub struct DuplicatePhoto {
    /// The file that was skipped.
    pub path: PathBuf,
    /// Id of the existing row.
    pub photo_id: PhotoId,
    /// True when the match was on identical bytes at a different path, false when the
    /// exact same path was already catalogued.
    pub same_content_different_path: bool,
}

impl ImportReport {
    /// Total files that produced a catalog row, collision, duplicate, or failure.
    pub fn accounted(&self) -> usize {
        self.imported.len() + self.duplicates.len() + self.collisions.len() + self.failures.len()
    }

    /// Files catalogued but known to be undecodable, if verification was on.
    pub fn has_decode_failures(&self) -> bool {
        !self.decode_failures.is_empty()
    }

    /// Human-readable summary. Every number here is a count of something that really
    /// happened; nothing is estimated.
    pub fn summary(&self) -> String {
        let mut extra = String::new();
        if !self.collisions.is_empty() {
            extra.push_str(&format!("; {} collision(s)", self.collisions.len()));
        }
        if self.sidecars_transferred > 0 {
            extra.push_str(&format!(
                "; {} sidecar(s) transferred",
                self.sidecars_transferred
            ));
        }
        if self.sources_deleted > 0 {
            extra.push_str(&format!(
                "; {} verified source(s) moved",
                self.sources_deleted
            ));
        }
        if !self.decode_failures.is_empty() {
            extra.push_str(&format!(
                "; {} catalogued but UNDECODABLE",
                self.decode_failures.len()
            ));
        }
        format!(
            "scanned {} entries ({}): {} imported, {} already catalogued, {} failed, {} skipped as non-RAW; \
             {} previews cached, {} unavailable{extra}; elapsed {:?}",
            self.visited,
            self.mode.label(),
            self.imported.len(),
            self.duplicates.len(),
            self.failures.len(),
            self.skipped_not_raw,
            self.previews_cached,
            self.previews_unavailable,
            self.elapsed,
        )
    }

    /// Flatten the run into the per-file outcomes the UI shows, in walk order.
    pub fn outcomes(&self) -> Vec<ImportOutcome> {
        let mut out = Vec::with_capacity(self.accounted() + self.skipped_not_raw);
        for p in &self.imported {
            out.push(ImportOutcome::Imported {
                photo_id: p.photo_id.to_hex(),
                path: p.path.display().to_string(),
            });
        }
        for d in &self.duplicates {
            out.push(ImportOutcome::Duplicate {
                photo_id: d.photo_id.to_hex(),
                path: d.path.display().to_string(),
            });
        }
        for c in &self.collisions {
            out.push(ImportOutcome::Failed {
                path: c.source_path.display().to_string(),
                reason: c.reason.clone(),
            });
        }
        for f in self
            .failures
            .iter()
            .chain(self.decode_failures.iter())
            .chain(self.preview_failures.iter())
        {
            out.push(ImportOutcome::Failed {
                path: f.path.display().to_string(),
                reason: f.reason.clone(),
            });
        }
        out
    }
}

/// A catalog row shaped for the grid, without the diagnostics fields.
#[derive(Clone, Debug, PartialEq)]
pub struct PhotoSummary {
    /// Stable id.
    pub photo_id: PhotoId,
    /// File name.
    pub file_name: String,
    /// Absolute path of the original.
    pub path: PathBuf,
    /// Camera string for display.
    pub camera: String,
    /// Capture time in Unix seconds, if recorded.
    pub captured_at_unix: Option<i64>,
    /// Pixel dimensions.
    pub dimensions: (u32, u32),
    /// Megapixels, for display.
    pub megapixels: f64,
    /// False when the original could not be found at the last availability check.
    pub online: bool,
    /// True when a cached preview payload exists.
    pub has_preview: bool,
    /// RAW bit depth, for display.
    pub raw_bits: u32,
    /// Star rating: 0 (unrated) to 5.
    pub rating: u8,
    /// Color label: 0 (none), 1-5 (red/orange/yellow/green/blue).
    pub color_label: u8,
    /// Pick flag: -1 (reject), 0 (unflagged), 1 (pick).
    pub pick_flag: i8,
}

impl PhotoSummary {
    fn from_record(record: &PhotoRecord, has_preview: bool) -> Self {
        PhotoSummary {
            photo_id: record.photo_id,
            file_name: record.file_name.clone(),
            path: record.file_path.clone(),
            camera: record.metadata.camera(),
            captured_at_unix: record.metadata.timestamp_unix,
            dimensions: (record.metadata.width, record.metadata.height),
            megapixels: record.metadata.megapixels(),
            online: record.online,
            has_preview,
            raw_bits: record.metadata.raw_bits,
            rating: record.rating,
            color_label: record.color_label,
            pick_flag: record.pick_flag,
        }
    }
}

/// A display image plus the full account of how it was produced.
#[derive(Clone, Debug)]
pub struct RenderedPhoto {
    /// Display-referred 8-bit RGB.
    pub image: latent_core::image::ImageRgb8,
    /// Where it came from. Always [`PreviewKind::LatentRender`] from [`Library::render`].
    pub provenance: PreviewKind,
    /// The full report.
    pub report: RenderReport,
}

/// A thumbnail for the grid, with its provenance attached.
#[derive(Clone, Debug)]
pub struct Thumbnail {
    /// Encoded payload, JPEG in phase 1.
    pub bytes: Vec<u8>,
    /// Payload format, e.g. "JPEG".
    pub format: String,
    /// Width.
    pub width: u32,
    /// Height.
    pub height: u32,
    /// Always [`PreviewKind::EmbeddedCameraPreview`] in phase 1: grid thumbnails come from
    /// the camera's own preview, and the UI is required to say so.
    pub provenance: PreviewKind,
    /// The label the UI must display alongside this image.
    pub provenance_label: &'static str,
}

/// How to render a photo.
#[derive(Clone, Copy, Debug)]
pub struct RenderRequest {
    /// Decoder configuration: demosaic method, resolution, highlight handling, output
    /// space. Exposed whole rather than as a `preview_quality` boolean so that a caller can
    /// ask for, say, full resolution with the fast demosaic, and so the render report can
    /// always say exactly what was requested.
    pub decode: DecodeOptions,
    /// Exposure offset in stops.
    pub exposure_stops: f32,
    /// Reference-white mode.
    pub exposure_mode: ExposureMode,
    /// Little CMS render intent.
    pub intent: RenderIntent,
    /// Numeric precision of the display transform.
    pub precision: DisplayPrecision,
    /// Edit state to apply instead of the photo's stored one. `None` means "use what is
    /// stored", which is what the detail view wants; the editing panel passes an explicit
    /// state so a slider drag does not write to the catalog on every tick.
    pub edits_override: Option<EditParams>,
    /// Rendering backend: CPU or GPU.
    pub mode: latent_render::RenderMode,
    /// If set, box-filter the decoded working image so its longest edge is at most this
    /// many pixels before tone mapping. Used by the interactive desktop preview so a
    /// slider tick does not tone-map a 44 MP frame. `None` keeps the decoded size.
    pub max_edge: Option<u32>,
    /// Route negative Highlights through the soft roll-off in the tone stage
    /// ([`latent_edit::EditKernel::with_soft_highlights`]). Experimental, off by default,
    /// and rendered on the CPU.
    pub soft_highlights: bool,
}

impl Default for RenderRequest {
    fn default() -> Self {
        RenderRequest {
            decode: DecodeOptions::full_quality(),
            exposure_stops: 0.0,
            exposure_mode: ExposureMode::Auto,
            intent: RenderIntent::default(),
            precision: DisplayPrecision::default(),
            edits_override: None,
            mode: latent_render::RenderMode::default(),
            max_edge: None,
            soft_highlights: false,
        }
    }
}

/// Longest edge of an interactive desktop preview after the half-size decode.
pub const INTERACTIVE_PREVIEW_MAX_EDGE: u32 = 2048;

impl RenderRequest {
    /// A fast, low-quality request for interactive previews. Never use for export: it
    /// decodes at half resolution with bilinear demosaicing.
    pub fn preview() -> Self {
        RenderRequest {
            decode: DecodeOptions::preview(),
            ..Default::default()
        }
    }

    /// Desktop slider preview: half-size fast decode, then capped to
    /// [`INTERACTIVE_PREVIEW_MAX_EDGE`]. Never use for export.
    ///
    /// Interactive requests ask for the GPU backend. [`Library::render`] falls back to
    /// the CPU if the GPU path is unavailable, and the report says so.
    pub fn interactive() -> Self {
        RenderRequest {
            decode: DecodeOptions::preview(),
            max_edge: Some(INTERACTIVE_PREVIEW_MAX_EDGE),
            mode: latent_render::RenderMode::Gpu,
            ..Default::default()
        }
    }

    /// True when this request asks for a reduced-resolution decode.
    pub fn is_preview_quality(&self) -> bool {
        self.decode.half_size
    }

    /// The same request with another highlight mode. Requests are explicit: to follow the
    /// library's setting, pass [`Library::highlight_mode`].
    pub fn with_highlight(mut self, highlight: HighlightMode) -> Self {
        self.decode.highlight = highlight;
        self
    }

    fn to_render_options(&self) -> RenderOptions {
        RenderOptions {
            decode: self.decode,
            exposure_mode: self.exposure_mode,
            exposure_stops: self.exposure_stops,
            intent: self.intent,
            precision: self.precision,
            edits: self.edits_override.clone().unwrap_or_default(),
            mode: self.mode,
            soft_highlights: self.soft_highlights,
        }
    }
}

/// Context when this library is a Capture One–style Session (not a free catalog).
#[derive(Clone, Debug)]
pub struct SessionContext {
    /// Absolute session directory and derived paths.
    pub paths: SessionPaths,
}

/// An open Latent library: a catalog plus the display profile renders are aimed at.
pub struct Library {
    pub(crate) catalog: Catalog,
    display: DisplayProfile,
    /// Problems found while cataloguing files that were otherwise imported fine. Drained
    /// into the [`ImportReport`] at the end of each import run.
    pending_decode_failures: Vec<ImportFailure>,
    pending_preview_failures: Vec<ImportFailure>,
    /// The edit store (`sync.sqlite`): every photo's `latent-edit/v1` state, revision
    /// history and undo timeline, shared with `latent-syncd`. See [`editing`].
    edit_store: latent_sync::ServerStore,
    edit_store_path: PathBuf,
    /// Set when opened via [`Library::open_session`].
    session: Option<SessionContext>,
    /// Bounded in-memory render cache (P2-7 memory budget).
    render_cache: Mutex<memory_cache::RenderCache>,
    /// Decoded scene-linear working images, keyed by path and decode options. A slider
    /// tick re-renders from this instead of decoding the RAW again.
    working_cache: Mutex<memory_cache::WorkingImageCache>,
    /// Shared background-task concurrency gate (P2-7).
    background_limit: Arc<ConcurrencyLimit>,
    /// See [`Library::set_highlight_mode`].
    highlight: HighlightMode,
}

impl Library {
    /// Open (creating if needed) a catalog at `catalog_path` with previews in `asset_dir`.
    ///
    /// `display_icc` is the ICC profile of the display renders should target. `None` means
    /// no profile could be obtained, and Latent then renders against sRGB and *says so* in
    /// every report and in the UI status bar.
    pub fn open(
        catalog_path: &Path,
        asset_dir: &Path,
        display_icc: Option<Vec<u8>>,
    ) -> Result<Self> {
        Self::open_with_edit_store(
            catalog_path,
            asset_dir,
            display_icc,
            &editing::default_edit_store_path(catalog_path),
        )
    }

    /// [`Library::open`] with an explicit edit store (`sync.sqlite`). `latent-syncd` uses
    /// this when its `--state` directory is not next to the catalog. Any phase-2 edits still
    /// in the catalog are imported into the store here, once.
    pub fn open_with_edit_store(
        catalog_path: &Path,
        asset_dir: &Path,
        display_icc: Option<Vec<u8>>,
        edit_store_path: &Path,
    ) -> Result<Self> {
        let catalog = Catalog::open(catalog_path, asset_dir)?;
        let display = match display_icc {
            Some(icc) => DisplayProfile::from_display_icc(icc)?,
            None => DisplayProfile::srgb_fallback(),
        };
        if let Some(dir) = edit_store_path.parent() {
            if !dir.as_os_str().is_empty() {
                latent_sync::create_state_dir(dir).map_err(|e| Error::Io {
                    path: dir.to_path_buf(),
                    detail: e.to_string(),
                })?;
            }
        }
        let edit_store = latent_sync::ServerStore::open(edit_store_path).map_err(editing::store_err)?;
        let mut lib = Library {
            catalog,
            display,
            pending_decode_failures: Vec::new(),
            pending_preview_failures: Vec::new(),
            edit_store,
            edit_store_path: edit_store_path.to_path_buf(),
            session: None,
            render_cache: Mutex::new(memory_cache::RenderCache::new(
                u64::from(AUTOMATIC_MEMORY_BUDGET_MB) * 1024 * 1024,
            )),
            working_cache: Mutex::new(memory_cache::WorkingImageCache::new(
                u64::from(AUTOMATIC_MEMORY_BUDGET_MB) * 1024 * 1024,
            )),
            background_limit: ConcurrencyLimit::new(DEFAULT_BACKGROUND_CONCURRENCY),
            highlight: HighlightMode::default(),
        };
        lib.import_legacy_edits()?;
        let prefs = prefs::Preferences::load(&lib)?;
        lib.apply_resource_limits(&prefs)?;
        Ok(lib)
    }

    /// Create a new Session under `sessions_root` and open it.
    pub fn create_and_open_session(
        sessions_root: &Path,
        name: &str,
        display_icc: Option<Vec<u8>>,
    ) -> Result<Self> {
        let paths = create_session(sessions_root, name)?;
        Self::open_session(&paths.root, display_icc)
    }

    /// Open an existing Session directory (Capture/Selects/Output/Trash + session.latent).
    pub fn open_session(session_dir: &Path, display_icc: Option<Vec<u8>>) -> Result<Self> {
        let paths = open_session_paths(session_dir)?;
        // Ensure layout dirs exist even if only session.latent was present.
        for folder in SessionFolder::all() {
            fs::create_dir_all(paths.folder_dir(folder)).map_err(|e| Error::Io {
                path: paths.folder_dir(folder),
                detail: e.to_string(),
            })?;
        }
        fs::create_dir_all(&paths.previews).map_err(|e| Error::Io {
            path: paths.previews.clone(),
            detail: e.to_string(),
        })?;
        fs::create_dir_all(&paths.sync_dir).map_err(|e| Error::Io {
            path: paths.sync_dir.clone(),
            detail: e.to_string(),
        })?;
        let edit_store = paths.sync_dir.join("sync.sqlite");
        let mut lib = Self::open_with_edit_store(
            &paths.catalog,
            &paths.previews,
            display_icc,
            &edit_store,
        )?;
        lib.session = Some(SessionContext { paths });
        Ok(lib)
    }

    /// Highlight handling for every decode this library starts itself: exports, smart
    /// previews, generated thumbnails and comparisons. Set from `--highlight`.
    pub fn highlight_mode(&self) -> HighlightMode {
        self.highlight
    }

    /// Change [`Library::highlight_mode`]. It lasts as long as this handle and is not
    /// stored; thumbnails and smart previews already made keep the mode they were made with.
    pub fn set_highlight_mode(&mut self, mode: HighlightMode) {
        self.highlight = mode;
    }

    /// Decode options for final output, with this library's highlight mode.
    pub(crate) fn full_quality_decode(&self) -> DecodeOptions {
        DecodeOptions { highlight: self.highlight, ..DecodeOptions::full_quality() }
    }

    /// Session context when this library is a Session; `None` for a free catalog.
    pub fn session(&self) -> Option<&SessionContext> {
        self.session.as_ref()
    }

    /// Stable session id for sync (catalog key), when this is a Session.
    pub fn session_id(&self) -> Option<&str> {
        self.session.as_ref().map(|_| self.catalog.catalog_key())
    }

    /// Session display name, when this is a Session.
    pub fn session_name(&self) -> Option<&str> {
        self.session.as_ref().map(|s| s.paths.name.as_str())
    }

    /// Photos whose originals live in the given Session folder.
    pub fn photos_in_folder(
        &self,
        folder: SessionFolder,
        sort: SortOrder,
    ) -> Result<Vec<PhotoSummary>> {
        let Some(session) = &self.session else {
            return Err(Error::InvalidArgument(
                "photos_in_folder requires an open Session".into(),
            ));
        };
        let mut out = Vec::new();
        for summary in self.photos(sort)? {
            if folder_of(&session.paths.root, &summary.path) == Some(folder) {
                out.push(summary);
            }
        }
        Ok(out)
    }

    /// Move a photo into another Session folder (filesystem rename + catalog relink).
    pub fn move_to_folder(&mut self, id: &PhotoId, folder: SessionFolder) -> Result<()> {
        let Some(session) = self.session.clone() else {
            return Err(Error::InvalidArgument(
                "move_to_folder requires an open Session".into(),
            ));
        };
        let record = self
            .catalog
            .photo(id)?
            .ok_or_else(|| Error::NotFound(format!("photo {id}")))?;
        if folder_of(&session.paths.root, &record.file_path) == Some(folder) {
            return Ok(());
        }
        let dest_dir = session.paths.folder_dir(folder);
        fs::create_dir_all(&dest_dir).map_err(|e| Error::Io {
            path: dest_dir.clone(),
            detail: e.to_string(),
        })?;
        let dest = unique_dest(&dest_dir, &record.file_name);
        if !record.file_path.exists() {
            return Err(Error::io(
                &record.file_path,
                "original is offline; cannot move between session folders",
            ));
        }
        fs::rename(&record.file_path, &dest).map_err(|e| Error::Io {
            path: record.file_path.clone(),
            detail: format!("move to {}: {e}", dest.display()),
        })?;
        self.catalog.relink_photo(id, &dest)?;
        Ok(())
    }

    /// Copy RAW files from `src_dir` into this Session's `Capture/` folder, then catalogue
    /// them. Source files outside the session are left untouched. Re-importing the same
    /// names skips the copy when `Capture/<name>` already exists.
    pub fn import_into_capture(
        &mut self,
        src_dir: &Path,
        options: &ImportOptions,
    ) -> Result<ImportReport> {
        let Some(session) = self.session.clone() else {
            return Err(Error::InvalidArgument(
                "import_into_capture requires an open Session".into(),
            ));
        };
        if !src_dir.is_dir() {
            return Err(Error::io(src_dir, "not a directory"));
        }
        let capture = session.paths.folder_dir(SessionFolder::Capture);
        fs::create_dir_all(&capture).map_err(|e| Error::Io {
            path: capture.clone(),
            detail: e.to_string(),
        })?;

        let mut capture_opts = options.clone();
        capture_opts.recursive = false;

        // Importing the Capture folder itself: just catalogue what is already there.
        let same_dir = src_dir
            .canonicalize()
            .ok()
            .zip(capture.canonicalize().ok())
            .is_some_and(|(a, b)| a == b);
        if same_dir {
            return self.import_folder(&capture, &capture_opts);
        }

        let mut files = Vec::new();
        collect_files(src_dir, options, &mut files)?;
        files.sort();

        for src in &files {
            if !options.attempt_unknown_extensions && !looks_like_raw(src) {
                continue;
            }
            let name = src
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "import.bin".into());
            let dest = capture.join(&name);
            if dest.exists() {
                continue;
            }
            fs::copy(src, &dest).map_err(|e| Error::Io {
                path: src.clone(),
                detail: format!("copy into Capture {}: {e}", dest.display()),
            })?;
        }

        self.import_folder(&capture, &capture_opts)
    }

    /// The display profile renders are aimed at, described.
    pub fn display_profile_label(&self) -> String {
        self.display.label()
    }

    /// Replace the display profile, e.g. when the user moves the window to another monitor.
    pub fn set_display_icc(&mut self, icc: Vec<u8>) -> Result<()> {
        self.set_display_profile(Some(icc))
    }

    /// Replace the display profile (`Some(icc)` for a real monitor profile, or `None` for
    /// the labelled sRGB fallback when a monitor provides no ICC profile).
    ///
    /// If `Some(icc)` fails validation, the existing display profile is left untouched.
    pub fn set_display_profile(&mut self, icc: Option<Vec<u8>>) -> Result<()> {
        let next = match icc {
            Some(bytes) if !bytes.is_empty() => DisplayProfile::from_display_icc(bytes)?,
            _ => DisplayProfile::srgb_fallback(),
        };
        self.display = next;
        Ok(())
    }

    /// True when renders currently target the sRGB fallback rather than a real monitor ICC.
    pub fn display_profile_is_fallback(&self) -> bool {
        self.display.is_fallback()
    }

    /// BLAKE3 fingerprint of the active display ICC bytes, or `None` for the sRGB fallback.
    pub fn display_profile_fingerprint(&self) -> Option<String> {
        self.display.fingerprint()
    }

    /// Engine version recorded with everything this library writes.
    pub fn engine_version(&self) -> &'static str {
        ENGINE_VERSION
    }

    /// Photos in the catalog, ready for the grid.
    pub fn photos(&self, sort: SortOrder) -> Result<Vec<PhotoSummary>> {
        let records = self.catalog.photos(sort)?;
        let mut out = Vec::with_capacity(records.len());
        for r in &records {
            let has_preview = self.catalog.preview(&r.photo_id)?.is_some();
            out.push(PhotoSummary::from_record(r, has_preview));
        }
        Ok(out)
    }

    /// Photos matching the filter, ready for the grid.
    pub fn photos_filtered(
        &self,
        sort: SortOrder,
        filter: &latent_catalog::PhotoFilter,
    ) -> Result<Vec<PhotoSummary>> {
        let records = self.catalog.photos_filtered(sort, filter)?;
        let mut out = Vec::with_capacity(records.len());
        for r in &records {
            let has_preview = self.catalog.preview(&r.photo_id)?.is_some();
            out.push(PhotoSummary::from_record(r, has_preview));
        }
        Ok(out)
    }

    /// Number of photos in the catalog.
    pub fn photo_count(&self) -> Result<usize> {
        self.catalog.photo_count()
    }

    /// Recent import-log entries, newest first.
    pub fn recent_imports(&self, limit: usize) -> Result<Vec<ImportLogEntry>> {
        self.catalog.recent_imports(limit)
    }

    /// Import every RAW file under `dir` according to `options.mode`.
    ///
    /// - [`ImportMode::AddInPlace`] (default): originals are opened read-only and never
    ///   moved, renamed, or rewritten.
    /// - [`ImportMode::Copy`] / [`ImportMode::Managed`]: originals and associated sidecars
    ///   are copied with full BLAKE3 verification into the organised destination without
    ///   modifying the source or overwriting any existing file.
    /// - [`ImportMode::Move`]: requires `options.allow_delete_source == true`; deletes each
    ///   source RAW and its sidecars only after verified copy and catalog commit succeed.
    ///
    /// A per-file failure does not abort the run — it is recorded and reported, because a
    /// single damaged card must not stop the rest of the import (spec section 4).
    pub fn import_folder(&mut self, dir: &Path, options: &ImportOptions) -> Result<ImportReport> {
        if !dir.is_dir() {
            return Err(Error::io(dir, "not a directory"));
        }
        importing::validate_import_options(options, /*require_move_consent=*/ true)?;

        let started = Instant::now();
        let mut report = ImportReport {
            mode: options.mode,
            ..Default::default()
        };
        self.pending_decode_failures.clear();
        self.pending_preview_failures.clear();

        if options.mode == ImportMode::AddInPlace {
            let mut files = Vec::new();
            collect_files(dir, options, &mut files)?;
            files.sort();
            report.visited = files.len();

            for path in &files {
                if !options.attempt_unknown_extensions && !looks_like_raw(path) {
                    report.skipped_not_raw += 1;
                    continue;
                }
                match self.import_file(path, options) {
                    Ok(outcome) => match outcome {
                        ImportOutcome::Imported { photo_id, .. } => {
                            let parsed = PhotoId::parse(&photo_id).expect("id we just produced");
                            report.imported.push(self.describe_imported(
                                &parsed,
                                path,
                                path,
                                Vec::new(),
                            )?);
                        }
                        ImportOutcome::Duplicate {
                            photo_id,
                            path: existing,
                        } => {
                            let parsed = PhotoId::parse(&photo_id).expect("id from the catalog");
                            report.duplicates.push(DuplicatePhoto {
                                path: path.clone(),
                                photo_id: parsed,
                                same_content_different_path: path.as_path() != Path::new(&existing) && path.canonicalize().ok() != Path::new(&existing).canonicalize().ok(),
                            });
                        }
                        ImportOutcome::Failed { reason, .. } => {
                            report.failures.push(ImportFailure {
                                path: path.clone(),
                                reason,
                            });
                        }
                    },
                    Err(e) => {
                        report.failures.push(ImportFailure {
                            path: path.clone(),
                            reason: e.to_string(),
                        });
                    }
                }
            }
        } else {
            self.execute_transfer_import(dir, options, &mut report)?;
        }

        report.decode_failures = std::mem::take(&mut self.pending_decode_failures);
        report.preview_failures = std::mem::take(&mut self.pending_preview_failures);
        // Count previews from the catalog rather than from a counter incremented during
        // the walk, so the reported number cannot drift from what is actually stored.
        report.previews_cached = self.count_previews(&report.imported);
        report.previews_unavailable = report
            .imported
            .iter()
            .filter(|p| !self.has_preview(&p.photo_id))
            .count();
        report.elapsed = started.elapsed();
        Ok(report)
    }

    /// Execute a Copy, Move, or Managed import using the validated plan.
    fn execute_transfer_import(
        &mut self,
        dir: &Path,
        options: &ImportOptions,
        report: &mut ImportReport,
    ) -> Result<()> {
        let scan = self.scan_import_folder(dir, options, /*compute_hashes=*/ true)?;
        let plan = self.plan_import_from_scan(&scan, options)?;
        report.visited = scan.visited;
        report.skipped_not_raw = scan.skipped_not_raw;

        let mut cand_by_source: std::collections::HashMap<&Path, &ImportCandidate> =
            std::collections::HashMap::with_capacity(scan.candidates.len());
        for cand in &scan.candidates {
            cand_by_source.insert(cand.source_path.as_path(), cand);
        }
        let mut imported_by_dest: std::collections::HashMap<PathBuf, PhotoId> =
            std::collections::HashMap::new();

        for item in plan.items {
            match item.action {
                PlannedImportAction::Failure { reason } => {
                    let _ = self.catalog.log_import_failure(&item.source_path, &reason);
                    report.failures.push(ImportFailure {
                        path: item.source_path,
                        reason,
                    });
                }
                PlannedImportAction::DuplicatePath { existing_photo_id } => {
                    report.duplicates.push(DuplicatePhoto {
                        path: item.source_path,
                        photo_id: existing_photo_id,
                        same_content_different_path: false,
                    });
                }
                PlannedImportAction::DuplicateContent {
                    existing_photo_id,
                    existing_path,
                } => {
                    let photo_id = existing_photo_id
                        .or_else(|| imported_by_dest.get(&existing_path).copied())
                        .or_else(|| {
                            self.catalog
                                .photo_by_path(&existing_path)
                                .ok()
                                .flatten()
                                .map(|r| r.photo_id)
                        });
                    if let Some(id) = photo_id {
                        report.duplicates.push(DuplicatePhoto {
                            path: item.source_path,
                            photo_id: id,
                            same_content_different_path: true,
                        });
                    } else {
                        // Earlier identical file in the same batch failed or collided; skip
                        // without copying or deleting source.
                        let reason = format!(
                            "duplicate content of {} (which was not imported)",
                            existing_path.display()
                        );
                        let _ = self.catalog.log_import_failure(&item.source_path, &reason);
                        report.failures.push(ImportFailure {
                            path: item.source_path,
                            reason,
                        });
                    }
                }
                PlannedImportAction::Collision { reason } => {
                    let _ = self.catalog.log_import_failure(&item.source_path, &reason);
                    report.collisions.push(ImportCollision {
                        source_path: item.source_path,
                        destination_path: item.destination_path,
                        reason,
                    });
                }
                PlannedImportAction::Import => {
                    let Some(cand) = cand_by_source.get(item.source_path.as_path()) else {
                        continue;
                    };
                    let hash = cand
                        .content_hash
                        .as_ref()
                        .expect("transfer scan always computes hashes");

                    // Step 1: Verified copy of RAW + every sidecar.
                    let created_sidecars = match importing::transfer_photo_and_sidecars(
                        &item.source_path,
                        &item.destination_path,
                        hash,
                        cand.file_size,
                        &item.sidecars,
                    ) {
                        Ok(sc) => sc,
                        Err(e) => {
                            let reason = e.to_string();
                            let _ = self.catalog.log_import_failure(&item.source_path, &reason);
                            report.failures.push(ImportFailure {
                                path: item.source_path,
                                reason,
                            });
                            continue;
                        }
                    };

                    // Step 2: Insert the destination path into the catalog.
                    let dest_meta = fs::metadata(&item.destination_path);
                    let dest_mtime = dest_meta
                        .ok()
                        .and_then(|m| m.modified().ok())
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|d| d.as_secs() as i64)
                        .or(cand.file_mtime_unix);
                    let cam_xyz = format_camera_matrix(&cand.file_info.cam_xyz);
                    let input = PhotoInput {
                        path: &item.destination_path,
                        file_size: cand.file_size,
                        file_mtime_unix: dest_mtime,
                        import_mode: options.mode,
                        content_hash: hash,
                        metadata: &cand.metadata,
                        data_maximum: cand.file_info.data_maximum,
                        raw_count: cand.file_info.raw_count,
                        is_foveon: cand.file_info.is_foveon,
                        cam_xyz,
                        engine_version: ENGINE_VERSION,
                    };

                    match self.catalog.insert_photo_with_duplicates(&input, options.allow_duplicates) {
                        Ok(ImportDecision::Inserted(id)) => {
                            imported_by_dest.insert(item.destination_path.clone(), id);
                            report.sidecars_transferred += created_sidecars.len();

                            // Step 3 (Move only): delete verified source files ONLY after
                            // verified copy AND catalog commit both succeeded.
                            if options.mode == ImportMode::Move && options.allow_delete_source {
                                match fs::remove_file(&item.source_path) {
                                    Ok(()) => {
                                        report.sources_deleted += 1;
                                        for (sc_src, _) in &item.sidecars {
                                            if let Err(e) = fs::remove_file(sc_src) {
                                                let reason = format!(
                                                    "copied and catalogued, but could not delete \
                                                     source sidecar {}: {e}",
                                                    sc_src.display()
                                                );
                                                let _ = self
                                                    .catalog
                                                    .log_import_failure(sc_src, &reason);
                                                report.failures.push(ImportFailure {
                                                    path: sc_src.clone(),
                                                    reason,
                                                });
                                            }
                                        }
                                    }
                                    Err(e) => {
                                        let reason = format!(
                                            "verified copy succeeded and was catalogued at {}, \
                                             but source could not be removed: {e}",
                                            item.destination_path.display()
                                        );
                                        let _ = self
                                            .catalog
                                            .log_import_failure(&item.source_path, &reason);
                                        report.failures.push(ImportFailure {
                                            path: item.source_path.clone(),
                                            reason,
                                        });
                                    }
                                }
                            }

                            let _ = self.post_insert_hooks(&id, &item.destination_path, options);
                            report.imported.push(self.describe_imported(
                                &id,
                                &item.destination_path,
                                &item.source_path,
                                created_sidecars,
                            )?);
                        }
                        Ok(ImportDecision::DuplicateContent { photo_id, .. }) => {
                            // Remove the newly copied files so we never leave uncatalogued
                            // duplicates behind; source stays untouched.
                            for sc in &created_sidecars {
                                let _ = fs::remove_file(sc);
                            }
                            let _ = fs::remove_file(&item.destination_path);
                            report.duplicates.push(DuplicatePhoto {
                                path: item.source_path,
                                photo_id,
                                same_content_different_path: true,
                            });
                        }
                        Ok(ImportDecision::DuplicatePath { photo_id }) => {
                            for sc in &created_sidecars {
                                let _ = fs::remove_file(sc);
                            }
                            let _ = fs::remove_file(&item.destination_path);
                            report.duplicates.push(DuplicatePhoto {
                                path: item.source_path,
                                photo_id,
                                same_content_different_path: false,
                            });
                        }
                        Err(e) => {
                            // Catalog insert failed: clean up destination copy and leave
                            // source completely untouched!
                            for sc in &created_sidecars {
                                let _ = fs::remove_file(sc);
                            }
                            let _ = fs::remove_file(&item.destination_path);
                            let reason = e.to_string();
                            let _ = self.catalog.log_import_failure(&item.source_path, &reason);
                            report.failures.push(ImportFailure {
                                path: item.source_path,
                                reason,
                            });
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn post_insert_hooks(&mut self, id: &PhotoId, path: &Path, options: &ImportOptions) -> Result<()> {
        self.ingest_source_metadata(id, path)?;
        if options.extract_previews {
            match self.cache_preview(id, path) {
                Ok(true) => {}
                Ok(false) => {
                    if options.render_missing_thumbnails {
                        if let Err(e) = self.cache_render_thumbnail(id, path) {
                            self.pending_preview_failures.push(ImportFailure {
                                path: path.to_path_buf(),
                                reason: format!("could not generate a render thumbnail: {e}"),
                            });
                        }
                    }
                }
                Err(e) => {
                    self.pending_preview_failures.push(ImportFailure {
                        path: path.to_path_buf(),
                        reason: e.to_string(),
                    });
                }
            }
        }
        if options.verify_decode {
            // Asks only whether the file can be read, so it keeps the default highlight mode:
            // a sensor layout the chosen mode rejects does not make the file damaged.
            if let Err(e) = latent_render::decode_to_working_space(
                path,
                &latent_render::DecodeOptions::preview(),
            ) {
                let reason = e.to_string();
                let _ = self.catalog.log_import_failure(path, &reason);
                self.pending_decode_failures.push(ImportFailure {
                    path: path.to_path_buf(),
                    reason,
                });
            }
        }
        Ok(())
    }

    fn count_previews(&self, imported: &[ImportedPhoto]) -> usize {
        imported
            .iter()
            .filter(|p| self.has_preview(&p.photo_id))
            .count()
    }

    fn has_preview(&self, id: &PhotoId) -> bool {
        self.catalog.preview(id).map(|p| p.is_some()).unwrap_or(false)
    }

    fn describe_imported(
        &self,
        id: &PhotoId,
        path: &Path,
        source_path: &Path,
        sidecars: Vec<PathBuf>,
    ) -> Result<ImportedPhoto> {
        let record = self
            .catalog
            .photo(id)?
            .ok_or_else(|| Error::NotFound(format!("photo {id} disappeared during import")))?;
        let hash = ContentHash::from_hex(record.content_hash.clone());
        Ok(ImportedPhoto {
            photo_id: *id,
            path: path.to_path_buf(),
            source_path: source_path.to_path_buf(),
            sidecars,
            content_hash: hash,
            file_size: record.file_size,
            camera: record.metadata.camera(),
            dimensions: (record.metadata.width, record.metadata.height),
        })
    }

    /// Import a single file in place. Public because the CLI and the tests drive it directly.
    pub fn import_file(&mut self, path: &Path, options: &ImportOptions) -> Result<ImportOutcome> {
        // Identify before hashing: identification reads a few kilobytes of headers, while
        // hashing reads the whole file. Doing it in this order means a folder full of
        // non-image files costs almost nothing.
        let (metadata, file_info) = match identify(path) {
            Ok(v) => v,
            Err(e) => {
                if e.is_per_file() {
                    self.catalog.log_import_failure(path, &e.to_string())?;
                    return Ok(ImportOutcome::Failed {
                        path: path.display().to_string(),
                        reason: e.to_string(),
                    });
                }
                return Err(e);
            }
        };

        // Preserve the selected directory spelling for sidecars and batch renames.
        let absolute = std::path::absolute(path).map_err(|e| Error::io(path, e))?;
        let catalog_path = if path.is_relative() && self.catalog.photo_by_path(path)?.is_some() {
            path
        } else {
            absolute.as_path()
        };
        let content_hash = hash_file(path)?;
        let fs_meta = fs::metadata(path).map_err(|e| Error::io(path, e))?;
        let file_size = fs_meta.len();
        let file_mtime_unix = fs_meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64);

        let cam_xyz = format_camera_matrix(&file_info.cam_xyz);

        let input = PhotoInput {
            path: catalog_path,
            file_size,
            file_mtime_unix,
            import_mode: ImportMode::AddInPlace,
            content_hash: &content_hash,
            metadata: &metadata,
            data_maximum: file_info.data_maximum,
            raw_count: file_info.raw_count,
            is_foveon: file_info.is_foveon,
            cam_xyz,
            engine_version: ENGINE_VERSION,
        };

        match self.catalog.insert_photo_with_duplicates(&input, options.allow_duplicates)? {
            ImportDecision::Inserted(id) => {
                self.post_insert_hooks(&id, path, options)?;
                Ok(ImportOutcome::Imported {
                    photo_id: id.to_hex(),
                    path: path.display().to_string(),
                })
            }
            ImportDecision::DuplicateContent {
                photo_id,
                existing_path,
            } => Ok(ImportOutcome::Duplicate {
                photo_id: photo_id.to_hex(),
                path: existing_path.display().to_string(),
            }),
            ImportDecision::DuplicatePath { photo_id } => Ok(ImportOutcome::Duplicate {
                photo_id: photo_id.to_hex(),
                path: path.display().to_string(),
            }),
        }
    }

    /// Render at preview quality, box-downsample and store as a thumbnail labelled as a
    /// Latent render. Used for files that carry no embedded preview of their own.
    fn cache_render_thumbnail(&mut self, id: &PhotoId, path: &Path) -> Result<bool> {
        let prefs = prefs::Preferences::load(self)?;
        let working = latent_render::decode_to_working_space(
            path,
            &DecodeOptions { highlight: self.highlight, ..DecodeOptions::preview() },
        )?;
        let options = latent_render::RenderOptions {
            exposure_mode: ExposureMode::Auto,
            precision: DisplayPrecision::Display8,
            ..Default::default()
        };
        let output = latent_render::render_working(&working, &self.display, &options, path)?;
        let jpeg = latent_render::export::encode_thumbnail_jpeg(
            &output.image,
            prefs.thumbnail_max_edge,
            prefs.thumbnail_quality,
        )?;
        let (w, h) = thumbnail_dimensions(&output.image, prefs.thumbnail_max_edge);
        self.catalog.save_preview(
            id,
            PreviewKind::LatentRender.storage_key(),
            "JPEG",
            w,
            h,
            &jpeg,
            ENGINE_VERSION,
        )?;
        self.enforce_disk_cache_from_prefs()?;
        Ok(true)
    }

    /// Extract and store the embedded camera preview. Returns whether one was stored.
    ///
    /// A file with no preview at all is `Ok(false)` — normal, and the grid shows a labelled
    /// placeholder. An unreadable or undisplayable preview is `Err`, which the caller reports
    /// rather than swallowing, because silently showing nothing is how a photographer ends up
    /// wondering whether the import worked.
    fn cache_preview(&mut self, id: &PhotoId, path: &Path) -> Result<bool> {
        let Some(preview) = embedded_preview(path)? else {
            return Ok(false);
        };
        self.catalog.save_preview(
            id,
            preview.provenance.storage_key(),
            &preview.format,
            preview.width,
            preview.height,
            &preview.bytes,
            ENGINE_VERSION,
        )?;
        self.enforce_disk_cache_from_prefs()?;
        Ok(true)
    }

    /// A cached thumbnail for the grid, if one exists.
    ///
    /// Returns `Ok(None)` when there is no cached preview; the caller shows a placeholder
    /// rather than inventing an image.
    pub fn thumbnail(&self, id: &PhotoId) -> Result<Option<Thumbnail>> {
        let Some(record) = self.catalog.preview(id)? else {
            return Ok(None);
        };
        let Some(bytes) = self.catalog.load_preview(id)? else {
            return Ok(None);
        };
        // The provenance comes from what was stored, not from an assumption: a cached
        // Latent render must never be presented as a camera preview or vice versa.
        let provenance = if record.kind == PreviewKind::LatentRender.storage_key() {
            PreviewKind::LatentRender
        } else {
            PreviewKind::EmbeddedCameraPreview
        };
        let provenance_label = match provenance {
            PreviewKind::EmbeddedCameraPreview => PreviewKind::EmbeddedCameraPreview.label(),
            PreviewKind::LatentRender => {
                "Latent render preview — reduced resolution, not an export-quality render"
            }
        };
        Ok(Some(Thumbnail {
            bytes,
            format: record.format.clone(),
            width: record.width,
            height: record.height,
            provenance,
            provenance_label,
        }))
    }

    /// Decode a photo through the real pipeline and render it to the display profile.
    ///
    /// This is the only path that produces a [`PreviewKind::LatentRender`] image. Identical
    /// RGB8 requests are served from the render cache. A different edit of the same file
    /// re-renders from a cached scene-linear working image when one is warm, and only
    /// re-reads the original after a working-cache miss. Camera JPEG previews are never
    /// promoted to a Latent render.
    pub fn render(&self, id: &PhotoId, request: &RenderRequest) -> Result<RenderedPhoto> {
        let record = self
            .catalog
            .photo(id)?
            .ok_or_else(|| Error::NotFound(format!("no photo with id {id} in this catalog")))?;
        let mut request = *request;
        // A slider drag supplies an override so the catalog is not written per tick.
        // Those frames are never asked for twice, so caching them only clones pixels.
        let live_override = request.edits_override.is_some();
        if request.edits_override.is_none() {
            request.edits_override = Some(self.edit(id)?);
        }
        let lut = self.loaded_lut(id)?;
        self.render_path_with_lut(
            &record.file_path,
            &request,
            lut.as_ref().map(|(l, i)| (l, *i)),
            live_override,
        )
    }

    /// Render a file that is not necessarily in the catalog. Used by the CLI and by tests.
    pub fn render_path(&self, path: &Path, request: &RenderRequest) -> Result<RenderedPhoto> {
        self.render_path_with_lut(path, request, None, false)
    }

    fn render_path_with_lut(
        &self,
        path: &Path,
        request: &RenderRequest,
        lut: Option<(&latent_edit::Lut, f32)>,
        live_override: bool,
    ) -> Result<RenderedPhoto> {
        // Lightroom and Capture One keep the working image and recompute the develop
        // result. Cloning every intermediate slider frame into the RGB cache is what
        // made the viewer hitch.
        let cache_result = !live_override;
        let mut key = String::new();
        if cache_result {
            key = memory_cache::render_cache_key(path, request, &self.display);
            if let Some((lut_ref, intensity)) = lut {
                key.push_str(&format!(
                    "|lut:{}:{:.4}:{}",
                    lut_ref.title.clone().unwrap_or_default(),
                    intensity,
                    lut_ref.size()
                ));
            }
            if let Ok(mut cache) = self.render_cache.lock() {
                if let Some((image, provenance, report)) = cache.get(&key) {
                    return Ok(RenderedPhoto {
                        image,
                        provenance,
                        report,
                    });
                }
            }
        }

        let mut options = request.to_render_options();
        options.edits = request.edits_override.unwrap_or_default();
        let (working, reused) = self.working_image(path, &request.decode, request.max_edge)?;
        let RenderResult { image, mut report } =
            self.render_working_with_fallback(working.as_ref(), &options, path, lut)?;
        if reused {
            report.working_reused = true;
            report.timings.identify = Duration::ZERO;
            report.timings.decode = Duration::ZERO;
            report.timings.to_working_space = Duration::ZERO;
            report.timings.total = report.timings.tone_map + report.timings.colour_manage;
        }
        let rendered = RenderedPhoto {
            image,
            provenance: report.provenance,
            report,
        };
        if cache_result {
            if let Ok(mut cache) = self.render_cache.lock() {
                cache.insert(
                    key,
                    rendered.image.clone(),
                    rendered.provenance,
                    rendered.report.clone(),
                );
            }
        }
        Ok(rendered)
    }

    /// Apply memory / disk / concurrency limits from preferences.
    pub(crate) fn apply_resource_limits(&mut self, prefs: &prefs::Preferences) -> Result<()> {
        let budget = effective_memory_budget_bytes(prefs);
        if let Ok(mut cache) = self.render_cache.lock() {
            cache.set_budget_bytes(budget);
        }
        if let Ok(mut cache) = self.working_cache.lock() {
            cache.set_budget_bytes(budget);
        }
        self.background_limit
            .set_max(prefs.background_concurrency);
        if let Some(mb) = prefs.disk_cache_limit_mb {
            self.catalog
                .enforce_disk_cache_limit(u64::from(mb) * 1024 * 1024)?;
        }
        Ok(())
    }

    fn enforce_disk_cache_from_prefs(&mut self) -> Result<()> {
        let prefs = prefs::Preferences::load(self)?;
        if let Some(mb) = prefs.disk_cache_limit_mb {
            self.catalog
                .enforce_disk_cache_limit(u64::from(mb) * 1024 * 1024)?;
        }
        Ok(())
    }

    /// Empty the in-memory render and working-image caches without touching disk previews.
    pub fn clear_render_cache(&self) {
        if let Ok(mut cache) = self.render_cache.lock() {
            cache.clear();
        }
        if let Ok(mut cache) = self.working_cache.lock() {
            cache.clear();
        }
    }

    /// Fetch or decode the scene-linear working image for this path and decode options.
    ///
    /// Returns `true` when the decode was served from cache. When `max_edge` is set, the
    /// returned image is the downscaled interactive copy; the native decode is cached too
    /// so a later full-size refine does not have to start from the RAW if it used the same
    /// decode options.
    fn working_image(
        &self,
        path: &Path,
        decode: &DecodeOptions,
        max_edge: Option<u32>,
    ) -> Result<(Arc<latent_render::WorkingImage>, bool)> {
        let native_key = memory_cache::working_cache_key(path, decode, 0);
        let mut reused = false;
        let native = if let Ok(mut cache) = self.working_cache.lock() {
            if let Some(hit) = cache.get(&native_key) {
                reused = true;
                hit
            } else {
                drop(cache);
                let decoded = Arc::new(latent_render::decode_to_working_space(path, decode)?);
                if let Ok(mut cache) = self.working_cache.lock() {
                    cache.insert(native_key, Arc::clone(&decoded));
                }
                decoded
            }
        } else {
            Arc::new(latent_render::decode_to_working_space(path, decode)?)
        };

        let Some(max_edge) = max_edge.filter(|edge| *edge > 0) else {
            return Ok((native, reused));
        };
        let longest = native.image.width().max(native.image.height());
        if longest <= max_edge {
            return Ok((native, reused));
        }

        let small_key = memory_cache::working_cache_key(path, decode, max_edge);
        if let Ok(mut cache) = self.working_cache.lock() {
            if let Some(hit) = cache.get(&small_key) {
                return Ok((hit, true));
            }
        }
        let small = Arc::new(native.downscale_to_max_edge(max_edge)?);
        if let Ok(mut cache) = self.working_cache.lock() {
            cache.insert(small_key, Arc::clone(&small));
        }
        Ok((small, reused))
    }

    /// Render a working image, falling back to the CPU if a GPU request cannot run.
    fn render_working_with_fallback(
        &self,
        working: &latent_render::WorkingImage,
        options: &RenderOptions,
        path: &Path,
        lut: Option<(&latent_edit::Lut, f32)>,
    ) -> Result<RenderResult> {
        let attempt = |opts: &RenderOptions| match lut {
            Some(spec) => latent_render::render_working_with_lut(
                working,
                &self.display,
                opts,
                path,
                Some(spec),
            ),
            None => latent_render::render_working(working, &self.display, opts, path),
        };
        match attempt(options) {
            Ok(result) => Ok(result),
            Err(Error::Gpu(detail)) if options.mode == latent_render::RenderMode::Gpu => {
                let mut cpu = *options;
                cpu.mode = latent_render::RenderMode::Cpu;
                let mut result = attempt(&cpu)?;
                if !result.report.intent_note.is_empty() {
                    result.report.intent_note.push(' ');
                }
                result.report.intent_note.push_str(&format!(
                    "GPU render failed ({detail}); this image was rendered on the CPU."
                ));
                Ok(result)
            }
            Err(err) => Err(err),
        }
    }

    /// In-memory render cache accounting for diagnostics.
    pub fn memory_cache_stats(&self) -> MemoryCacheStats {
        self.render_cache
            .lock()
            .map(|c| c.stats())
            .unwrap_or_default()
    }

    /// Current background concurrency limit.
    pub fn background_concurrency(&self) -> u32 {
        self.background_limit.max()
    }

    /// Shared background concurrency gate (for CLI/shell workers).
    pub fn background_limit(&self) -> Arc<ConcurrencyLimit> {
        Arc::clone(&self.background_limit)
    }

    /// Run `f` under the background concurrency limit.
    pub fn with_background_slot<R>(&self, f: impl FnOnce() -> R) -> R {
        self.background_limit.run(f)
    }

    /// Re-check which catalogued originals are currently reachable, and update the catalog.
    ///
    /// This only reads file metadata. Nothing is deleted or unlinked when a file is
    /// missing: an unmounted drive is a normal state, and Latent must not treat it as a
    /// reason to forget the photo.
    pub fn refresh_availability(&mut self) -> Result<AvailabilityReport> {
        let records = self.catalog.photos(SortOrder::ImportOrderAsc)?;
        let mut report = AvailabilityReport::default();
        for r in &records {
            let exists = r.file_path.is_file();
            if exists != r.online {
                self.catalog.set_online(&r.photo_id, exists)?;
            }
            if exists {
                report.online += 1;
            } else {
                report.missing.push(r.file_path.clone());
            }
        }
        report.checked = records.len();
        Ok(report)
    }

    /// Set the star rating for a photo (0-5, where 0 means unrated).
    pub fn set_rating(&mut self, id: &PhotoId, rating: u8) -> Result<()> {
        self.catalog.set_rating(id, rating)?;
        let _ = self.edit_store.apply_local_culling(&id.to_hex(), Some(rating), None, None, None);
        self.maybe_auto_write_xmp(id)
    }

    /// Set the color label for a photo (0 = none, 1-5 = red/orange/yellow/green/blue).
    pub fn set_color_label(&mut self, id: &PhotoId, label: u8) -> Result<()> {
        self.catalog.set_color_label(id, label)?;
        let _ = self.edit_store.apply_local_culling(&id.to_hex(), None, Some(label), None, None);
        self.maybe_auto_write_xmp(id)
    }

    /// Set the pick flag for a photo (-1 = reject, 0 = unflagged, 1 = pick).
    pub fn set_pick_flag(&mut self, id: &PhotoId, flag: i8) -> Result<()> {
        self.catalog.set_pick_flag(id, flag)?;
        let _ = self.edit_store.apply_local_culling(&id.to_hex(), None, None, Some(flag), None);
        self.maybe_auto_write_xmp(id)
    }

    /// Add a keyword to a photo. Creates the keyword if it doesn't exist.
    pub fn add_keyword(&mut self, id: &PhotoId, keyword: &str) -> Result<()> {
        self.catalog.add_keyword(id, keyword)?;
        if let Ok(kws) = self.catalog.keywords(id) {
            let _ = self.edit_store.apply_local_culling(&id.to_hex(), None, None, None, Some(&kws));
        }
        self.maybe_auto_write_xmp(id)
    }

    /// Remove a keyword from a photo.
    pub fn remove_keyword(&mut self, id: &PhotoId, keyword: &str) -> Result<()> {
        self.catalog.remove_keyword(id, keyword)?;
        if let Ok(kws) = self.catalog.keywords(id) {
            let _ = self.edit_store.apply_local_culling(&id.to_hex(), None, None, None, Some(&kws));
        }
        self.maybe_auto_write_xmp(id)
    }

    /// Pull any culling metadata changes received from paired mobile devices in `sync.sqlite`
    /// back into the desktop catalog. Returns the number of photos updated.
    pub fn sync_culling_from_edit_store(&mut self) -> Result<usize> {
        let assets = self.edit_store.assets().map_err(editing::store_err)?;
        let mut updated = 0;
        for a in assets {
            if !a.shared {
                continue;
            }
            let Some(pid) = PhotoId::parse(&a.asset_id) else { continue };
            let Some(rec) = self.catalog.photo(&pid)? else { continue };
            let mut changed = false;
            if rec.rating != a.rating {
                self.catalog.set_rating(&pid, a.rating)?;
                changed = true;
            }
            if rec.color_label != a.color_label {
                self.catalog.set_color_label(&pid, a.color_label)?;
                changed = true;
            }
            if rec.pick_flag != a.pick_flag {
                self.catalog.set_pick_flag(&pid, a.pick_flag)?;
                changed = true;
            }
            if changed {
                updated += 1;
            }
        }
        Ok(updated)
    }

    /// Get all keywords for a photo.
    pub fn keywords(&self, id: &PhotoId) -> Result<Vec<String>> {
        self.catalog.keywords(id)
    }

    /// List all smart collections.
    pub fn collections(&self) -> Result<Vec<latent_catalog::Collection>> {
        self.catalog.collections()
    }

    /// Create a new smart collection.
    pub fn create_collection(
        &mut self,
        name: &str,
        filter: &latent_catalog::PhotoFilter,
        sort: latent_catalog::SortOrder,
    ) -> Result<i64> {
        self.catalog.create_collection(name, filter, sort)
    }

    /// Update an existing smart collection.
    pub fn update_collection(
        &mut self,
        id: i64,
        name: &str,
        filter: &latent_catalog::PhotoFilter,
        sort: latent_catalog::SortOrder,
    ) -> Result<()> {
        self.catalog.update_collection(id, name, filter, sort)
    }

    /// Delete a smart collection.
    pub fn delete_collection(&mut self, id: i64) -> Result<()> {
        self.catalog.delete_collection(id)
    }

    /// Get photos from a smart collection.
    pub fn collection_photos(&self, collection: &latent_catalog::Collection) -> Result<Vec<PhotoSummary>> {
        let records = self.catalog.photos_filtered(collection.sort, &collection.filter)?;
        let mut out = Vec::with_capacity(records.len());
        for r in &records {
            let has_preview = self.catalog.preview(&r.photo_id)?.is_some();
            out.push(PhotoSummary::from_record(r, has_preview));
        }
        Ok(out)
    }

    /// Find photos with duplicate content (same content_hash). Returns groups of photo IDs.
    pub fn find_duplicates(&self) -> Result<Vec<Vec<PhotoId>>> {
        self.catalog.find_duplicates()
    }

    /// Relink a photo to a new file path. Used when the original file has moved.
    pub fn relink_photo(&mut self, id: &PhotoId, new_path: &Path) -> Result<()> {
        let path = new_path.canonicalize().map_err(|e| Error::io(new_path, e))?;
        self.catalog.relink_photo(id, &path)
    }

    /// Remember the preferred copy in a duplicate group.
    pub fn choose_keeper(&mut self, id: &PhotoId) -> Result<()> {
        self.catalog.choose_keeper(id)
    }

    /// Everything a diagnostics panel or a bug report needs, without any file paths or
    /// personal metadata beyond what the caller already has.
    pub fn diagnostics(&self) -> Result<String> {
        let health = self.check_health()?;
        let integrity = &health.catalog;
        let prefs = prefs::Preferences::load(self)?;
        let cache = self.catalog.cache_stats()?;
        let mem = self.memory_cache_stats();
        let (major, minor) = latent_color::lcms_version();
        Ok(format!(
            "Latent {engine}\n\
             decoder: {decoder}\n\
             colour management: Little CMS {major}.{minor}\n\
             working space: {ws} ({wsv})\n\
             display transform: {dt}\n\
             display profile: {display}\n\
             catalog: {cat}\n\
             edit store: {edit_store}\n\
             asset directory: {assets}\n\
             schema version: {schema}\n\
             preferences: {prefs}\n\
             preview cache: {cache}\n\
             render cache: {mem}\n\
             background concurrency: {bg}\n\
             {integrity}\n\
             {edit_health}\n",
            edit_store = self.edit_store_path.display(),
            engine = ENGINE_VERSION,
            decoder = decoder_summary(),
            ws = latent_color::WORKING_SPACE_NAME,
            wsv = latent_color::WORKING_SPACE_VERSION,
            dt = latent_color::DISPLAY_TRANSFORM_NAME,
            display = self.display_profile_label(),
            cat = self
                .catalog
                .path()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "(in memory)".to_string()),
            assets = self.catalog.asset_dir().display(),
            schema = integrity.schema_version,
            prefs = prefs.describe(),
            cache = cache.summary(),
            mem = mem.summary(),
            bg = self.background_concurrency(),
            integrity = integrity.summary(),
            edit_health = health.edit_store.summary(),
        ))
    }

    /// Mutable catalog access, for tests that need to seed a preview row directly.
    #[doc(hidden)]
    pub fn catalog_mut_for_test(&mut self) -> &mut Catalog {
        &mut self.catalog
    }

    /// Read-only access to the catalog, for the CLI's inspection commands.
    ///
    /// Deliberately returns `&Catalog` and not `&mut`: writes go through [`Library`] so
    /// that every path that changes the catalog is visible in one place.
    pub fn catalog(&self) -> &Catalog {
        &self.catalog
    }
}

/// Outcome of an availability sweep.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AvailabilityReport {
    /// Rows checked.
    pub checked: usize,
    /// Files present.
    pub online: usize,
    /// Paths that could not be found.
    pub missing: Vec<PathBuf>,
}

/// Dimensions a thumbnail will have after box-downscaling to `max_edge`.
fn thumbnail_dimensions(image: &latent_core::image::ImageRgb8, max_edge: u32) -> (u32, u32) {
    let longest = image.width().max(image.height());
    if longest <= max_edge || longest == 0 {
        return (image.width(), image.height());
    }
    let scale = f64::from(max_edge) / f64::from(longest);
    (
        ((f64::from(image.width()) * scale).round() as u32).max(1),
        ((f64::from(image.height()) * scale).round() as u32).max(1),
    )
}

/// Walk `dir` collecting regular files.
///
/// Symlinks are not followed, so a link pointing outside the folder — or at a network
/// mount — cannot pull files into an import the user did not choose.
pub(crate) fn collect_files(dir: &Path, options: &ImportOptions, out: &mut Vec<PathBuf>) -> Result<()> {
    let entries = fs::read_dir(dir).map_err(|e| Error::io(dir, e))?;
    for entry in entries {
        let entry = entry.map_err(|e| Error::io(dir, e))?;
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if !options.include_hidden && name.starts_with('.') {
            continue;
        }
        let file_type = entry.file_type().map_err(|e| Error::io(&path, e))?;
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_dir() {
            if options.recursive {
                collect_files(&path, options, out)?;
            }
        } else if file_type.is_file() {
            out.push(path);
        }
    }
    Ok(())
}

/// Render the decoder's camera matrix as a stable string, for diagnostics.
fn format_camera_matrix(cam_xyz: &[[f32; 3]; 4]) -> String {
    let mut parts = Vec::with_capacity(12);
    for row in cam_xyz.iter().take(4) {
        for v in row.iter().take(3) {
            parts.push(format!("{v:.6}"));
        }
    }
    parts.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use latent_dng_fixture::{Cfa, FixtureSpec, Pattern};

    struct TempLibrary {
        dir: PathBuf,
        library: Library,
    }

    impl TempLibrary {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("latent-app-test-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(dir.join("assets")).unwrap();
            let library = Library::open(
                &dir.join("test.latent"),
                &dir.join("assets"),
                None,
            )
            .expect("library opens");
            TempLibrary { dir, library }
        }

        fn photos_dir(&self) -> PathBuf {
            let p = self.dir.join("photos");
            fs::create_dir_all(&p).unwrap();
            p
        }
    }

    impl Drop for TempLibrary {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn write_fixture(dir: &Path, name: &str, level: u16) -> PathBuf {
        let path = dir.join(name);
        let spec = FixtureSpec {
            width: 32,
            height: 24,
            cfa: Cfa::Grbg,
            pattern: Pattern::NeutralRamp { bands: 4, max: level },
            white_level: 16383,
            ..Default::default()
        };
        latent_dng_fixture::write_dng(&path, &spec).unwrap();
        path
    }

    #[test]
    fn the_default_fallback_display_profile_is_announced_as_a_fallback() {
        let t = TempLibrary::new("fallback-label");
        assert!(
            t.library.display_profile_label().contains("fallback"),
            "rendering against sRGB because no profile was found must be visible: {}",
            t.library.display_profile_label()
        );
    }

    #[test]
    fn a_file_with_no_embedded_preview_is_reported_as_having_none() {
        // The synthetic fixtures carry no preview IFD, which is the case this test pins:
        // import must succeed, must say the preview is unavailable, and must NOT invent a
        // thumbnail. The positive side of the preview path (a real JPEG payload being
        // stored, hashed, labelled and read back) is covered by the latent-catalog tests.
        let mut t = TempLibrary::new("no-preview");
        let photos = t.photos_dir();
        let file = write_fixture(&photos, "a.dng", 8000);

        // Thumbnail generation off, so this test observes the raw "no embedded preview"
        // case; with generation on (the default) the grid gets a labelled Latent render
        // instead, which is covered by its own test.
        let report = t
            .library
            .import_folder(
                &photos,
                &ImportOptions {
                    render_missing_thumbnails: false,
                    ..ImportOptions::default()
                },
            )
            .unwrap();
        assert_eq!(report.imported.len(), 1, "{}", report.summary());
        assert_eq!(report.failures, vec![]);
        assert_eq!(report.decode_failures, vec![]);
        assert_eq!(report.preview_failures, vec![]);
        assert_eq!(report.skipped_not_raw, 0);
        assert_eq!(report.previews_cached, 0);
        assert_eq!(
            report.previews_unavailable, 1,
            "the report must say the preview is unavailable rather than staying silent"
        );
        assert!(report.summary().contains("1 unavailable"), "{}", report.summary());

        let id = report.imported[0].photo_id;
        assert!(
            t.library.thumbnail(&id).unwrap().is_none(),
            "no thumbnail must be fabricated for a file that has none"
        );
        assert!(file.exists(), "the original must still be there");
    }

    #[test]
    fn a_stored_preview_carries_its_provenance_label_through_to_the_caller() {
        // Exercises the labelled-thumbnail contract using the catalog's own preview store,
        // which is the path a real camera JPEG takes. The label is the mechanism that stops
        // a camera preview from being passed off as a Latent render.
        let mut t = TempLibrary::new("preview-label");
        let photos = t.photos_dir();
        write_fixture(&photos, "a.dng", 8000);
        let report = t
            .library
            .import_folder(&photos, &ImportOptions::default())
            .unwrap();
        let id = report.imported[0].photo_id;

        t.library
            .catalog_mut_for_test()
            .save_preview(
                &id,
                PreviewKind::EmbeddedCameraPreview.storage_key(),
                "JPEG",
                160,
                120,
                b"\xff\xd8\xff\xe0payload",
                ENGINE_VERSION,
            )
            .unwrap();

        let thumb = t.library.thumbnail(&id).unwrap().expect("a stored preview is returned");
        assert_eq!(thumb.provenance, PreviewKind::EmbeddedCameraPreview);
        assert_eq!(thumb.format, "JPEG");
        assert_eq!((thumb.width, thumb.height), (160, 120));
        assert!(
            thumb.provenance_label.contains("not a Latent render"),
            "a camera preview must be labelled as not a Latent render, got {:?}",
            thumb.provenance_label
        );
    }

    #[test]
    fn import_is_idempotent_and_reports_duplicates_instead_of_duplicating() {
        let mut t = TempLibrary::new("idempotent");
        let photos = t.photos_dir();
        write_fixture(&photos, "a.dng", 8000);
        write_fixture(&photos, "b.dng", 4000);

        let opts = ImportOptions::default();
        let first = t.library.import_folder(&photos, &opts).unwrap();
        assert_eq!(first.imported.len(), 2, "{}", first.summary());

        let second = t.library.import_folder(&photos, &opts).unwrap();
        assert_eq!(second.imported.len(), 0, "re-import must add nothing");
        assert_eq!(second.duplicates.len(), 2);
        assert!(second.duplicates.iter().all(|d| !d.same_content_different_path));
        assert_eq!(t.library.photo_count().unwrap(), 2);
    }

    #[test]
    fn duplicate_import_keeper_and_relink_preserve_both_originals() {
        let mut t = TempLibrary::new("copies");
        let dir = t.photos_dir();
        let a = write_fixture(&dir, "a.dng", 8000);
        let b = dir.join("b.dng");
        fs::copy(&a, &b).unwrap();
        let opts = ImportOptions { allow_duplicates: true, ..Default::default() };
        assert_eq!(t.library.import_folder(&dir, &opts).unwrap().imported.len(), 2);
        assert_eq!(t.library.import_folder(&dir, &opts).unwrap().duplicates.len(), 2);
        let groups = t.library.find_duplicates().unwrap();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].len(), 2);
        let id = t.library.catalog().photo_by_path(&b).unwrap().unwrap().photo_id;
        t.library.choose_keeper(&id).unwrap();
        t.library.set_rating(&id, 4).unwrap();
        let moved = dir.join("renamed.dng");
        fs::rename(&b, &moved).unwrap();
        assert_eq!(t.library.refresh_availability().unwrap().missing.len(), 1);
        let wrong = write_fixture(&dir, "wrong.dng", 5000);
        assert!(t.library.relink_photo(&id, &wrong).is_err());
        assert!(t.library.relink_photo(&id, &a).is_err());
        t.library.relink_photo(&id, &moved).unwrap();
        let reopened = Library::open(&t.dir.join("test.latent"), &t.dir.join("assets"), None).unwrap();
        let p = reopened.catalog().photo(&id).unwrap().unwrap();
        assert!(reopened.catalog().is_keeper(&id).unwrap());
        assert_eq!((p.rating, p.online, p.file_name.as_str()), (4, true, "renamed.dng"));
        assert_eq!(p.file_path, moved.canonicalize().unwrap());
        let meta = fs::metadata(&moved).unwrap();
        assert_eq!(p.file_size, meta.len());
        assert_eq!(p.file_mtime_unix, Some(meta.modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64));
        assert_eq!(fs::read(&a).unwrap(), fs::read(&moved).unwrap());
        fs::copy(&a, &b).unwrap();
        assert!(matches!(t.library.import_file(&b, &opts).unwrap(), ImportOutcome::Imported { .. }));
        assert_eq!(t.library.find_duplicates().unwrap()[0].len(), 3);
    }

    #[test]
    fn an_unsupported_file_is_reported_clearly_and_does_not_abort_the_run() {
        let mut t = TempLibrary::new("unsupported");
        let photos = t.photos_dir();
        write_fixture(&photos, "good.dng", 8000);
        // A file with a RAW extension but text contents: the decoder must reject it by
        // content, and the run must continue to the good file.
        fs::write(photos.join("broken.dng"), b"this is not a RAW file at all").unwrap();

        let report = t
            .library
            .import_folder(&photos, &ImportOptions::default())
            .unwrap();
        assert_eq!(report.imported.len(), 1, "{}", report.summary());
        assert_eq!(report.failures.len(), 1);
        let failure = &report.failures[0];
        assert_eq!(failure.path.file_name().unwrap(), "broken.dng");
        assert!(
            !failure.reason.is_empty(),
            "a rejected file must come with a reason"
        );
        assert!(
            failure.reason.contains("broken.dng"),
            "the reason should name the file: {}",
            failure.reason
        );

        // The failure must also be in the durable import log.
        let log = t.library.recent_imports(10).unwrap();
        assert!(log.iter().any(|e| e.outcome == "failed"
            && e.file_path.file_name().unwrap() == "broken.dng"));
    }

    #[test]
    fn header_only_import_catalogues_a_truncated_file_and_says_it_was_not_verified() {
        // This is the honest description of the default behaviour, and the reason the
        // --verify option exists: identify reads only the headers, so a file truncated
        // after its IFD passes. Import must not claim to have validated pixel data it
        // never read.
        let mut t = TempLibrary::new("truncated-header-only");
        let photos = t.photos_dir();
        let good = write_fixture(&photos, "good.dng", 8000);
        let bytes = fs::read(&good).unwrap();
        fs::write(photos.join("truncated.dng"), &bytes[..bytes.len() / 2]).unwrap();

        let report = t
            .library
            .import_folder(&photos, &ImportOptions::default())
            .unwrap();
        assert_eq!(report.imported.len(), 2, "{}", report.summary());
        assert_eq!(report.failures.len(), 0);
        assert_eq!(
            report.decode_failures.len(),
            0,
            "without verification, no decode was attempted so nothing can be reported"
        );

        // Rendering is where the damage shows up, with a clear message.
        let id = report
            .imported
            .iter()
            .find(|p| p.path.file_name().unwrap() == "truncated.dng")
            .unwrap()
            .photo_id;
        let err = t.library.render(&id, &RenderRequest::default()).unwrap_err();
        assert!(
            matches!(err, latent_core::error::Error::MalformedInput { .. }),
            "a truncated file must be reported as malformed at render time, got: {err}"
        );
    }

    #[test]
    fn verify_decode_catches_a_truncated_file_at_import_time() {
        let mut t = TempLibrary::new("verify-decode");
        let photos = t.photos_dir();
        let good = write_fixture(&photos, "good.dng", 8000);
        let bytes = fs::read(&good).unwrap();
        fs::write(photos.join("truncated.dng"), &bytes[..bytes.len() / 2]).unwrap();

        let report = t
            .library
            .import_folder(
                &photos,
                &ImportOptions {
                    verify_decode: true,
                    ..Default::default()
                },
            )
            .unwrap();

        // Both files still get a catalog row: the truncated file does exist, and hiding it
        // would be worse than reporting it.
        assert_eq!(report.imported.len(), 2, "{}", report.summary());
        assert_eq!(report.failures.len(), 0, "headers were fine, so nothing was rejected");
        assert_eq!(report.decode_failures.len(), 1, "{}", report.summary());
        let bad = &report.decode_failures[0];
        assert_eq!(bad.path.file_name().unwrap(), "truncated.dng");
        assert!(
            bad.reason.contains("truncated or corrupt"),
            "the reason should say what is wrong, got: {}",
            bad.reason
        );
        assert!(report.summary().contains("UNDECODABLE"), "{}", report.summary());

        // And it is in the durable import log too, so it survives a restart.
        let log = t.library.recent_imports(20).unwrap();
        assert!(
            log.iter().any(|e| e.outcome == "failed"
                && e.file_path.file_name().unwrap() == "truncated.dng"),
            "a verified decode failure must be recorded in the import log"
        );
    }

    #[test]
    fn non_raw_files_are_counted_as_skipped_not_as_failures() {
        let mut t = TempLibrary::new("skipped");
        let photos = t.photos_dir();
        write_fixture(&photos, "a.dng", 8000);
        fs::write(photos.join("notes.txt"), b"hello").unwrap();
        fs::write(photos.join("a.xmp"), b"<x:xmpmeta/>").unwrap();

        let report = t
            .library
            .import_folder(&photos, &ImportOptions::default())
            .unwrap();
        assert_eq!(report.imported.len(), 1);
        assert_eq!(report.skipped_not_raw, 2);
        assert_eq!(report.failures.len(), 0, "sidecars are not failures");

        // With the flag on, they are attempted and reported honestly instead.
        let mut t2 = TempLibrary::new("skipped-attempted");
        let photos2 = t2.photos_dir();
        write_fixture(&photos2, "a.dng", 8000);
        fs::write(photos2.join("notes.txt"), b"hello").unwrap();
        let report2 = t2.library.import_folder(
            &photos2,
            &ImportOptions {
                attempt_unknown_extensions: true,
                ..Default::default()
            },
        ).unwrap();
        assert_eq!(report2.skipped_not_raw, 0);
        assert_eq!(report2.failures.len(), 1);
        assert_eq!(report2.imported.len(), 1);
    }

    #[test]
    fn hidden_files_and_symlinks_are_left_alone() {
        let mut t = TempLibrary::new("hidden");
        let photos = t.photos_dir();
        write_fixture(&photos, "a.dng", 8000);
        write_fixture(&photos, ".hidden.dng", 8000);

        let report = t
            .library
            .import_folder(&photos, &ImportOptions::default())
            .unwrap();
        assert_eq!(report.imported.len(), 1, "hidden files are skipped by default");

        let report = t.library.import_folder(
            &photos,
            &ImportOptions {
                include_hidden: true,
                ..Default::default()
            },
        ).unwrap();
        // Both files are now seen again: a.dng matches by path and .hidden.dng has byte
        // identical content, so it matches by hash. Neither adds a row, which is the
        // correct non-lossy outcome for a duplicate.
        assert_eq!(report.imported.len(), 0);
        assert_eq!(report.duplicates.len(), 2);
        assert_eq!(t.library.photo_count().unwrap(), 1);
    }

    #[test]
    fn recursion_can_be_turned_off() {
        let mut t = TempLibrary::new("recursive");
        let photos = t.photos_dir();
        write_fixture(&photos, "top.dng", 8000);
        let sub = photos.join("2026-01-01");
        fs::create_dir_all(&sub).unwrap();
        write_fixture(&sub, "nested.dng", 4000);

        let flat = t.library.import_folder(
            &photos,
            &ImportOptions {
                recursive: false,
                ..Default::default()
            },
        ).unwrap();
        assert_eq!(flat.imported.len(), 1);

        let deep = t
            .library
            .import_folder(&photos, &ImportOptions::default())
            .unwrap();
        assert_eq!(deep.imported.len(), 1, "the nested file should now be picked up");
        assert_eq!(t.library.photo_count().unwrap(), 2);
    }

    #[test]
    fn rendering_a_catalogued_photo_produces_a_labelled_latent_render() {
        let mut t = TempLibrary::new("render");
        let photos = t.photos_dir();
        write_fixture(&photos, "a.dng", 8000);
        let report = t
            .library
            .import_folder(&photos, &ImportOptions::default())
            .unwrap();
        let id = report.imported[0].photo_id;

        let rendered = t.library.render(&id, &RenderRequest::default()).unwrap();
        assert_eq!(rendered.provenance, PreviewKind::LatentRender);
        assert!(rendered.image.width() > 0);
        assert_eq!(
            rendered.image.data().len() as usize,
            (rendered.image.width() * rendered.image.height() * 3) as usize
        );
        let text = rendered.report.describe();
        assert!(text.contains("LibRaw demosaic"), "{text}");
        assert!(text.contains("ACEScg"), "{text}");
        assert!(text.contains("ProPhoto"), "{text}");
        // The working space must still hold out-of-range scene light before tone mapping,
        // which is the check that the pipeline is not clipping early.
        assert!(
            rendered.report.scene_linear_range.1 > 0.0,
            "scene-linear max is {}, expected some signal",
            rendered.report.scene_linear_range.1
        );
    }

    #[test]
    fn rendering_an_unknown_id_is_a_clear_not_found() {
        let t = TempLibrary::new("render-missing");
        let bogus = PhotoId::derive("nope", "nope", Path::new("/nope"));
        let err = t.library.render(&bogus, &RenderRequest::default()).unwrap_err();
        assert!(matches!(err, Error::NotFound(_)), "got {err}");
    }

    #[test]
    fn preview_quality_renders_smaller_images_faster() {
        let mut t = TempLibrary::new("preview-quality");
        let photos = t.photos_dir();
        write_fixture(&photos, "a.dng", 8000);
        let report = t
            .library
            .import_folder(&photos, &ImportOptions::default())
            .unwrap();
        let id = report.imported[0].photo_id;

        let full = t.library.render(&id, &RenderRequest::default()).unwrap();
        let request = RenderRequest::preview();
        assert!(request.is_preview_quality(), "the request should describe itself");
        let half = t.library.render(&id, &request).unwrap();
        assert!(half.report.decode.half_size, "the preview path must say it was half size");
        assert!(!full.report.decode.half_size);
        assert!(
            half.image.pixel_count() < full.image.pixel_count(),
            "half-size decode produced {} pixels vs {}",
            half.image.pixel_count(),
            full.image.pixel_count()
        );
    }

    #[test]
    fn a_second_edit_reuses_the_decoded_working_image() {
        let mut t = TempLibrary::new("working-reuse");
        let photos = t.photos_dir();
        write_fixture(&photos, "a.dng", 8000);
        let report = t
            .library
            .import_folder(&photos, &ImportOptions::default())
            .unwrap();
        let id = report.imported[0].photo_id;

        let mut request = RenderRequest::preview();
        let first = t.library.render(&id, &request).unwrap();
        assert!(!first.report.working_reused);

        request.edits_override = Some(EditParams {
            exposure: 0.75,
            ..EditParams::default()
        });
        let second = t.library.render(&id, &request).unwrap();
        assert!(second.report.working_reused);
        assert_eq!(second.report.timings.decode, Duration::ZERO);
        assert!(
            second.report.describe().contains("reused cached scene-linear"),
            "{}",
            second.report.describe()
        );
        assert_ne!(first.image.data(), second.image.data());
    }

    #[test]
    fn interactive_max_edge_caps_the_preview_without_changing_half_size_preview() {
        let mut t = TempLibrary::new("interactive-edge");
        let photos = t.photos_dir();
        write_fixture(&photos, "a.dng", 8000);
        let report = t
            .library
            .import_folder(&photos, &ImportOptions::default())
            .unwrap();
        let id = report.imported[0].photo_id;

        let half = t.library.render(&id, &RenderRequest::preview()).unwrap();
        let mut capped = RenderRequest::default();
        capped.max_edge = Some(8);
        let small = t.library.render(&id, &capped).unwrap();
        assert!(small.image.width() <= 8 && small.image.height() <= 8);
        assert!(
            small.image.width() < half.image.width() || small.image.height() < half.image.height()
        );
        assert!(!small.report.decode.half_size);

        capped.edits_override = Some(EditParams {
            exposure: 0.4,
            ..EditParams::default()
        });
        let again = t.library.render(&id, &capped).unwrap();
        assert!(again.report.working_reused);
        assert_ne!(small.image.data(), again.image.data());
    }

    #[test]
    fn a_viewer_sized_interactive_preview_stays_on_the_working_image() {
        let mut t = TempLibrary::new("viewer-proxy");
        let photos = t.photos_dir();
        write_fixture(&photos, "a.dng", 8000);
        let report = t
            .library
            .import_folder(&photos, &ImportOptions::default())
            .unwrap();
        let id = report.imported[0].photo_id;

        let mut request = RenderRequest::interactive();
        request.max_edge = Some(8);
        let first = t.library.render(&id, &request).unwrap();
        assert!(first.image.width() <= 8 && first.image.height() <= 8);

        request.edits_override = Some(EditParams {
            exposure: 0.5,
            ..EditParams::default()
        });
        let second = t.library.render(&id, &request).unwrap();
        assert!(second.report.working_reused);
        assert_eq!(second.image.width(), first.image.width());
        assert_eq!(second.image.height(), first.image.height());
        assert_ne!(first.image.data(), second.image.data());
    }

    #[test]
    fn a_gpu_request_still_produces_a_latent_render() {
        let mut t = TempLibrary::new("gpu-or-cpu");
        let photos = t.photos_dir();
        write_fixture(&photos, "a.dng", 8000);
        let report = t
            .library
            .import_folder(&photos, &ImportOptions::default())
            .unwrap();
        let id = report.imported[0].photo_id;
        let mut request = RenderRequest::interactive();
        request.mode = latent_render::RenderMode::Gpu;
        let rendered = t.library.render(&id, &request).unwrap();
        assert_eq!(rendered.provenance, PreviewKind::LatentRender);
        assert!(rendered.image.width() > 0);
        assert!(
            matches!(
                rendered.report.backend,
                latent_render::RenderMode::Gpu | latent_render::RenderMode::Cpu
            ),
            "backend {:?}",
            rendered.report.backend
        );
        if rendered.report.backend == latent_render::RenderMode::Cpu {
            assert!(
                rendered.report.intent_note.contains("rendered on the CPU"),
                "{}",
                rendered.report.intent_note
            );
        }
    }

    #[test]
    fn availability_sweep_marks_missing_files_without_deleting_them() {
        let mut t = TempLibrary::new("availability");
        let photos = t.photos_dir();
        let a = write_fixture(&photos, "a.dng", 8000);
        write_fixture(&photos, "b.dng", 4000);
        t.library
            .import_folder(&photos, &ImportOptions::default())
            .unwrap();
        assert_eq!(t.library.photo_count().unwrap(), 2);

        // Simulate an unmounted volume by moving one original out of reach. The catalog row
        // must survive: Latent must not forget a photo because a drive went away.
        let parked = t.dir.join("parked.dng");
        fs::rename(&a, &parked).unwrap();

        let report = t.library.refresh_availability().unwrap();
        assert_eq!(report.checked, 2);
        assert_eq!(report.online, 1);
        assert_eq!(report.missing.len(), 1);
        assert_eq!(t.library.photo_count().unwrap(), 2, "the row must not be deleted");

        let summaries = t.library.photos(SortOrder::FileNameAsc).unwrap();
        assert!(summaries.iter().any(|s| !s.online));
        assert!(summaries.iter().any(|s| s.online));

        fs::rename(&parked, &a).unwrap();
        let report = t.library.refresh_availability().unwrap();
        assert_eq!(report.online, 2);
        assert!(t.library.photos(SortOrder::FileNameAsc).unwrap().iter().all(|s| s.online));
    }

    #[test]
    fn diagnostics_name_the_real_libraries_in_use() {
        let t = TempLibrary::new("diagnostics");
        let text = t.library.diagnostics().unwrap();
        assert!(text.contains("LibRaw"), "{text}");
        assert!(text.contains("Little CMS"), "{text}");
        assert!(text.contains("ACEScg"), "{text}");
        assert!(text.contains("integrity_check=ok"), "{text}");
        assert!(
            text.contains(&format!("schema version: {}", latent_catalog::CURRENT_SCHEMA_VERSION)),
            "{text}"
        );
    }

    #[test]
    fn walking_a_folder_that_does_not_exist_is_an_io_error() {
        let mut t = TempLibrary::new("no-dir");
        let err = t
            .library
            .import_folder(&t.dir.join("missing"), &ImportOptions::default())
            .unwrap_err();
        assert!(matches!(err, Error::Io { .. }), "got {err}");
    }

    #[test]
    fn the_camera_matrix_is_recorded_for_diagnostics() {
        let mut t = TempLibrary::new("cam-xyz");
        let photos = t.photos_dir();
        write_fixture(&photos, "a.dng", 8000);
        let report = t
            .library
            .import_folder(&photos, &ImportOptions::default())
            .unwrap();
        let id = report.imported[0].photo_id;
        let record = t.library.catalog().photo(&id).unwrap().unwrap();
        assert_eq!(
            record.cam_xyz.split(' ').count(),
            12,
            "expected 12 matrix values, got {:?}",
            record.cam_xyz
        );
    }

    #[test]
    fn the_camera_matrix_formatter_handles_zeros() {
        let m = [[0.0f32; 3]; 4];
        assert_eq!(format_camera_matrix(&m).split(' ').count(), 12);
    }

    #[test]
    fn switching_display_profiles_updates_renders_and_rejects_corrupt_icc() {
        let mut t = TempLibrary::new("display-switch");
        let photos = t.photos_dir();
        let path = photos.join("patches.dng");
        let spec = FixtureSpec {
            width: 32,
            height: 24,
            cfa: Cfa::Grbg,
            pattern: Pattern::PrimaryPatches { max: 14000 },
            white_level: 16383,
            ..Default::default()
        };
        latent_dng_fixture::write_dng(&path, &spec).unwrap();
        let imp = t
            .library
            .import_folder(&photos, &ImportOptions::default())
            .unwrap();
        let id = imp.imported[0].photo_id;

        assert!(t.library.display_profile_is_fallback());
        let r_srgb = t.library.render(&id, &RenderRequest::preview()).unwrap();

        // Switch to Display P3.
        let p3 = latent_color::cms::display_p3_profile_bytes().unwrap();
        t.library.set_display_profile(Some(p3)).unwrap();
        assert!(!t.library.display_profile_is_fallback());
        assert!(t.library.display_profile_label().contains("Display P3"));
        assert!(t.library.diagnostics().unwrap().contains("Display P3"));
        let p3_fp = t.library.display_profile_fingerprint().unwrap();
        let r_p3 = t.library.render(&id, &RenderRequest::preview()).unwrap();
        assert_ne!(
            r_srgb.image.data(),
            r_p3.image.data(),
            "Display P3 monitor must produce distinct pixel values from sRGB"
        );

        // Corrupt bytes must fail and preserve the currently active Display P3 profile.
        assert!(t.library.set_display_profile(Some(vec![0x55; 256])).is_err());
        assert_eq!(t.library.display_profile_fingerprint().as_deref(), Some(p3_fp.as_str()));

        // Switch to Adobe RGB (1998).
        let adobe = latent_color::cms::adobe_rgb_profile_bytes().unwrap();
        t.library.set_display_profile(Some(adobe)).unwrap();
        assert!(t.library.display_profile_label().contains("Adobe RGB"));
        let r_adobe = t.library.render(&id, &RenderRequest::preview()).unwrap();
        assert_ne!(r_p3.image.data(), r_adobe.image.data());

        // Switching to None returns cleanly to the labelled sRGB fallback.
        t.library.set_display_profile(None).unwrap();
        assert!(t.library.display_profile_is_fallback());
        assert!(t.library.display_profile_label().contains("fallback"));
        let r_back = t.library.render(&id, &RenderRequest::preview()).unwrap();
        assert_eq!(r_srgb.image.data(), r_back.image.data());
    }
}
