//! What the linked LibRaw build can do.
//!
//! Spec section 4 is explicit that "an extension is not proof of compatibility", so
//! everything here is a *hint* used to build UI affordances (file-picker filters, a
//! supported-cameras list in diagnostics). The authoritative test of whether a file can
//! be decoded is to identify it, which is what import does.

use std::ffi::CStr;
use std::path::Path;

use crate::ffi;

/// File extensions Latent's file dialog offers when picking RAW files.
///
/// This is a picker filter, not a capability list. Import attempts to identify whatever
/// the user selects regardless of extension, and reports per-file failures from the
/// decoder.
pub const KNOWN_RAW_EXTENSIONS: &[&str] = &[
    "3fr", "arw", "cr2", "cr3", "crw", "dcr", "dng", "erf", "fff", "iiq", "k25", "kdc", "mef",
    "mos", "mrw", "nef", "nrw", "orf", "pef", "ptx", "raf", "raw", "rw2", "rwl", "sr2", "srf",
    "srw", "x3f",
];

/// Version string of the LibRaw build actually linked, e.g. `"0.22.3-Release"`.
pub fn libraw_version() -> String {
    unsafe {
        let p = ffi::latent_raw_libraw_version();
        if p.is_null() {
            return "unknown".into();
        }
        CStr::from_ptr(p).to_string_lossy().into_owned()
    }
}

/// Packed LibRaw version number.
pub fn libraw_version_number() -> i32 {
    unsafe { ffi::latent_raw_libraw_version_number() }
}

/// Number of cameras the linked LibRaw build knows about.
pub fn camera_count() -> usize {
    let n = unsafe { ffi::latent_raw_camera_count() };
    if n < 0 {
        0
    } else {
        n as usize
    }
}

/// The camera names the linked LibRaw build reports, in its own order.
pub fn supported_cameras() -> Vec<String> {
    let list = unsafe { ffi::latent_raw_camera_list() };
    if list.is_null() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(camera_count());
    unsafe {
        let mut i = 0;
        loop {
            let p = *list.add(i);
            if p.is_null() {
                break;
            }
            out.push(CStr::from_ptr(p).to_string_lossy().into_owned());
            i += 1;
            // Defensive bound: LibRaw's list is NUL-terminated, but an unterminated list
            // must not spin forever.
            if i > 100_000 {
                break;
            }
        }
    }
    out
}

/// True when the decoder's camera table mentions `needle` as a substring, case
/// insensitively.
///
/// A hint only. Cameras are listed under manufacturer-specific spellings that do not
/// always match the `Make`/`Model` strings in a file, so a `false` here does not mean the
/// file cannot be decoded.
pub fn camera_in_libraw_table(needle: &str) -> bool {
    let needle = needle.trim().to_lowercase();
    if needle.is_empty() {
        return false;
    }
    supported_cameras()
        .iter()
        .any(|c| c.to_lowercase().contains(&needle))
}

/// True when the path's extension is in [`KNOWN_RAW_EXTENSIONS`].
pub fn looks_like_raw(path: &Path) -> bool {
    let Some(ext) = path.extension() else {
        return false;
    };
    let ext = ext.to_string_lossy().to_lowercase();
    KNOWN_RAW_EXTENSIONS.iter().any(|e| *e == ext)
}

/// A short description of the decoder for the UI's about/diagnostics panel.
pub fn decoder_summary() -> String {
    format!(
        "LibRaw {} ({} cameras in its table)",
        libraw_version(),
        camera_count()
    )
}

/// Readiness of one priority camera against the linked LibRaw build (spec §4 / P4-1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PriorityCameraStatus {
    /// Human-readable camera name.
    pub name: &'static str,
    /// Native RAW format extension.
    pub format: &'static str,
    /// Whether the camera shoots native DNG (decoded via LibRaw's generic DNG pipeline even
    /// without a camera-specific row).
    pub is_native_dng: bool,
    /// Matching rows found in the linked LibRaw camera table.
    pub matched_entries: Vec<String>,
}

impl PriorityCameraStatus {
    /// True when the linked LibRaw build has either an explicit camera-table row or native DNG support.
    pub fn decoder_ready(&self) -> bool {
        !self.matched_entries.is_empty() || self.is_native_dng
    }
}

/// Audit the owner's six P4-1 priority cameras against the linked LibRaw camera table.
pub fn audit_priority_cameras() -> Vec<PriorityCameraStatus> {
    let table = supported_cameras();
    let specs: &[(&str, &str, bool, &[&str])] = &[
        ("Panasonic Lumix S9", "RW2", false, &["dc-s9", "lumix s9"]),
        ("Panasonic Lumix S1R II", "RW2", false, &["dc-s1rm2", "s1r ii", "s1rii", "s1rm2"]),
        ("Canon PowerShot V1", "CR3", false, &["powershot v1"]),
        ("OM System TG-7", "ORF", false, &["tg-7"]),
        ("Ricoh GR IV", "DNG", true, &["gr iv"]),
        ("Ricoh GR Digital IV", "DNG", true, &["gr digital iv", "gr digital 4"]),
    ];
    specs
        .iter()
        .map(|&(name, format, is_native_dng, needles)| {
            let matched_entries = table
                .iter()
                .filter(|entry| {
                    let lower = entry.to_ascii_lowercase();
                    needles.iter().any(|n| lower.contains(n))
                })
                .cloned()
                .collect();
            PriorityCameraStatus {
                name,
                format,
                is_native_dng,
                matched_entries,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_linked_libraw_reports_a_real_version_and_camera_table() {
        let v = libraw_version();
        assert!(!v.is_empty() && v != "unknown", "no LibRaw version reported");
        assert!(
            libraw_version_number() > 0,
            "LibRaw reported version {v} but version number {}",
            libraw_version_number()
        );
        // LibRaw's table covers several hundred cameras; a suspiciously small number
        // means the wrong build got linked.
        assert!(
            camera_count() > 300,
            "only {} cameras in the table; is this the expected LibRaw build?",
            camera_count()
        );
        assert_eq!(supported_cameras().len(), camera_count());
    }

    #[test]
    fn the_camera_table_contains_well_known_families() {
        // The priority cameras from spec section 4 span these manufacturers. This does
        // not prove any particular model works -- only a real file can do that -- but an
        // empty match for a whole manufacturer would mean the table is not loaded.
        for family in ["Canon", "Panasonic", "Olympus", "Ricoh"] {
            assert!(
                camera_in_libraw_table(family),
                "no {family} entries in the LibRaw camera table"
            );
        }
        assert!(!camera_in_libraw_table(""));
        assert!(!camera_in_libraw_table("Definitely Not A Camera Model"));
    }

    #[test]
    fn extension_filtering_is_case_insensitive() {
        assert!(looks_like_raw(Path::new("/a/b/IMG_0001.DNG")));
        assert!(looks_like_raw(Path::new("/a/b/img_0001.rw2")));
        assert!(looks_like_raw(Path::new("/a/b/x.orf")));
        assert!(!looks_like_raw(Path::new("/a/b/notes.txt")));
        assert!(!looks_like_raw(Path::new("/a/b/noextension")));
        assert!(!looks_like_raw(Path::new("/a/b/sidecar.xmp")));
    }

    #[test]
    fn the_decoder_summary_mentions_the_version() {
        let s = decoder_summary();
        assert!(s.starts_with("LibRaw "), "{s}");
        assert!(s.contains("cameras"), "{s}");
    }
}
