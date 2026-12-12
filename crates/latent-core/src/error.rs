//! Error types shared by every Latent layer.
//!
//! Errors are *user-reportable*: the variants exist to distinguish "this file is not
//! a RAW we can decode" from "we had a bug" from "the disk failed", because the
//! specification requires unsupported and malformed files to be reported clearly
//! rather than guessed at (spec section 4) and requires useful error reporting
//! (spec section 2).

use std::path::PathBuf;

/// Convenience alias for results produced anywhere inside Latent.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Why an operation failed, in terms a photographer can act on.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The file is not a RAW/still-image format the decoder recognises.
    #[error("{path}: unsupported file format ({detail})")]
    UnsupportedFormat {
        /// File that was rejected.
        path: PathBuf,
        /// Decoder-specific reason, kept verbatim so it can be shown in diagnostics.
        detail: String,
    },

    /// The file has the right shape but its contents are truncated or inconsistent.
    #[error("{path}: malformed or corrupt image data ({detail})")]
    MalformedInput {
        /// File that failed to decode.
        path: PathBuf,
        /// Decoder-specific reason.
        detail: String,
    },

    /// The file could not be read at all (permissions, unmounted volume, vanished file).
    #[error("{path}: cannot be read ({detail})")]
    Io {
        /// File that could not be read.
        path: PathBuf,
        /// Underlying I/O message.
        detail: String,
    },

    /// A decoder or colour-management call returned an internal failure.
    #[error("{context}: {detail}")]
    Engine {
        /// Stage that failed, e.g. "demosaic".
        context: String,
        /// Underlying reason.
        detail: String,
    },

    /// An image buffer did not have the geometry it was expected to have.
    #[error("invalid image geometry: {0}")]
    Geometry(String),

    /// A catalog (SQLite) operation failed.
    #[error("catalog error: {0}")]
    Catalog(String),

    /// A catalog schema migration failed; the catalog must not be used afterwards.
    #[error("catalog migration failed at version {version}: {reason}")]
    Migration {
        /// Version that could not be applied.
        version: i64,
        /// Why.
        reason: String,
    },

    /// An argument supplied by a caller was not valid.
    #[error("invalid argument: {0}")]
    InvalidArgument(String),

    /// A stored edit document could not be parsed as a schema this build understands.
    #[error("stored edit document is unreadable: {0}")]
    UnreadableEdit(String),

    /// The requested entity is not in the catalog.
    #[error("not found: {0}")]
    NotFound(String),

    /// A GPU operation failed.
    #[error("GPU error: {0}")]
    Gpu(String),
}

impl Error {
    /// Build an [`Error::Engine`] from any displayable reason.
    pub fn engine(context: impl Into<String>, detail: impl std::fmt::Display) -> Self {
        Error::Engine {
            context: context.into(),
            detail: detail.to_string(),
        }
    }

    /// Build an [`Error::Io`] from a path and a displayable reason.
    pub fn io(path: impl Into<PathBuf>, detail: impl std::fmt::Display) -> Self {
        Error::Io {
            path: path.into(),
            detail: detail.to_string(),
        }
    }

    /// Build an [`Error::Gpu`] from any displayable reason.
    pub fn gpu(detail: impl std::fmt::Display) -> Self {
        Error::Gpu(detail.to_string())
    }

    /// True when the failure is about this particular input file, as opposed to a
    /// fault in Latent or the machine. Import uses this to decide whether to skip a
    /// single file and continue, or to abort.
    pub fn is_per_file(&self) -> bool {
        matches!(
            self,
            Error::UnsupportedFormat { .. } | Error::MalformedInput { .. } | Error::Io { .. }
        )
    }
}
