//! Shared value types for Latent.
//!
//! This crate is the dependency root of the workspace. It deliberately contains no
//! file-system policy, no colour science, no decoder bindings and no UI concerns:
//! it only defines the types those layers exchange (spec section 3, "Keep imaging
//! logic separate from UI and transport").

#![deny(missing_docs)]
#![warn(clippy::all)]

pub mod edits;
pub mod error;
pub mod hash;
pub mod id;
pub mod image;
pub mod meta;

pub use edits::{CropRect, EditState, EDIT_SCHEMA_VERSION};
pub use error::{Error, Result};
pub use hash::{hash_bytes, hash_file, ContentHash};
pub use id::PhotoId;
pub use image::{ImageRgb8, ImageRgbF32};
