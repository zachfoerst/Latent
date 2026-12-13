//! Content hashing.
//!
//! The hash is the mechanism behind two guarantees the specification makes: originals
//! are never modified (spec section 2, acceptance step 2) and duplicates are detected
//! rather than silently overwritten (spec section 7). Hashing the bytes also makes
//! [`crate::PhotoId`] derivation content-aware, so a byte-identical file imported from
//! two paths is recognisable as the same original.
//!
//! BLAKE3 is used because a 44 MP RAW is 50-100 MB and import hashes every file;
//! BLAKE3 is memory-hardened, deterministic and roughly an order of magnitude faster
//! than SHA-256 on Apple Silicon, which keeps whole-folder import interactive.

use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

use crate::error::{Error, Result};

/// Chunk size used when streaming a file through the hasher.
///
/// 4 MiB is large enough that hashing is throughput-bound rather than syscall-bound
/// on an SSD, and small enough that peak extra memory stays negligible next to the
/// decoded image itself.
const HASH_CHUNK: usize = 4 * 1024 * 1024;

/// A BLAKE3 content hash, rendered as 64 lowercase hex characters.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ContentHash(String);

impl ContentHash {
    /// Wrap an already-computed hex digest. Does not validate the input.
    pub fn from_hex(hex: impl Into<String>) -> Self {
        ContentHash(hex.into())
    }

    /// The 64-character lowercase hex digest.
    pub fn as_hex(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for ContentHash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::fmt::Debug for ContentHash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ContentHash({})", &self.0)
    }
}

/// Hash an in-memory buffer.
pub fn hash_bytes(bytes: &[u8]) -> ContentHash {
    ContentHash(blake3::hash(bytes).to_hex().to_string())
}

/// Stream a file through BLAKE3 without loading it into memory.
///
/// The file is opened read-only. Nothing in this crate ever opens a source file for
/// writing, which is part of how the "originals are never modified" guarantee is
/// upheld; `tests/integration_import_nondestructive.rs` asserts it end to end.
pub fn hash_file(path: &Path) -> Result<ContentHash> {
    let file = File::open(path).map_err(|e| Error::io(path, e))?;
    let mut reader = BufReader::with_capacity(HASH_CHUNK, file);
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; HASH_CHUNK];
    loop {
        let n = reader.read(&mut buf).map_err(|e| Error::io(path, e))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(ContentHash(hasher.finalize().to_hex().to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashing_is_deterministic_and_content_sensitive() {
        assert_eq!(hash_bytes(b"latent"), hash_bytes(b"latent"));
        assert_ne!(hash_bytes(b"latent"), hash_bytes(b"Latent"));
        // Known-answer test: pins the algorithm so a silent swap to a different hash
        // function cannot pass unnoticed.
        assert_eq!(
            hash_bytes(b"").as_hex(),
            "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262"
        );
    }
}
