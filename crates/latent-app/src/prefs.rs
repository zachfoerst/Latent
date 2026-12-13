//! Performance preferences and cache management.
//!
//! Spec section 6 asks for a memory mode and budget, a disk cache limit, background
//! concurrency limits and a live usage display; spec section 2 asks for "basic performance
//! preferences, local cache and useful error reporting". P2-7 stores those preferences and
//! enforces them: the memory budget bounds the in-memory render cache, the disk cache limit
//! prunes oldest preview payloads, and background concurrency caps parallel background work.

use latent_catalog::CacheStats;
use latent_core::error::Result;

use crate::concurrency::{clamp_concurrency, DEFAULT_BACKGROUND_CONCURRENCY};
use crate::memory_cache::AUTOMATIC_MEMORY_BUDGET_MB;
use crate::Library;

/// Preference keys, as stored in the catalog's `preferences` table.
pub mod keys {
    /// Preferred memory budget in megabytes; empty means automatic.
    pub const MEMORY_BUDGET_MB: &str = "memory_budget_mb";
    /// Longest edge of generated render thumbnails, in pixels.
    pub const THUMBNAIL_MAX_EDGE: &str = "thumbnail_max_edge";
    /// JPEG quality of generated render thumbnails, 1-100.
    pub const THUMBNAIL_QUALITY: &str = "thumbnail_quality";
    /// Whether import generates render thumbnails for files without an embedded preview.
    pub const RENDER_THUMBNAILS_ON_IMPORT: &str = "render_thumbnails_on_import";
    /// Maximum disposable preview cache size on disk in megabytes; empty means unlimited.
    pub const DISK_CACHE_LIMIT_MB: &str = "disk_cache_limit_mb";
    /// Maximum concurrent background tasks (import thumbs, exports, sync helpers).
    pub const BACKGROUND_CONCURRENCY: &str = "background_concurrency";
}

/// The preference set Latent understands today.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Preferences {
    /// Preferred memory budget in MB, or `None` for automatic ([`AUTOMATIC_MEMORY_BUDGET_MB`]).
    /// Enforced by the in-memory render cache (best-effort, not a hard OS cap).
    pub memory_budget_mb: Option<u32>,
    /// Longest edge of generated render thumbnails.
    pub thumbnail_max_edge: u32,
    /// JPEG quality of generated render thumbnails.
    pub thumbnail_quality: u8,
    /// Generate render thumbnails at import for files with no embedded preview.
    pub render_thumbnails_on_import: bool,
    /// Maximum preview-cache size on disk in MB, or `None` for unlimited.
    pub disk_cache_limit_mb: Option<u32>,
    /// Maximum concurrent background tasks.
    pub background_concurrency: u32,
}

impl Default for Preferences {
    fn default() -> Self {
        Preferences {
            memory_budget_mb: None,
            thumbnail_max_edge: 320,
            thumbnail_quality: 82,
            render_thumbnails_on_import: true,
            disk_cache_limit_mb: None,
            background_concurrency: DEFAULT_BACKGROUND_CONCURRENCY,
        }
    }
}

impl Preferences {
    /// Load from the catalog, falling back to defaults for anything absent or unparsable.
    ///
    /// An unparsable value is a corrupt preference, not a reason to refuse to start; it is
    /// replaced by the default on the next save.
    pub fn load(library: &Library) -> Result<Self> {
        let mut prefs = Preferences::default();
        let get = |key: &str| -> Result<Option<String>> { library.catalog().preference(key) };
        if let Some(v) = get(keys::MEMORY_BUDGET_MB)? {
            if !v.is_empty() {
                prefs.memory_budget_mb = v.parse().ok();
            }
        }
        if let Some(v) = get(keys::THUMBNAIL_MAX_EDGE)? {
            if let Ok(n) = v.parse::<u32>() {
                if n >= 64 && n <= 2048 {
                    prefs.thumbnail_max_edge = n;
                }
            }
        }
        if let Some(v) = get(keys::THUMBNAIL_QUALITY)? {
            if let Ok(n) = v.parse::<u8>() {
                if (1..=100).contains(&n) {
                    prefs.thumbnail_quality = n;
                }
            }
        }
        if let Some(v) = get(keys::RENDER_THUMBNAILS_ON_IMPORT)? {
            prefs.render_thumbnails_on_import = v == "true" || v == "1";
        }
        if let Some(v) = get(keys::DISK_CACHE_LIMIT_MB)? {
            if !v.is_empty() {
                prefs.disk_cache_limit_mb = v.parse().ok().filter(|n| *n > 0);
            }
        }
        if let Some(v) = get(keys::BACKGROUND_CONCURRENCY)? {
            if let Ok(n) = v.parse::<u32>() {
                prefs.background_concurrency = clamp_concurrency(n);
            }
        }
        Ok(prefs)
    }

