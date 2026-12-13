//! End-to-end integration tests for P2-10 (Metadata depth):
//! - Full EXIF/GPS/IPTC/copyright ingestion on import
//! - Companion XMP sidecar read/write with preservation of foreign namespaces (e.g. `crs:*`)
//! - Originals never modified
//! - Source metadata preserved in JPEG & TIFF exports by default, with explicit opt-out modes

mod common;

use std::fs;

use latent_app::{
    DescriptiveMetadata, ExportFormat, ExportMetadataOptions, ImportOptions, TiffDepth,
};
use latent_core::hash_file;
use latent_dng_fixture::{write_dng, FixtureSpec};

use common::TestLibrary;

#[test]
fn import_reads_existing_xmp_sidecar_and_leaves_original_untouched() {
    let mut t = TestLibrary::new("meta-import-xmp");
    let photos = t.dir.photos();
    let dng = photos.join("harbor.dng");
    write_dng(&dng, &FixtureSpec::default()).unwrap();
    let orig_hash = hash_file(&dng).unwrap();

    // Write a Lightroom-like XMP sidecar next to the DNG before importing.
    let sidecar = photos.join("harbor.xmp");
    let lr_xmp = r#"<?xpacket begin="﻿" id="W5M0MpCehiHzreSzNTczkc9d"?>
<x:xmpmeta xmlns:x="adobe:ns:meta/">
 <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
  <rdf:Description rdf:about=""
    xmlns:xmp="http://ns.adobe.com/xap/1.0/"
    xmlns:dc="http://purl.org/dc/elements/1.1/"
    xmlns:photoshop="http://ns.adobe.com/photoshop/1.0/"
    xmlns:Iptc4xmpCore="http://iptc.org/std/Iptc4xmpCore/1.0/xmlns/"
    xmlns:xmpRights="http://ns.adobe.com/xap/1.0/rights/"
    xmlns:exif="http://ns.adobe.com/exif/1.0/"
    xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
    xmp:Rating="4"
    xmp:Label="Green"
    xmpRights:Marked="True"
    photoshop:Headline="Morning Ferry"
    photoshop:City="Seattle"
    photoshop:Country="United States"
    Iptc4xmpCore:CountryCode="USA"
    exif:GPSLatitude="47,36.3672N"
    exif:GPSLongitude="122,19.9242W"
    crs:Exposure2012="+0.50">
   <dc:title><rdf:Alt><rdf:li xml:lang="x-default">Elliott Bay</rdf:li></rdf:Alt></dc:title>
   <dc:description><rdf:Alt><rdf:li xml:lang="x-default">Fog lifting over the sound.</rdf:li></rdf:Alt></dc:description>
   <dc:creator><rdf:Seq><rdf:li>Jane Doe</rdf:li></rdf:Seq></dc:creator>
   <dc:rights><rdf:Alt><rdf:li xml:lang="x-default">© 2026 Jane Doe</rdf:li></rdf:Alt></dc:rights>
   <dc:subject><rdf:Bag><rdf:li>ferry</rdf:li><rdf:li>puget sound</rdf:li></rdf:Bag></dc:subject>
  </rdf:Description>
 </rdf:RDF>
</x:xmpmeta>
<?xpacket end="w"?>"#;
    fs::write(&sidecar, lr_xmp).unwrap();
    let sidecar_before = fs::read(&sidecar).unwrap();

    let report = t
        .library
        .import_folder(&photos, &ImportOptions::default())
        .unwrap();
    assert_eq!(report.imported.len(), 1);
    let id = report.imported[0].photo_id;

    // Neither the original RAW nor the existing sidecar may be modified during import.
    assert_eq!(hash_file(&dng).unwrap(), orig_hash);
    assert_eq!(fs::read(&sidecar).unwrap(), sidecar_before);

    // Full metadata and culling state should be populated in the catalog.
    let meta = t.library.metadata(&id).unwrap();
    assert_eq!(meta.iptc.title.as_deref(), Some("Elliott Bay"));
    assert_eq!(meta.iptc.caption.as_deref(), Some("Fog lifting over the sound."));
    assert_eq!(meta.iptc.headline.as_deref(), Some("Morning Ferry"));
    assert_eq!(meta.iptc.creator.as_deref(), Some("Jane Doe"));
    assert_eq!(meta.iptc.copyright.as_deref(), Some("© 2026 Jane Doe"));
    assert_eq!(meta.iptc.copyright_marked, Some(true));
    assert_eq!(meta.iptc.city.as_deref(), Some("Seattle"));
    assert_eq!(meta.iptc.country.as_deref(), Some("United States"));
    assert_eq!(meta.iptc.country_code.as_deref(), Some("USA"));
    assert_eq!(meta.culling.rating, Some(4));
    assert_eq!(meta.culling.color_label, Some(4));
    assert_eq!(meta.culling.keywords, vec!["ferry", "puget sound"]);
    let gps = meta.exif.gps.as_ref().and_then(|g| g.position).expect("GPS from sidecar");
    assert!((gps.latitude - 47.6061).abs() < 1e-3);
    assert!((gps.longitude + 122.3321).abs() < 1e-3);

    // Edit metadata in catalog and write sidecar; foreign crs:Exposure2012 must survive!
    let mut updated = meta.iptc.clone();
    updated.credit = Some("Jane Doe Archive".into());
    t.library.set_descriptive_metadata(&id, &updated).unwrap();
    t.library.set_rating(&id, 5).unwrap();
    t.library.set_pick_flag(&id, 1).unwrap();
    t.library.add_keyword(&id, "maritime").unwrap();

    let written_path = t.library.write_xmp_sidecar(&id).unwrap();
    assert_eq!(written_path, sidecar);
    assert_eq!(hash_file(&dng).unwrap(), orig_hash, "original DNG must stay untouched");

    let rewritten_xml = fs::read_to_string(&sidecar).unwrap();
    assert!(
        rewritten_xml.contains("crs:Exposure2012=\"+0.50\""),
        "foreign Lightroom crs:* attributes must be preserved:\n{rewritten_xml}"
    );
    let reparsed = latent_meta::parse_xmp(&rewritten_xml).unwrap();
    assert_eq!(reparsed.metadata.culling.rating, Some(5));
    assert_eq!(reparsed.metadata.culling.pick_flag, Some(1));
    assert_eq!(reparsed.metadata.iptc.credit.as_deref(), Some("Jane Doe Archive"));
    assert!(reparsed.metadata.culling.keywords.contains(&"maritime".to_string()));
}

