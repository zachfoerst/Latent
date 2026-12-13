//! Full EXIF/GPS/IPTC/copyright metadata management and XMP sidecar synchronization.
//!
//! Spec §7: "EXIF/IPTC/GPS/copyright and XMP sidecar compatibility; preserve source
//! metadata unless user opts out."
//!
//! Original RAW files are opened read-only and never modified. Companion `.xmp` sidecars
//! are written atomically only when the user explicitly requests it or opts into automatic
//! XMP sidecar synchronization (`auto_write_xmp_sidecars` preference).

use std::fs;
use std::path::{Path, PathBuf};

use latent_core::error::{Error, Result};
use latent_core::{hash_bytes, PhotoId};
use latent_meta::{
    find_existing_sidecar, read_photo_metadata, write_sidecar, DescriptiveMetadata, PhotoMetadata,
};

use crate::Library;

/// Preference key controlling automatic `.xmp` sidecar writes on metadata/culling edits.
/// Off by default so Latent never writes into a photographer's originals folder unasked.
pub const PREF_AUTO_WRITE_XMP: &str = "auto_write_xmp_sidecars";

const CREATOR_TOOL: &str = concat!("Latent ", env!("CARGO_PKG_VERSION"));

impl Library {
    /// Full metadata (EXIF/GPS, editable IPTC/rights/location, and culling state) for a photo.
    pub fn metadata(&self, id: &PhotoId) -> Result<PhotoMetadata> {
        self.catalog.photo_metadata(id)
    }

    /// Update editable IPTC/copyright/location metadata for a photo in the catalog.
    ///
    /// Source EXIF and GPS facts are preserved untouched. If `auto_write_xmp_sidecars` is
    /// enabled and the original is online, the companion `.xmp` sidecar is updated too.
    pub fn set_descriptive_metadata(
        &mut self,
        id: &PhotoId,
        iptc: &DescriptiveMetadata,
    ) -> Result<()> {
        self.catalog.set_descriptive_metadata(id, iptc)?;
        self.maybe_auto_write_xmp(id)?;
        Ok(())
    }

    /// Whether metadata and culling changes automatically write companion `.xmp` sidecars.
    pub fn auto_write_xmp_sidecars(&self) -> Result<bool> {
        Ok(self
            .catalog
            .preference(PREF_AUTO_WRITE_XMP)?
            .map(|v| v == "true" || v == "1")
            .unwrap_or(false))
    }

    /// Enable or disable automatic companion `.xmp` sidecar writes on metadata/culling edits.
    pub fn set_auto_write_xmp_sidecars(&mut self, enabled: bool) -> Result<()> {
        self.catalog
            .set_preference(PREF_AUTO_WRITE_XMP, if enabled { "true" } else { "false" })
    }

    /// Recorded companion XMP sidecar `(path, blake3_hash)` for a photo, if any.
    pub fn sidecar_info(&self, id: &PhotoId) -> Result<Option<(String, String)>> {
        self.catalog.sidecar_info(id)
    }

    /// Write a standards-compliant `.xmp` sidecar next to the photo's original file.
    ///
    /// Preserves any unrecognized namespaces, attributes, and child elements (such as
    /// Lightroom `crs:*` settings) already present in an existing sidecar. Never modifies
    /// the original RAW file.
    pub fn write_xmp_sidecar(&mut self, id: &PhotoId) -> Result<PathBuf> {
        let record = self
            .catalog
            .photo(id)?
            .ok_or_else(|| Error::NotFound(format!("no photo with id {id} in this catalog")))?;
        let meta = self.catalog.photo_metadata(id)?;
        let sc_path = write_sidecar(&record.file_path, &meta, Some(CREATOR_TOOL))?;
        let bytes = fs::read(&sc_path).map_err(|e| Error::io(&sc_path, e))?;
        let hash = hash_bytes(&bytes).as_hex().to_string();
        self.catalog
            .set_sidecar_info(id, &sc_path.display().to_string(), &hash)?;
        Ok(sc_path)
    }