    /// Store the whole set.
    pub fn store(&self, library: &mut Library) -> Result<()> {
        library.catalog_mut_for_test().set_preference(
            keys::MEMORY_BUDGET_MB,
            &self.memory_budget_mb.map(|v| v.to_string()).unwrap_or_default(),
        )?;
        library
            .catalog_mut_for_test()
            .set_preference(keys::THUMBNAIL_MAX_EDGE, &self.thumbnail_max_edge.to_string())?;
        library
            .catalog_mut_for_test()
            .set_preference(keys::THUMBNAIL_QUALITY, &self.thumbnail_quality.to_string())?;
        library.catalog_mut_for_test().set_preference(
            keys::RENDER_THUMBNAILS_ON_IMPORT,
            if self.render_thumbnails_on_import {
                "true"
            } else {
                "false"
            },
        )?;
        library.catalog_mut_for_test().set_preference(
            keys::DISK_CACHE_LIMIT_MB,
            &self
                .disk_cache_limit_mb
                .map(|v| v.to_string())
                .unwrap_or_default(),
        )?;
        library.catalog_mut_for_test().set_preference(
            keys::BACKGROUND_CONCURRENCY,
            &clamp_concurrency(self.background_concurrency).to_string(),
        )?;
        Ok(())
    }

    /// One-line description for the diagnostics panel.
    pub fn describe(&self) -> String {
        let memory = self
            .memory_budget_mb
            .map(|v| format!("{v} MB"))
            .unwrap_or_else(|| format!("automatic ({AUTOMATIC_MEMORY_BUDGET_MB} MB)"));
        let disk = self
            .disk_cache_limit_mb
            .map(|v| format!("{v} MB"))
            .unwrap_or_else(|| "unlimited".to_string());
        format!(
            "memory budget: {memory} (enforced by render cache) | \
             disk cache limit: {disk} | \
             background concurrency: {} | \
             thumbnails: {}px q{} | render thumbnails on import: {}",
            clamp_concurrency(self.background_concurrency),
            self.thumbnail_max_edge,
            self.thumbnail_quality,
            self.render_thumbnails_on_import,
        )
    }
}

impl Library {
    /// Current preferences.
    pub fn preferences(&self) -> Result<Preferences> {
        Preferences::load(self)
    }

    /// Store preferences and apply the resource limits they imply.
    pub fn set_preferences(&mut self, prefs: &Preferences) -> Result<()> {
        let mut prefs = *prefs;
        prefs.background_concurrency = clamp_concurrency(prefs.background_concurrency);
        if let Some(mb) = prefs.disk_cache_limit_mb {
            if mb == 0 {
                prefs.disk_cache_limit_mb = None;
            }
        }
        prefs.store(self)?;
        self.apply_resource_limits(&prefs)?;
        Ok(())
    }

    /// Size of the disposable preview cache.
    pub fn cache_stats(&self) -> Result<CacheStats> {
        self.catalog.cache_stats()
    }

    /// Empty the disposable preview cache. Photos and edits are untouched; thumbnails are
    /// regenerated on demand. Also clears the in-memory render cache.
    pub fn clear_cache(&mut self) -> Result<CacheStats> {
        self.clear_render_cache();
        self.catalog.clear_cache()
    }
}
