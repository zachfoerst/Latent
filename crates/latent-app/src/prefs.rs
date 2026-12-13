//! Performance preferences and cache management.
//!
//! Spec section 6 asks for a memory mode and budget, a disk cache limit, background
//! concurrency limits and a live usage display; spec section 2 asks for "basic performance
//! preferences, local cache and useful error reporting". Phase 2 implements the *storage and
//! plumbing* of those preferences plus cache accounting and clearing, and honours the ones
//! the current renderer can actually act on (thumbnail size and quality, thumbnail generation
//! at import). The memory budget is stored and reported but not yet enforced by a bounded
//! cache; until that cache exists, treating the slider as a hard limit would be a fake
//! control.

use latent_catalog::CacheStats;
use latent_core::error::Result;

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
}

/// The preference set Latent understands today.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Preferences {
    /// Preferred memory budget in MB, or `None` for automatic. Stored and reported; not yet
    /// enforced (see module docs).
    pub memory_budget_mb: Option<u32>,
    /// Longest edge of generated render thumbnails.
    pub thumbnail_max_edge: u32,
    /// JPEG quality of generated render thumbnails.
    pub thumbnail_quality: u8,
    /// Generate render thumbnails at import for files with no embedded preview.
    pub render_thumbnails_on_import: bool,
}

impl Default for Preferences {
    fn default() -> Self {
        Preferences {
            memory_budget_mb: None,
            thumbnail_max_edge: 320,
            thumbnail_quality: 82,
            render_thumbnails_on_import: true,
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
                if n >= 64 && n <= 4096 {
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
        Ok(prefs)
    }

    /// Store the whole set.
    pub fn store(&self, library: &mut Library) -> Result<()> {
        let edge = self.thumbnail_max_edge.clamp(64, 4096);
        let quality = self.thumbnail_quality.clamp(1, 100);
        library.catalog_mut_for_test().set_preference(
            keys::MEMORY_BUDGET_MB,
            &self.memory_budget_mb.map(|v| v.to_string()).unwrap_or_default(),
        )?;
        library
            .catalog_mut_for_test()
            .set_preference(keys::THUMBNAIL_MAX_EDGE, &edge.to_string())?;
        library
            .catalog_mut_for_test()
            .set_preference(keys::THUMBNAIL_QUALITY, &quality.to_string())?;
        library.catalog_mut_for_test().set_preference(
            keys::RENDER_THUMBNAILS_ON_IMPORT,
            if self.render_thumbnails_on_import { "true" } else { "false" },
        )?;
        Ok(())
    }

    /// One-line description for the diagnostics panel, including what is and is not
    /// enforced yet.
    pub fn describe(&self) -> String {
        format!(
            "memory budget: {} | thumbnails: {}px q{} | render thumbnails on import: {} \
             (budget is stored and reported but not enforced: there is no bounded cache yet)",
            self.memory_budget_mb
                .map(|v| format!("{v} MB"))
                .unwrap_or_else(|| "automatic".to_string()),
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

    /// Store preferences.
    pub fn set_preferences(&mut self, prefs: &Preferences) -> Result<()> {
        prefs.store(self)
    }

    /// Size of the disposable preview cache.
    pub fn cache_stats(&self) -> Result<CacheStats> {
        self.catalog.cache_stats()
    }

    /// Empty the disposable preview cache. Photos and edits are untouched; thumbnails are
    /// regenerated on demand.
    pub fn clear_cache(&mut self) -> Result<CacheStats> {
        self.catalog.clear_cache()
    }
}
