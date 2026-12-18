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

pub mod curves;
pub mod hsl;
pub mod lut;
pub mod optics;
pub mod params;
pub mod preset;
pub mod render;
pub mod spatial;
pub mod wb;

pub use curves::{CurveChannel, Levels, ToneCurve, CURVE_LUT_SIZE, MAX_CURVE_POINTS};
pub use hsl::{HslAdjustments, HslBand, HslColor, HSL_BAND_COUNT};
pub use lut::{Lut, LutColorSpace, LutError, LutFormat, LutTable, MAX_LUT_1D_SIZE, MAX_LUT_3D_SIZE};
pub use optics::{
    apply_optics_scene, LensFocalStop, LensProfile, LensProfileRegistry, OpticsParams,
};
pub use preset::{builtin_presets, slugify_preset_id, EditPreset, PRESET_SCHEMA};
pub use params::{
    Crop, EditParams, Field, Look, LookProfile, ParamError, EDIT_SCHEMA, EDIT_SCHEMA_V1,
};
pub use render::{
    encode_display_ap1, render, resample_for_edit, EditKernel, GpuKernelParts, OutputSpace,
    Rendered, SceneImage, RENDERER_VERSION,
};
