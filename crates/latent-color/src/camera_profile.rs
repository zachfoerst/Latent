//! Calibrated per-camera input profiles in scene-linear ACEScg (AP1).
//!
//! LibRaw applies the camera's own `ColorMatrix` / embedded DNG calibration matrix to move
//! sensor light into linear ProPhoto RGB, which `latent-color::spaces` adapts into ACEScg.
//! A [`CameraProfile`] sits directly on top of that working-space baseline to apply a
//! camera-specific 3×3 chromatic refinement matrix (validated to preserve neutral greys)
//! and an optional baseline exposure calibration offset, or to reference an external ICC
//! camera input profile passed to LibRaw (`-p`).

use std::path::PathBuf;

use latent_core::error::{Error, Result};
use latent_core::image::ImageRgbF32;

use crate::matrix::{Mat3, Mat3f};

/// Where a camera profile came from, recorded in render reports so calibration is transparent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CameraProfileSource {
    /// Built-in identity / baseline profile (uses the camera's embedded/LibRaw matrix as-is).
    BuiltInBaseline,
    /// Loaded from a user-supplied JSON calibration file.
    CustomJson(PathBuf),
    /// External ICC/ICM camera input profile passed to LibRaw (`-p`).
    ExternalIcc(PathBuf),
}

/// A validated per-camera colour calibration profile in scene-linear AP1.
#[derive(Clone, Debug, PartialEq)]
pub struct CameraProfile {
    /// Human-readable profile name.
    pub name: String,
    /// Camera make matcher (case-insensitive substring, e.g. `"Panasonic"`).
    pub make: String,
    /// Camera model matcher (case-insensitive substring, e.g. `"DC-S9"`).
    pub model: String,
    /// 3×3 colour correction matrix in scene-linear AP1 (rows sum to ~1.0 to preserve neutrals).
    pub ap1_matrix: Mat3,
    /// Optional baseline exposure calibration offset in stops (`-2.0..+2.0`).
    pub exposure_offset_ev: f32,
    /// Provenance of this profile.
    pub source: CameraProfileSource,
}

impl CameraProfile {
    /// Identity profile: leaves the decoder's camera matrix untouched.
    pub fn identity(name: impl Into<String>) -> Self {
        CameraProfile {
            name: name.into(),
            make: String::new(),
            model: String::new(),
            ap1_matrix: Mat3::identity(),
            exposure_offset_ev: 0.0,
            source: CameraProfileSource::BuiltInBaseline,
        }
    }

    /// Construct and validate a calibrated camera profile.
    ///
    /// Rejects non-finite elements, singular matrices, row-sum drift exceeding `0.02`
    /// (which would tint neutral grey cards), or extreme exposure offsets outside `±2 EV`.
    pub fn validated(
        name: impl Into<String>,
        make: impl Into<String>,
        model: impl Into<String>,
        rows: [[f64; 3]; 3],
        exposure_offset_ev: f32,
        source: CameraProfileSource,
    ) -> Result<Self> {
        let name = name.into();
        let make = make.into();
        let model = model.into();
        for (r, row) in rows.iter().enumerate() {
            if !row.iter().all(|v| v.is_finite()) {
                return Err(Error::engine(
                    "camera profile",
                    format!("camera profile `{name}` row {r} contains non-finite values"),
                ));
            }
            let sum: f64 = row.iter().sum();
            if (sum - 1.0).abs() > 0.02 {
                return Err(Error::engine(
                    "camera profile",
                    format!(
                        "camera profile `{name}` row {r} sums to {sum:.5} (must be within 0.02 of 1.0 to keep neutrals neutral)"
                    ),
                ));
            }
        }
        let mat = Mat3::from_rows(rows[0], rows[1], rows[2]);
        if mat.inverse().is_none() {
            return Err(Error::engine(
                "camera profile",
                format!("camera profile `{name}` matrix is singular (non-invertible)"),
            ));
        }
        if !exposure_offset_ev.is_finite() || exposure_offset_ev.abs() > 2.0 {
            return Err(Error::engine(
                "camera profile",
                format!(
                    "camera profile `{name}` exposure_offset_ev {exposure_offset_ev} outside [-2.0, +2.0]"
                ),
            ));
        }
        Ok(CameraProfile {
            name,
            make,
            model,
            ap1_matrix: mat,
            exposure_offset_ev,
            source,
        })
    }

    /// True when this profile makes no numerical change.
    pub fn is_identity(&self) -> bool {
        self.ap1_matrix == Mat3::identity() && self.exposure_offset_ev == 0.0
    }