    /// Read metadata from an existing companion `.xmp` sidecar into the catalog.
    ///
    /// Returns `Ok(true)` if a sidecar existed and was applied, or `Ok(false)` if no sidecar
    /// was found next to the original file.
    pub fn read_xmp_sidecar(&mut self, id: &PhotoId) -> Result<bool> {
        let record = self
            .catalog
            .photo(id)?
            .ok_or_else(|| Error::NotFound(format!("no photo with id {id} in this catalog")))?;
        let Some(sc_path) = find_existing_sidecar(&record.file_path) else {
            return Ok(false);
        };
        let bytes = fs::read(&sc_path).map_err(|e| Error::io(&sc_path, e))?;
        let hash = hash_bytes(&bytes).as_hex().to_string();
        let xml = String::from_utf8(bytes).map_err(|e| Error::MalformedInput {
            path: sc_path.clone(),
            detail: format!("XMP sidecar is not valid UTF-8: {e}"),
        })?;
        let parsed = latent_meta::parse_xmp(&xml).map_err(|detail| Error::MalformedInput {
            path: sc_path.clone(),
            detail,
        })?;

        let mut current = self.catalog.photo_metadata(id)?;
        // Overlay sidecar IPTC over current catalog values (sidecar fields win when present).
        let mut merged_iptc = parsed.metadata.iptc.clone();
        merged_iptc.fill_missing_from(&current.iptc);
        merged_iptc.sanitize();
        current.iptc = merged_iptc;

        // Fill any missing EXIF/GPS (e.g. geotags added externally to the sidecar).
        if parsed.metadata.exif.gps.is_some() {
            current.exif.gps = parsed.metadata.exif.gps.clone();
        }
        current.exif.fill_missing_from(&parsed.metadata.exif);

        let sc_path_str = sc_path.display().to_string();
        self.catalog
            .set_photo_metadata(id, &current, Some(&sc_path_str), Some(&hash))?;

        // Apply culling fields from sidecar.
        let c = &parsed.metadata.culling;
        if let Some(r) = c.rating {
            self.catalog.set_rating(id, r)?;
        }
        if let Some(label) = c.color_label {
            self.catalog.set_color_label(id, label)?;
        }
        if let Some(pick) = c.pick_flag {
            self.catalog.set_pick_flag(id, pick)?;
        }
        for kw in &c.keywords {
            let _ = self.catalog.add_keyword(id, kw);
        }

        Ok(true)
    }

    /// Re-read full EXIF/GPS, embedded IPTC/XMP, and any companion `.xmp` sidecar from the
    /// original file and store them in the catalog.
    pub fn refresh_metadata_from_source(&mut self, id: &PhotoId) -> Result<PhotoMetadata> {
        let record = self
            .catalog
            .photo(id)?
            .ok_or_else(|| Error::NotFound(format!("no photo with id {id} in this catalog")))?;
        self.ingest_source_metadata(id, &record.file_path)?;
        self.catalog.photo_metadata(id)
    }

    /// Internal helper called during import (and refresh) to read EXIF/GPS/IPTC/XMP from
    /// `path` and its companion `.xmp` sidecar and persist them in the catalog.
    pub(crate) fn ingest_source_metadata(&mut self, id: &PhotoId, path: &Path) -> Result<()> {
        let Ok(loaded) = read_photo_metadata(path) else {
            return Ok(());
        };
        let sc_path_str = loaded.sidecar_path.as_ref().map(|p| p.display().to_string());
        self.catalog.set_photo_metadata(
            id,
            &loaded.metadata,
            sc_path_str.as_deref(),
            loaded.sidecar_hash.as_deref(),
        )?;

        let c = &loaded.metadata.culling;
        if let Some(r) = c.rating {
            if r > 0 {
                let _ = self.catalog.set_rating(id, r);
            }
        }
        if let Some(label) = c.color_label {
            if label > 0 {
                let _ = self.catalog.set_color_label(id, label);
            }
        }
        if let Some(pick) = c.pick_flag {
            if pick != 0 {
                let _ = self.catalog.set_pick_flag(id, pick);
            }
        }
        for kw in &c.keywords {
            let _ = self.catalog.add_keyword(id, kw);
        }
        Ok(())
    }

    /// If `auto_write_xmp_sidecars` is enabled and the photo's original is reachable, sync
    /// its companion `.xmp` sidecar.
    pub(crate) fn maybe_auto_write_xmp(&mut self, id: &PhotoId) -> Result<()> {
        if !self.auto_write_xmp_sidecars()? {
            return Ok(());
        }
        if let Some(record) = self.catalog.photo(id)? {
            if record.file_path.is_file() {
                let _ = self.write_xmp_sidecar(id)?;
            }
        }
        Ok(())
    }
}