#[test]
fn export_preserves_metadata_by_default_and_honors_opt_out_policies() {
    let mut t = TestLibrary::new("meta-export");
    let photos = t.dir.photos();
    let dng = photos.join("scene.dng");
    write_dng(&dng, &FixtureSpec::default()).unwrap();

    let report = t
        .library
        .import_folder(&photos, &ImportOptions::default())
        .unwrap();
    let id = report.imported[0].photo_id;

    // Attach IPTC, copyright, location, keywords, and rating.
    let iptc = DescriptiveMetadata {
        title: Some("Alpine Ridge".into()),
        caption: Some("Late afternoon sun on granite.".into()),
        creator: Some("Alex Smith".into()),
        copyright: Some("© 2026 Alex Smith".into()),
        copyright_marked: Some(true),
        city: Some("Chamonix".into()),
        country: Some("France".into()),
        ..Default::default()
    };
    t.library.set_descriptive_metadata(&id, &iptc).unwrap();
    t.library.set_rating(&id, 5).unwrap();
    t.library.add_keyword(&id, "mountains").unwrap();

    // 1. Default JPEG export preserves camera EXIF, IPTC, copyright, location, and XMP.
    let jpg_all = t.dir.join("out_all.jpg");
    let rep = t
        .library
        .export_photo(&id, &jpg_all, ExportFormat::Jpeg { quality: 92 })
        .unwrap();
    assert!(rep.metadata_policy.contains("all metadata preserved"));
    let jpg_bytes = fs::read(&jpg_all).unwrap();
    // Verify JPEG decodes cleanly with an independent decoder.
    let mut dec = jpeg_decoder::Decoder::new(&jpg_bytes[..]);
    let pixels = dec.decode().expect("JPEG with metadata must decode cleanly");
    assert!(!pixels.is_empty());

    let read_all = latent_meta::container::read_bytes(&jpg_bytes);
    assert_eq!(
        read_all.exif.make.as_deref(),
        Some("Latent Synthetic Test Camera")
    );
    assert_eq!(read_all.exif.artist.as_deref(), Some("Alex Smith"));
    assert_eq!(read_all.exif.copyright.as_deref(), Some("© 2026 Alex Smith"));
    assert_eq!(
        read_all.iptc.as_ref().and_then(|i| i.city.as_deref()),
        Some("Chamonix")
    );
    let xmp_all = latent_meta::parse_xmp(read_all.xmp_packet.as_deref().unwrap()).unwrap();
    assert_eq!(xmp_all.metadata.iptc.title.as_deref(), Some("Alpine Ridge"));
    assert_eq!(xmp_all.metadata.culling.rating, Some(5));
    assert_eq!(xmp_all.metadata.culling.keywords, vec!["mountains"]);

    // 2. Default TIFF export preserves EXIF, IPTC, XMP, and ICC profile.
    let tif_all = t.dir.join("out_all.tif");
    t.library
        .export_photo(&id, &tif_all, ExportFormat::Tiff { bits: TiffDepth::Eight })
        .unwrap();
    let tif_bytes = fs::read(&tif_all).unwrap();
    assert!(latent_render::export::read_icc_from_tiff(&tif_bytes).is_some());
    let read_tif = latent_meta::container::read_bytes(&tif_bytes);
    assert_eq!(read_tif.exif.artist.as_deref(), Some("Alex Smith"));
    assert_eq!(read_tif.exif.copyright.as_deref(), Some("© 2026 Alex Smith"));
    assert_eq!(
        read_tif.iptc.as_ref().and_then(|i| i.city.as_deref()),
        Some("Chamonix")
    );
    assert!(read_tif.xmp_packet.is_some());

    // 3. Opt-out: no-location strips city/country while preserving copyright & camera EXIF.
    let jpg_noloc = t.dir.join("out_noloc.jpg");
    t.library
        .export_photo_with_options(
            &id,
            &jpg_noloc,
            ExportFormat::Jpeg { quality: 92 },
            ExportMetadataOptions::no_location(),
        )
        .unwrap();
    let read_noloc = latent_meta::container::read_bytes(&fs::read(&jpg_noloc).unwrap());
    assert_eq!(read_noloc.exif.copyright.as_deref(), Some("© 2026 Alex Smith"));
    assert!(read_noloc.iptc.as_ref().and_then(|i| i.city.as_deref()).is_none());

    // 4. Opt-out: copyright-only strips camera EXIF and keywords, keeps copyright & creator.
    let jpg_copy = t.dir.join("out_copyright.jpg");
    t.library
        .export_photo_with_options(
            &id,
            &jpg_copy,
            ExportFormat::Jpeg { quality: 92 },
            ExportMetadataOptions::copyright_only(),
        )
        .unwrap();
    let read_copy = latent_meta::container::read_bytes(&fs::read(&jpg_copy).unwrap());
    assert!(read_copy.exif.make.is_none());
    assert_eq!(read_copy.exif.copyright.as_deref(), Some("© 2026 Alex Smith"));
    assert_eq!(read_copy.exif.artist.as_deref(), Some("Alex Smith"));
    let xmp_copy = latent_meta::parse_xmp(read_copy.xmp_packet.as_deref().unwrap()).unwrap();
    assert!(xmp_copy.metadata.culling.keywords.is_empty());

    // 5. Opt-out: strip-all removes EXIF, IPTC and XMP while keeping the ICC color profile.
    let jpg_strip = t.dir.join("out_strip.jpg");
    let rep_strip = t
        .library
        .export_photo_with_options(
            &id,
            &jpg_strip,
            ExportFormat::Jpeg { quality: 92 },
            ExportMetadataOptions::strip_all(),
        )
        .unwrap();
    assert!(rep_strip.metadata_policy.contains("stripped"));
    let strip_bytes = fs::read(&jpg_strip).unwrap();
    assert!(latent_render::export::read_icc_from_jpeg(&strip_bytes).is_some());
    let read_strip = latent_meta::container::read_bytes(&strip_bytes);
    assert!(read_strip.exif.is_empty());
    assert!(read_strip.iptc.is_none());
    assert!(read_strip.xmp_packet.is_none());
}

