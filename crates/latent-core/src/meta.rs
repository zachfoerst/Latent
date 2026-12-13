//! Metadata describing a source file and its decode.
//!
//! Two structs matter here:
//!
//! * [`SourceMetadata`] — facts read out of the file (EXIF plus RAW structure). Stored
//!   in the catalog at import time so the grid can be searched and sorted without
//!   reopening originals.
//! * [`PreviewKind`] — an explicit label for where an image came from. The
//!   specification forbids an embedded preview from masquerading as a real decode
//!   (spec section 6), so provenance is a value in the type system rather than a
//!   comment, and the UI renders it.

/// Where a displayed image actually came from.
///
/// This is not cosmetic: it is the mechanism that keeps the phase-1 "no fake rendering"
/// rule enforceable. Every image handed to the UI carries one of these, and the UI
/// prints it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PreviewKind {
    /// A JPEG (or other) preview extracted verbatim from the file by the camera.
    ///
    /// Already colour managed *by the camera*, at whatever white balance and look the
    /// camera applied. Used only to make an import-time grid cheap. Never used as the
    /// final render.
    EmbeddedCameraPreview,

    /// Produced by Latent's own pipeline: LibRaw demosaic, black/white level handling,
    /// camera matrix into the scene-linear working space, then a colour-managed
    /// transform to the display profile through Little CMS.
    LatentRender,
}

impl PreviewKind {
    /// Short label shown in the UI next to the image.
    pub fn label(self) -> &'static str {
        match self {
            PreviewKind::EmbeddedCameraPreview => "embedded camera preview — not a Latent render",
            PreviewKind::LatentRender => "Latent render — LibRaw demosaic + LCMS display transform",
        }
    }

    /// True for images that came out of Latent's own pipeline.
    pub fn is_latent_render(self) -> bool {
        matches!(self, PreviewKind::LatentRender)
    }

    /// Stable storage key, recorded in the catalog alongside a cached preview.
    ///
    /// Changing one of these strings would orphan existing catalog rows, so they are part
    /// of the storage contract rather than free text.
    pub fn storage_key(self) -> &'static str {
        match self {
            PreviewKind::EmbeddedCameraPreview => "embedded-camera-preview",
            PreviewKind::LatentRender => "latent-render",
        }
    }
}

/// Facts about a source file, read at import time.
///
/// All fields are plain data so they can be written straight into SQLite columns.
/// Timestamps are Unix seconds (UTC) because that is what the decoder reports and what
/// SQLite stores well; the UI formats them for display.
#[derive(Clone, Debug, PartialEq)]
pub struct SourceMetadata {
    /// Camera manufacturer as written in the file, e.g. "RICOH IMAGING COMPANY, LTD.".
    pub make: String,
    /// Camera model as written in the file.
    pub model: String,
    /// Decoder's normalised manufacturer name, used for camera-profile lookups.
    pub normalized_make: String,
    /// Decoder's normalised model name.
    pub normalized_model: String,
    /// Software that wrote the file (e.g. a DNG converter), if recorded.
    pub software: String,

    /// ISO speed.
    pub iso_speed: f32,
    /// Shutter speed in seconds.
    pub shutter_seconds: f32,
    /// Aperture as an f-number.
    pub aperture: f32,
    /// Focal length in millimetres.
    pub focal_length_mm: f32,
    /// Capture time as Unix seconds (UTC), if recorded.
    pub timestamp_unix: Option<i64>,
    /// Lens description recorded by the camera, if any.
    pub lens: String,

    /// Width of the visible (cropped) image the decoder will produce.
    pub width: u32,
    /// Height of the visible (cropped) image.
    pub height: u32,
    /// Full sensor width including masked pixels.
    pub raw_width: u32,
    /// Full sensor height including masked pixels.
    pub raw_height: u32,
    /// Number of colour channels the decoder reports (3 for Bayer after demosaic).
    pub colors: u32,
    /// Bits per raw sample, as reported by the decoder.
    pub raw_bits: u32,
    /// Sensor black level, as reported by the decoder.
    pub black_level: u32,
    /// Sensor white (saturation) level, as reported by the decoder.
    pub white_level: u32,
    /// EXIF orientation/flip the decoder will apply (0-7 in dcraw numbering).
    pub flip: u32,
    /// DNG specification version packed as bytes, e.g. 0x01040000 for DNG 1.4. Zero if not a DNG.
    pub dng_version: u32,
    /// Name of the decoder routine that unpacked this file, for diagnostics.
    pub decoder: String,
    /// Bayer/X-Trans CFA filter mask as reported by the decoder; zero for non-mosaic data.
    pub filters: u32,
    /// The colour order the decoder reports for its output channels, e.g. `"RGBG"`.
    ///
    /// This is LibRaw's `cdesc`. It is **not** the Bayer CFA layout of the sensor and must
    /// not be read as one: LibRaw reports `"RGBG"` for Bayer data regardless of whether the
    /// mosaic is GRBG, RGGB, GBRG or BGGR. The layout itself is encoded in
    /// [`SourceMetadata::filters`], and whether Latent honoured it is a behavioural
    /// question answered by the integration tests, not by this string.
    pub colour_order: String,
}

