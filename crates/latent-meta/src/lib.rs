//! Comprehensive photographic metadata for Latent: EXIF, GPS, IPTC, copyright, and XMP
//! sidecars.
//!
//! Spec §7: "EXIF/IPTC/GPS/copyright and XMP sidecar compatibility; preserve source
//! metadata unless user opts out."
//!
//! ## Boundaries
//! * Pure Rust, no C/C++ dependencies and no UI or SQLite knowledge.
//! * Originals are opened read-only and never modified. Sidecar writes target only the
//!   companion `.xmp` file, atomically, preserving any unrecognized namespaces/elements
//!   written by other tools (e.g. Lightroom's `crs:*`).

#![deny(missing_docs)]
#![warn(clippy::all)]

pub mod container;
pub mod exif;
pub mod iptc;
pub mod model;
pub mod tiff;
pub mod tiffwrite;
pub mod xmp;

use std::fs;
use std::path::{Path, PathBuf};

use latent_core::error::Result;

pub use exif::{Exif, Gps, GpsPosition, Rational};
pub use iptc::Iptc;
pub use model::{
    build_export_payloads, DescriptiveMetadata, ExportMetadataOptions, ExportMetadataPayloads,
    PhotoMetadata, XmpCulling,
};
pub use xmp::{
    color_label_to_xmp, find_existing_sidecar, parse_xmp, read_sidecar, serialize_xmp,
    sidecar_path, write_sidecar, xmp_to_color_label, ParsedXmp, PreservedXmp,
};

/// Result of reading metadata from an original file and (if present) its XMP sidecar.
#[derive(Clone, Debug, Default)]
pub struct LoadedMetadata {
    /// Combined EXIF/GPS, IPTC/rights, and XMP culling fields.
    pub metadata: PhotoMetadata,
    /// Path to the `.xmp` sidecar that was read, if one existed.
    pub sidecar_path: Option<PathBuf>,
    /// BLAKE3 hex digest of the `.xmp` sidecar bytes at read time, if one existed.
    pub sidecar_hash: Option<String>,
}

