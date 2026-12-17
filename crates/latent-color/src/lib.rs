//! Colour science for Latent.
//!
//! Everything here is deterministic and free of UI, transport and file-format concerns.
//! The crate answers three questions:
//!
//! 1. **Where does camera light live?** [`spaces`] defines the working space (ACEScg,
//!    AP1 primaries, D60 white, scene-linear) and the matrices that get LibRaw's output
//!    into it. Spec section 5 proposes ACEScg as the initial choice; [`spaces`] records
//!    the exact matrices so that choice can be validated and, if needed, changed in one
//!    place.
//! 2. **How much of it is "white"?** [`exposure`] derives a reference white from the
//!    image's luminance distribution.
//! 3. **How does scene light become display light?** [`aces`] ports the Academy's RRT
//!    and ODT front end; [`tone`] applies the exposure gain and runs it per pixel;
//!    [`cms`] then colour-manages that to the actual display profile through Little CMS.
//!    Those stages are separate on purpose — ACEScg is not a display profile, and
//!    pretending otherwise is exactly the kind of faking the specification forbids.

#![deny(missing_docs)]
#![warn(clippy::all)]

pub mod aces;
pub mod camera_profile;
#[cfg(feature = "lcms")]
pub mod cms;
#[cfg(feature = "lcms")]
pub mod display;
pub mod exposure;
pub mod matrix;
pub mod spaces;
pub mod tone;

pub use aces::{segmented_spline_c5_fwd, segmented_spline_c9_fwd, AcesRrtOdt};
pub use camera_profile::{CameraProfile, CameraProfileRegistry, CameraProfileSource};
#[cfg(feature = "lcms")]
pub use cms::{
    adobe_rgb_profile_bytes, display_p3_profile_bytes, lcms_version, prophoto_rgb_profile_bytes,
    srgb_profile_bytes, working_space_profile, ExportProfile, IccProfile, PixelFormat,
    ProfileSource, RenderIntent, Transform,
};
#[cfg(feature = "lcms")]
pub use display::{render_to_display, DisplayOutput, DisplayProfile, ExposureMode};
pub use exposure::{analyse as analyse_exposure, ExposureStats};
pub use matrix::{bradford_cat, rgb_to_xyz_from_primaries, Mat3, Mat3f, Vec3};
pub use spaces::{
    acescg_luma, acescg_to_xyz, d50_to_d60, d50_to_d65, d65_to_d50, d65_to_d60,
    prophoto_to_acescg, prophoto_to_xyz,
    srgb_to_xyz, xyz_to_acescg, xyz_to_prophoto, ACES_D60_XYZ, D50_XYZ, D65_XYZ,
    WORKING_SPACE_NAME, WORKING_SPACE_VERSION,
};
pub use tone::{DisplayTransform, ToneStats, DISPLAY_TRANSFORM_NAME};
