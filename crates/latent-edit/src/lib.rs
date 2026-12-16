//! Latent's edit model and pure-Rust reference renderer.
//!
//! * [`params`] — `latent-edit/v1`: the parameter set, its wire names, ranges and JSON form.
//! * [`wb`] — temperature/tint as a working-space chromatic adaptation.
//! * [`render`] — crop, resample, edit kernel, shared tone curve and output encoding.
//!
//! No I/O, no Little CMS, no LibRaw: this crate builds for iOS unchanged, which is how the
//! phone and the Mac run the *same* edit semantics (spec §2, §10).

#![deny(missing_docs)]
#![warn(clippy::all)]

pub mod params;
pub mod render;
pub mod wb;

pub use params::{Crop, EditParams, Field, ParamError, EDIT_SCHEMA};
pub use render::{
    encode_display_ap1, render, resample_for_edit, EditKernel, OutputSpace, Rendered, SceneImage,
    RENDERER_VERSION,
};