#[test]
fn auto_write_xmp_sidecar_is_off_by_default_and_works_when_enabled() {
    let mut t = TestLibrary::new("meta-autoxmp");
    let photos = t.dir.photos();
    let dng = photos.join("auto.dng");
    write_dng(&dng, &FixtureSpec::default()).unwrap();

    let report = t
        .library
        .import_folder(&photos, &ImportOptions::default())
        .unwrap();
    let id = report.imported[0].photo_id;
    let sc = photos.join("auto.xmp");

    // Off by default: changing rating does NOT create a sidecar.
    assert!(!t.library.auto_write_xmp_sidecars().unwrap());
    t.library.set_rating(&id, 3).unwrap();
    assert!(!sc.exists(), "sidecar must not be written unless opted in or requested");

    // Opt in: changing metadata automatically writes the sidecar.
    t.library.set_auto_write_xmp_sidecars(true).unwrap();
    t.library
        .set_descriptive_metadata(
            &id,
            &DescriptiveMetadata {
                copyright: Some("© 2026 Auto".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(sc.is_file(), "sidecar should be created when auto_write_xmp_sidecars is enabled");
    let parsed = latent_meta::read_sidecar(&sc).unwrap();
    assert_eq!(parsed.metadata.culling.rating, Some(3));
    assert_eq!(parsed.metadata.iptc.copyright.as_deref(), Some("© 2026 Auto"));

    // External edit to sidecar is picked up by read_xmp_sidecar.
    let ext = parsed.metadata;
    let mut ext2 = ext;
    ext2.iptc.city = Some("Portland".into());
    ext2.culling.keywords.push("external".into());
    latent_meta::write_sidecar(&dng, &ext2, Some("ExternalApp")).unwrap();

    assert!(t.library.read_xmp_sidecar(&id).unwrap());
    let reloaded = t.library.metadata(&id).unwrap();
    assert_eq!(reloaded.iptc.city.as_deref(), Some("Portland"));
    assert!(reloaded.culling.keywords.contains(&"external".to_string()));
}
