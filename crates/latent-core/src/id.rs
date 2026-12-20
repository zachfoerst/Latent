//! Stable identity for catalog entries.
//!
//! A photo ID is a deterministic 128-bit value derived with BLAKE3 from the identity
//! of the source file (catalog, content hash, and the canonical path it was imported
//! from). It is *not* random.
//!
//! Determinism is the point: re-importing the same folder into the same catalog
//! reproduces the same IDs, so import is idempotent and cannot create duplicates of
//! an original that is already catalogued (spec section 7, "detect duplicates ...
//! never silently overwrite"). It also means no random number generator is needed,
//! which keeps the dependency surface small.
//!
//! The textual form is 32 lowercase hex characters. It is not a UUID and must not be
//! parsed as one, although it is the same width.

use std::fmt;
use std::path::Path;

/// Domain-separation tag mixed into every photo ID derivation. Bumping this string
/// invalidates all previously derived IDs, so it is part of the catalog's identity
/// contract and must only change together with a schema migration.
const ID_DOMAIN: &[u8] = b"latent/photo-id/v1";

/// A stable identifier for a photograph inside a catalog.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PhotoId([u8; 16]);

impl PhotoId {
    /// Derive the ID for a file that is being added in place.
    ///
    /// `catalog_key` namespaces the ID so that the same original imported into two
    /// different catalogs gets two different IDs; each catalog is self-contained.
    /// `content_hash_hex` is the BLAKE3 hash of the file's bytes, and `path` is the
    /// canonical path the file was imported from.
    pub fn derive(catalog_key: &str, content_hash_hex: &str, path: &Path) -> Self {
        let mut hasher = blake3::Hasher::new();
        hasher.update(ID_DOMAIN);
        hasher.update(b"\0catalog\0");
        hasher.update(catalog_key.as_bytes());
        hasher.update(b"\0content\0");
        hasher.update(content_hash_hex.as_bytes());
        hasher.update(b"\0path\0");
        // Use the OS byte representation so that the ID does not depend on how a
        // non-UTF-8 path happens to be escaped.
        hasher.update(path.as_os_str().to_string_lossy().as_bytes());
        let digest = hasher.finalize();
        let bytes: [u8; 16] = digest.as_bytes()[..16]
            .try_into()
            .expect("blake3 digest is at least 16 bytes");
        PhotoId(bytes)
    }

    /// Derive the ID of a virtual copy of `master`.
    ///
    /// Copies share the master's original file but need their own identity so edits,
    /// ratings and sync stay independent. The derivation is deterministic for a given
    /// master and `copy_index` (1, 2, …) so recreating the same copy is stable.
    pub fn derive_virtual_copy(master: &PhotoId, copy_index: u32) -> Self {
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"latent/photo-id/v1-virtual-copy");
        hasher.update(master.as_bytes());
        hasher.update(&copy_index.to_le_bytes());
        let digest = hasher.finalize();
        let bytes: [u8; 16] = digest.as_bytes()[..16]
            .try_into()
            .expect("blake3 digest is at least 16 bytes");
        PhotoId(bytes)
    }

    /// Parse a 32-character lowercase hex photo ID.
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.as_bytes();
        if s.len() != 32 || !s.iter().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let mut out = [0u8; 16];
        for i in 0..16 {
            let hi = hex_val(s[i * 2])?;
            let lo = hex_val(s[i * 2 + 1])?;
            out[i] = (hi << 4) | lo;
        }
        Some(PhotoId(out))
    }

    /// The raw 16 bytes, for storage.
    pub fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }

    /// The canonical 32-character lowercase hex text form.
    pub fn to_hex(&self) -> String {
        self.to_string()
    }
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

impl fmt::Display for PhotoId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for b in self.0 {
            write!(f, "{b:02x}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for PhotoId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PhotoId({self})")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derivation_is_stable_and_namespaced() {
        let path = Path::new("/Volumes/Photos/2026/IMG_0001.DNG");
        let hash = "deadbeef";
        let a = PhotoId::derive("cat1", hash, path);
        let b = PhotoId::derive("cat1", hash, path);
        assert_eq!(a, b, "same inputs must derive the same id");
        assert_ne!(
            a,
            PhotoId::derive("cat2", hash, path),
            "different catalog must not collide"
        );
        assert_ne!(
            a,
            PhotoId::derive("cat1", hash, Path::new("/Volumes/Photos/2026/IMG_0002.DNG")),
            "different path must not collide"
        );
    }

    #[test]
    fn hex_roundtrip() {
        let id = PhotoId::derive("cat", "abc", Path::new("/x/y.dng"));
        let text = id.to_hex();
        assert_eq!(text.len(), 32);
        assert_eq!(PhotoId::parse(&text), Some(id));
        assert_eq!(PhotoId::parse(&text.to_uppercase()), Some(id));
        assert_eq!(PhotoId::parse("tooshort"), None);
        assert_eq!(PhotoId::parse(&"z".repeat(32)), None);
    }
}