/// Read all metadata for an image file and its companion `.xmp` sidecar (if any).
///
/// Precedence follows industry standard (Metadata Working Group / Adobe):
/// - **IPTC / descriptive / copyright**: `.xmp` sidecar > embedded XMP > IPTC-IIM > EXIF IFD0.
/// - **Culling (rating, label, pick, keywords)**: `.xmp` sidecar > embedded XMP > IPTC-IIM keywords.
/// - **EXIF & GPS**: container EXIF/GPS > `.xmp` sidecar fallback > embedded XMP fallback
///   (allowing a sidecar to supply GPS coordinates added by a geotagger).
pub fn read_photo_metadata(path: &Path) -> Result<LoadedMetadata> {
    let container = container::read_file(path)?;

    let embedded_xmp = container
        .xmp_packet
        .as_deref()
        .and_then(|xml| xmp::parse_xmp(xml).ok());

    let mut sidecar_path = None;
    let mut sidecar_hash = None;
    let mut sidecar_xmp: Option<ParsedXmp> = None;

    if let Some(sc_path) = find_existing_sidecar(path) {
        if let Ok(bytes) = fs::read(&sc_path) {
            let hash = blake3::hash(&bytes).to_hex().to_string();
            if let Ok(xml) = std::str::from_utf8(&bytes) {
                if let Ok(parsed) = xmp::parse_xmp(xml) {
                    sidecar_path = Some(sc_path);
                    sidecar_hash = Some(hash);
                    sidecar_xmp = Some(parsed);
                }
            }
        }
    }

    let mut metadata = PhotoMetadata::default();

    // 1. EXIF & GPS: container first, then sidecar, then embedded XMP.
    metadata.exif = container.exif;
    if let Some(sc) = &sidecar_xmp {
        metadata.exif.fill_missing_from(&sc.metadata.exif);
    }
    if let Some(ex) = &embedded_xmp {
        metadata.exif.fill_missing_from(&ex.metadata.exif);
    }

    // 2. Descriptive / IPTC / Rights: sidecar > embedded XMP > IPTC-IIM > EXIF IFD0.
    if let Some(sc) = &sidecar_xmp {
        metadata.iptc.fill_missing_from(&sc.metadata.iptc);
    }
    if let Some(ex) = &embedded_xmp {
        metadata.iptc.fill_missing_from(&ex.metadata.iptc);
    }
    if let Some(iim) = &container.iptc {
        metadata.iptc.fill_missing_from_iim(iim);
    }
    metadata.iptc.fill_missing_from_exif(&metadata.exif);
    metadata.iptc.sanitize();

    // 3. Culling: sidecar > embedded XMP > IPTC-IIM keywords.
    if let Some(sc) = &sidecar_xmp {
        metadata.culling.fill_missing_from(&sc.metadata.culling);
    }
    if let Some(ex) = &embedded_xmp {
        metadata.culling.fill_missing_from(&ex.metadata.culling);
    }
    if let Some(iim) = &container.iptc {
        let iim_cull = XmpCulling {
            keywords: iim.keywords.clone(),
            ..Default::default()
        };
        metadata.culling.fill_missing_from(&iim_cull);
    }

    Ok(LoadedMetadata {
        metadata,
        sidecar_path,
        sidecar_hash,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exif::{build_export_ifd0, ExifSelection, Gps, GpsPosition};
    use crate::tiffwrite::tiff_stream;

    #[test]
    fn sidecar_overrides_embedded_iptc_while_preserving_camera_exif() {
        let dir = std::env::temp_dir().join(format!("latent-meta-combine-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let photo_path = dir.join("shot.tif");
        let mut src_exif = Exif {
            make: Some("Ricoh".into()),
            model: Some("GR IV".into()),
            iso: Some(200),
            artist: Some("In-Camera Artist".into()),
            copyright: Some("In-Camera Copyright".into()),
            ..Default::default()
        };
        src_exif.gps = None;
        let ifd0 = build_export_ifd0(
            &src_exif,
            ExifSelection { camera: true, gps: true, rights: true, description: true },
            Some("In-Camera Artist"),
            Some("In-Camera Copyright"),
            None,
            "CameraFW",
            100,
            100,
            None,
        );
        fs::write(&photo_path, tiff_stream(&ifd0)).unwrap();

        // Companion sidecar overrides copyright & adds rating, keywords, city, and GPS.
        let sc_meta = PhotoMetadata {
            exif: Exif {
                gps: Some(Gps {
                    position: Some(GpsPosition {
                        latitude: 40.7128,
                        longitude: -74.0060,
                        altitude_m: None,
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            },
            iptc: DescriptiveMetadata {
                copyright: Some("© 2026 Sidecar Override".into()),
                city: Some("New York".into()),
                ..Default::default()
            },
            culling: XmpCulling {
                rating: Some(5),
                color_label: Some(1),
                pick_flag: Some(1),
                keywords: vec!["street".into()],
            },
        };
        write_sidecar(&photo_path, &sc_meta, Some("Latent")).unwrap();

        let loaded = read_photo_metadata(&photo_path).unwrap();
        assert!(loaded.sidecar_path.is_some());
        assert!(loaded.sidecar_hash.is_some());
        assert_eq!(loaded.metadata.exif.make.as_deref(), Some("Ricoh"));
        assert_eq!(loaded.metadata.exif.iso, Some(200));
        // Sidecar GPS fills in missing container GPS.
        let pos = loaded.metadata.exif.gps.unwrap().position.unwrap();
        assert!((pos.latitude - 40.7128).abs() < 1e-3);
        // Sidecar copyright overrides camera copyright; camera artist fills missing sidecar creator.
        assert_eq!(loaded.metadata.iptc.copyright.as_deref(), Some("© 2026 Sidecar Override"));
        assert_eq!(loaded.metadata.iptc.creator.as_deref(), Some("In-Camera Artist"));
        assert_eq!(loaded.metadata.iptc.city.as_deref(), Some("New York"));
        assert_eq!(loaded.metadata.culling.rating, Some(5));
        assert_eq!(loaded.metadata.culling.pick_flag, Some(1));
        assert_eq!(loaded.metadata.culling.keywords, vec!["street"]);

        let _ = fs::remove_dir_all(&dir);
    }
}
