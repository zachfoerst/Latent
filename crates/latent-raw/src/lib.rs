//! RAW decoding through LibRaw.
//!
//! LibRaw is a C++ library, so this crate is the workspace's only C++ boundary. A small
//! shim (`cpp/latent_raw_shim.cpp`) re-exports the handful of operations Latent needs as
//! plain C; the crate-private `ffi` module declares them; [`session`] makes them safe.
//! Nothing above this crate sees a LibRaw type.
//!
//! ## Division of labour
//!
//! LibRaw does what it is good at and what would be reckless to reimplement: container
//! parsing, decompression, black-level subtraction, white balance, and demosaicing. It is
//! configured to emit **linear** 16-bit data with automatic brightening disabled, so the
//! numbers that come out are proportional to scene light and depend only on the file and
//! the options — not on the image histogram.
//!
//! Everything after that is Latent's own: the move into the ACEScg working space,
//! exposure normalisation, tone mapping and the colour-managed output. Those live in
//! `latent-color` and `latent-render`, never here.
//!
//! ## Originals
//!
//! Files are opened read-only. Nothing in this crate writes to, renames or moves a source
//! file, and the integration tests in `latent-app` assert the original's content hash is
//! unchanged after an import and a full render.

#![deny(missing_docs)]
#![warn(clippy::all)]

pub mod capabilities;
pub mod decode;
pub(crate) mod ffi;
pub mod highlight;
pub mod session;

pub use capabilities::{
    audit_priority_cameras, camera_count, camera_in_libraw_table, decoder_summary, libraw_version,
    libraw_version_number, looks_like_raw, supported_cameras, PriorityCameraStatus,
    KNOWN_RAW_EXTENSIONS,
};
pub use decode::{
    CameraMatrixMode, DecodeOptions, DecodeReport, DecodedRaw, Demosaic, EmbeddedPreview,
    HighlightMode, OutputSpace, ThumbFormat,
};
pub use highlight::{HighlightStrategy, RawHighlightParams, RawHighlightReport};
pub use session::{dng_version_text, RawFile, RawFileInfo};
