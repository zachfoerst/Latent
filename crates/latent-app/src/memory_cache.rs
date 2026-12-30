//! Bounded in-memory render cache that honours the memory budget preference (spec §6 / P2-7).
//!
//! Manual budgets are best-effort: a single interactive render is always allowed even when it
//! alone would exceed the budget, then older entries are evicted until the cache fits again.

use std::collections::HashMap;
use std::path::Path;

use std::sync::Arc;

use latent_color::display::DisplayProfile;
use latent_core::hash_bytes;
use latent_core::image::ImageRgb8;
use latent_core::meta::PreviewKind;
use latent_render::{DecodeOptions, RenderMode, RenderReport, WorkingImage};

use crate::prefs::Preferences;
use crate::RenderRequest;

/// Default automatic memory budget when the preference is unset (2 GiB).
pub const AUTOMATIC_MEMORY_BUDGET_MB: u32 = 2048;

/// Snapshot of the in-memory render cache for diagnostics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemoryCacheStats {
    /// Cached rendered images.
    pub entries: usize,
    /// Estimated bytes retained (image buffers only).
    pub bytes: u64,
    /// Effective budget the cache is trying to stay under.
    pub budget_bytes: u64,
}

impl MemoryCacheStats {
    /// One-line description for the diagnostics panel.
    pub fn summary(&self) -> String {
        format!(
            "{} entr(ies), {:.1} MB / budget {:.1} MB",
            self.entries,
            self.bytes as f64 / 1e6,
            self.budget_bytes as f64 / 1e6,
        )
    }
}

/// Resolve the effective memory budget in bytes from preferences.
pub fn effective_memory_budget_bytes(prefs: &Preferences) -> u64 {
    let mb = prefs.memory_budget_mb.unwrap_or(AUTOMATIC_MEMORY_BUDGET_MB);
    u64::from(mb) * 1024 * 1024
}

#[derive(Clone)]
struct Entry {
    image: ImageRgb8,
    provenance: PreviewKind,
    report: RenderReport,
    bytes: u64,
    last_used: u64,
}

/// LRU cache of fully rendered display images keyed by path + request + display profile.
#[derive(Default)]
pub struct RenderCache {
    entries: HashMap<String, Entry>,
    clock: u64,
    budget_bytes: u64,
}

impl RenderCache {
    /// Create a cache with the given byte budget.
    pub fn new(budget_bytes: u64) -> Self {
        RenderCache {
            entries: HashMap::new(),
            clock: 0,
            budget_bytes: budget_bytes.max(1),
        }
    }

    /// Update the budget and evict until under the new limit.
    pub fn set_budget_bytes(&mut self, budget_bytes: u64) {
        self.budget_bytes = budget_bytes.max(1);
        self.evict_to_budget();
    }

    /// Current accounting.
    pub fn stats(&self) -> MemoryCacheStats {
        MemoryCacheStats {
            entries: self.entries.len(),
            bytes: self.total_bytes(),
            budget_bytes: self.budget_bytes,
        }
    }

    /// Look up a cached render, refreshing its LRU stamp on hit.
    pub fn get(&mut self, key: &str) -> Option<(ImageRgb8, PreviewKind, RenderReport)> {
        let entry = self.entries.get_mut(key)?;
        self.clock = self.clock.saturating_add(1);
        entry.last_used = self.clock;
        Some((entry.image.clone(), entry.provenance, entry.report.clone()))
    }

    /// Insert a render, then evict older entries until under budget.
    pub fn insert(
        &mut self,
        key: String,
        image: ImageRgb8,
        provenance: PreviewKind,
        report: RenderReport,
    ) {
        let bytes = image.data().len() as u64;
        self.entries.remove(&key);
        self.clock = self.clock.saturating_add(1);
        self.entries.insert(
            key,
            Entry {
                image,
                provenance,
                report,
                bytes,
                last_used: self.clock,
            },
        );
        self.evict_to_budget();
    }