    /// True when `(make, model)` matches this profile's camera matchers.
    pub fn matches_camera(&self, make: &str, model: &str) -> bool {
        let mk = make.trim().to_ascii_lowercase();
        let md = model.trim().to_ascii_lowercase();
        let ok_make = self.make.is_empty() || mk.contains(&self.make.to_ascii_lowercase());
        let ok_model = self.model.is_empty() || md.contains(&self.model.to_ascii_lowercase());
        ok_make && ok_model
    }

    /// Apply this profile in place to a scene-linear ACEScg working-space image.
    pub fn apply_in_place(&self, image: &mut ImageRgbF32) {
        if self.is_identity() {
            return;
        }
        let m: Mat3f = self.ap1_matrix.to_f32();
        let gain = self.exposure_offset_ev.exp2();
        for px in image.data_mut().chunks_exact_mut(3) {
            let out = m.transform([px[0] * gain, px[1] * gain, px[2] * gain]);
            px[0] = out[0];
            px[1] = out[1];
            px[2] = out[2];
        }
    }
}

/// Registry of calibrated camera profiles (custom overrides take precedence over baselines).
#[derive(Clone, Debug, Default)]
pub struct CameraProfileRegistry {
    profiles: Vec<CameraProfile>,
}

impl CameraProfileRegistry {
    /// Registry pre-populated with baseline entries for the P4-1 priority cameras.
    ///
    /// Baseline matrices start at exact identity (deferring to LibRaw/DNG's measured
    /// `ColorMatrix1/2`) until real ColourChecker shots for each body provide measured
    /// calibration deltas; custom JSON profiles registered on top override these cleanly.
    pub fn with_priority_baselines() -> Self {
        let mut reg = CameraProfileRegistry::default();
        for (name, make, model) in [
            ("Panasonic Lumix S9 (Baseline)", "Panasonic", "DC-S9"),
            ("Panasonic Lumix S1R II (Baseline)", "Panasonic", "DC-S1RM2"),
            ("Canon PowerShot V1 (Baseline)", "Canon", "PowerShot V1"),
            ("OM System TG-7 (Baseline)", "OM Digital Solutions", "TG-7"),
            ("Ricoh GR IV (Baseline)", "Ricoh", "GR IV"),
            ("Ricoh GR Digital IV (Baseline)", "Ricoh", "GR Digital IV"),
        ] {
            reg.profiles.push(CameraProfile {
                name: name.into(),
                make: make.into(),
                model: model.into(),
                ap1_matrix: Mat3::identity(),
                exposure_offset_ev: 0.0,
                source: CameraProfileSource::BuiltInBaseline,
            });
        }
        reg
    }

    /// Register a custom profile with higher priority than earlier entries.
    pub fn register(&mut self, profile: CameraProfile) {
        self.profiles.insert(0, profile);
    }

    /// Look up the best-matching profile for `(make, model)`.
    pub fn find(&self, make: &str, model: &str) -> Option<&CameraProfile> {
        self.profiles.iter().find(|p| p.matches_camera(make, model))
    }

    /// All registered profiles in precedence order.
    pub fn all(&self) -> &[CameraProfile] {
        &self.profiles
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validated_rejects_non_neutral_and_singular_matrices() {
        // Row sums != 1.0 would tint neutral grey.
        assert!(CameraProfile::validated(
            "bad-tint",
            "Canon",
            "V1",
            [[1.2, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            0.0,
            CameraProfileSource::BuiltInBaseline,
        )
        .is_err());

        // Singular matrix (duplicate rows).
        assert!(CameraProfile::validated(
            "singular",
            "Canon",
            "V1",
            [[0.5, 0.5, 0.0], [0.5, 0.5, 0.0], [0.0, 0.0, 1.0]],
            0.0,
            CameraProfileSource::BuiltInBaseline,
        )
        .is_err());
    }

    #[test]
    fn valid_calibrated_profile_preserves_neutral_grey_and_matches_camera() {
        let p = CameraProfile::validated(
            "S9 Daylight Cal",
            "Panasonic",
            "DC-S9",
            [
                [1.02, -0.01, -0.01],
                [-0.01, 1.02, -0.01],
                [0.0, -0.01, 1.01],
            ],
            0.0,
            CameraProfileSource::BuiltInBaseline,
        )
        .unwrap();
        let mut reg = CameraProfileRegistry::with_priority_baselines();
        reg.register(p.clone());
        let found = reg.find("Panasonic", "DC-S9").unwrap();
        assert_eq!(found.name, "S9 Daylight Cal");

        let mut img = ImageRgbF32::from_raw(2, 2, vec![0.18; 12]).unwrap();
        found.apply_in_place(&mut img);
        for &s in img.data() {
            assert!((s - 0.18).abs() < 1e-5, "neutral drifted to {s}");
        }
    }
}