impl Default for SourceMetadata {
    fn default() -> Self {
        SourceMetadata {
            make: String::new(),
            model: String::new(),
            normalized_make: String::new(),
            normalized_model: String::new(),
            software: String::new(),
            iso_speed: 0.0,
            shutter_seconds: 0.0,
            aperture: 0.0,
            focal_length_mm: 0.0,
            timestamp_unix: None,
            lens: String::new(),
            width: 0,
            height: 0,
            raw_width: 0,
            raw_height: 0,
            colors: 0,
            raw_bits: 0,
            black_level: 0,
            white_level: 0,
            flip: 0,
            dng_version: 0,
            decoder: String::new(),
            filters: 0,
            colour_order: String::new(),
        }
    }
}

impl SourceMetadata {
    /// Human-readable camera string for display, e.g. "Ricoh GR IV".
    pub fn camera(&self) -> String {
        match (self.make.trim().is_empty(), self.model.trim().is_empty()) {
            (false, false) => {
                // Avoid "Canon Canon EOS R5" when the model already carries the make.
                if self.model.to_lowercase().starts_with(&self.make.to_lowercase()) {
                    self.model.trim().to_string()
                } else {
                    format!("{} {}", self.make.trim(), self.model.trim())
                }
            }
            (false, true) => self.make.trim().to_string(),
            (true, false) => self.model.trim().to_string(),
            (true, true) => "unknown camera".to_string(),
        }
    }

    /// Megapixels of the visible image, for display.
    pub fn megapixels(&self) -> f64 {
        f64::from(self.width) * f64::from(self.height) / 1e6
    }
}

/// Per-file outcome of an import attempt.
///
/// Import must not abort a whole folder because one file is bad (spec section 4:
/// "Handle unsupported files clearly"). Each file therefore produces either
/// [`ImportOutcome::Imported`] or a failure carrying the reason, and the caller
/// reports both.
#[derive(Clone, Debug)]
pub enum ImportOutcome {
    /// The file was decoded far enough to be catalogued, and was catalogued.
    Imported {
        /// Stable id assigned to the photo.
        photo_id: String,
        /// Path that was imported.
        path: String,
    },
    /// The file was already in the catalog with the same content hash; nothing was written.
    Duplicate {
        /// Id of the existing entry.
        photo_id: String,
        /// Path that was skipped.
        path: String,
    },
    /// The file could not be catalogued.
    Failed {
        /// Path that failed.
        path: String,
        /// Reason, ready to show the user.
        reason: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camera_string_does_not_duplicate_the_make() {
        let mut m = SourceMetadata::default();
        m.make = "Canon".into();
        m.model = "Canon EOS R5".into();
        assert_eq!(m.camera(), "Canon EOS R5");
        m.model = "EOS R5".into();
        assert_eq!(m.camera(), "Canon EOS R5");
        m.make = String::new();
        assert_eq!(m.camera(), "EOS R5");
        m.model = String::new();
        assert_eq!(m.camera(), "unknown camera");
    }

    #[test]
    fn preview_labels_are_distinct_and_honest() {
        assert!(!PreviewKind::EmbeddedCameraPreview.is_latent_render());
        assert!(PreviewKind::LatentRender.is_latent_render());
        let embedded = PreviewKind::EmbeddedCameraPreview.label();
        assert!(
            embedded.contains("not a Latent render"),
            "embedded previews must be labelled as not-a-render, got: {embedded}"
        );
    }

    #[test]
    fn storage_keys_are_distinct_and_stable() {
        assert_eq!(
            PreviewKind::EmbeddedCameraPreview.storage_key(),
            "embedded-camera-preview"
        );
        assert_eq!(PreviewKind::LatentRender.storage_key(), "latent-render");
    }
}