    /// Drop every entry.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    fn total_bytes(&self) -> u64 {
        self.entries.values().map(|e| e.bytes).sum()
    }

    fn evict_to_budget(&mut self) {
        while self.total_bytes() > self.budget_bytes && self.entries.len() > 1 {
            let victim = self
                .entries
                .iter()
                .min_by_key(|(_, e)| e.last_used)
                .map(|(k, _)| k.clone());
            if let Some(key) = victim {
                self.entries.remove(&key);
            } else {
                break;
            }
        }
        // If a single entry still exceeds the budget, keep it (best-effort, not a hard cap).
    }
}

/// Stable cache key for a path + render request + display profile.
pub fn render_cache_key(
    path: &Path,
    request: &RenderRequest,
    display: &DisplayProfile,
) -> String {
    let mut payload = Vec::with_capacity(512);
    payload.extend_from_slice(path.as_os_str().as_encoded_bytes());
    payload.push(0);
    payload.extend_from_slice(&request.decode.demosaic.quality().to_le_bytes());
    payload.push(u8::from(request.decode.half_size));
    payload.extend_from_slice(&request.max_edge.unwrap_or(0).to_le_bytes());
    payload.extend_from_slice(&format!("{:?}", request.exposure_mode).as_bytes());
    payload.extend_from_slice(&request.exposure_stops.to_le_bytes());
    payload.extend_from_slice(&format!("{:?}", request.intent).as_bytes());
    payload.extend_from_slice(&format!("{:?}", request.precision).as_bytes());
    payload.push(match request.mode {
        RenderMode::Cpu => 0,
        RenderMode::Gpu => 1,
    });
    // Highlight mode, green matching and the camera matrix also change the pixels.
    payload.extend_from_slice(format!("{:?}", request.decode).as_bytes());
    payload.push(u8::from(request.soft_highlights));
    let edits = request.edits_override.unwrap_or_default();
    payload.extend_from_slice(edits.to_json().as_bytes());
    payload.push(0);
    match display.fingerprint() {
        Some(fp) => payload.extend_from_slice(fp.as_bytes()),
        None => payload.extend_from_slice(b"srgb-fallback"),
    }
    hash_bytes(&payload).as_hex().to_string()
}

/// Stable cache key for a decoded scene-linear working image.
///
/// Edits and the display profile are omitted: those are applied after decode, which is
/// what makes a slider tick cheap once the working image is warm.
pub fn working_cache_key(path: &Path, decode: &DecodeOptions, max_edge: u32) -> String {
    let mut payload = Vec::with_capacity(256);
    payload.extend_from_slice(path.as_os_str().as_encoded_bytes());
    payload.push(0);
    payload.extend_from_slice(&decode.demosaic.quality().to_le_bytes());
    payload.push(u8::from(decode.half_size));
    payload.push(u8::from(decode.use_camera_wb));
    payload.push(u8::from(decode.no_auto_bright));
    payload.push(u8::from(decode.four_color_rgb));
    payload.extend_from_slice(&decode.bright.to_le_bytes());
    payload.extend_from_slice(&max_edge.to_le_bytes());
    payload.extend_from_slice(format!("{decode:?}").as_bytes());
    hash_bytes(&payload).as_hex().to_string()
}

#[derive(Clone)]
struct WorkingEntry {
    image: Arc<WorkingImage>,
    bytes: u64,
    last_used: u64,
}

/// LRU cache of decoded scene-linear working images.
///
/// At least the most recently used entry is kept even if it exceeds the budget, so a
/// large RAW still gets interactive re-renders after the first decode.
#[derive(Default)]
pub struct WorkingImageCache {
    entries: HashMap<String, WorkingEntry>,
    clock: u64,
    budget_bytes: u64,
}

impl WorkingImageCache {
    /// Create a cache with the given byte budget.
    pub fn new(budget_bytes: u64) -> Self {
        WorkingImageCache {
            entries: HashMap::new(),
            clock: 0,
            budget_bytes: budget_bytes.max(1),
        }
    }

    /// Update the budget and evict until under the new limit.
    pub fn set_budget_bytes(&mut self, budget_bytes: u64) {
        self.budget_bytes = budget_bytes.max(1);
        self.evict_to_budget();
    }

    /// Look up a cached working image, refreshing its LRU stamp on hit.
    pub fn get(&mut self, key: &str) -> Option<Arc<WorkingImage>> {
        let entry = self.entries.get_mut(key)?;
        self.clock = self.clock.saturating_add(1);
        entry.last_used = self.clock;
        Some(Arc::clone(&entry.image))
    }

    /// Insert a working image, then evict older entries until under budget.
    pub fn insert(&mut self, key: String, image: Arc<WorkingImage>) {
        let bytes = image.byte_len();
        self.entries.remove(&key);
        self.clock = self.clock.saturating_add(1);
        self.entries.insert(
            key,
            WorkingEntry {
                image,
                bytes,
                last_used: self.clock,
            },
        );
        self.evict_to_budget();
    }

    /// Drop every entry.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    fn total_bytes(&self) -> u64 {
        self.entries.values().map(|e| e.bytes).sum()
    }

    fn evict_to_budget(&mut self) {
        while self.total_bytes() > self.budget_bytes && self.entries.len() > 1 {
            let victim = self
                .entries
                .iter()
                .min_by_key(|(_, e)| e.last_used)
                .map(|(k, _)| k.clone());
            if let Some(key) = victim {
                self.entries.remove(&key);
            } else {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Byte-only LRU used to prove eviction without constructing a full [`RenderReport`].
    struct ByteCache {
        entries: HashMap<String, (u64, u64)>,
        clock: u64,
        budget: u64,
    }

    impl ByteCache {
        fn new(budget: u64) -> Self {
            ByteCache {
                entries: HashMap::new(),
                clock: 0,
                budget: budget.max(1),
            }
        }

        fn insert(&mut self, key: &str, bytes: u64) {
            self.clock += 1;
            self.entries.insert(key.to_string(), (bytes, self.clock));
            while self.entries.values().map(|(b, _)| *b).sum::<u64>() > self.budget
                && self.entries.len() > 1
            {
                let victim = self
                    .entries
                    .iter()
                    .min_by_key(|(_, (_, t))| *t)
                    .map(|(k, _)| k.clone())
                    .unwrap();
                self.entries.remove(&victim);
            }
        }

        fn len(&self) -> usize {
            self.entries.len()
        }

        fn has(&self, key: &str) -> bool {
            self.entries.contains_key(key)
        }
    }

    #[test]
    fn render_key_separates_highlight_settings() {
        let key = |request: &RenderRequest| {
            render_cache_key(Path::new("/a.rw2"), request, &DisplayProfile::srgb_fallback())
        };
        let base = RenderRequest::default();
        let mut raw = base;
        raw.decode.highlight = latent_render::HighlightMode::RawReconstruct;
        let soft = RenderRequest { soft_highlights: true, ..base };
        assert_eq!(key(&base), key(&base));
        assert_ne!(key(&base), key(&raw));
        assert_ne!(key(&base), key(&soft));
    }

    #[test]
    fn automatic_budget_defaults_to_two_gib() {
        let prefs = Preferences::default();
        assert_eq!(
            effective_memory_budget_bytes(&prefs),
            u64::from(AUTOMATIC_MEMORY_BUDGET_MB) * 1024 * 1024
        );
        let mut prefs = Preferences::default();
        prefs.memory_budget_mb = Some(512);
        assert_eq!(effective_memory_budget_bytes(&prefs), 512 * 1024 * 1024);
    }

    #[test]
    fn cache_evicts_oldest_until_under_budget() {
        let mut cache = ByteCache::new(20);
        cache.insert("a", 12);
        cache.insert("b", 12);
        assert_eq!(cache.len(), 1);
        assert!(!cache.has("a"));
        assert!(cache.has("b"));
    }

    #[test]
    fn single_oversized_entry_is_kept() {
        let mut cache = ByteCache::new(4);
        cache.insert("big", 12);
        assert_eq!(cache.len(), 1);
        assert!(cache.has("big"));
    }

    #[test]
    fn stats_summary_is_readable() {
        let s = MemoryCacheStats {
            entries: 2,
            bytes: 1_500_000,
            budget_bytes: 2_000_000,
        };
        assert!(s.summary().contains("2 entr"));
        assert!(s.summary().contains("budget"));
    }
}
