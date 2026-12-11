# Backlog — everything not built in phase 1

Phase 1 implemented spec section 13 step 1 ("Foundation") only. This file is the authoritative
list of what remains, written as explicit items so that "not built" is never mistaken for
"broken" or "secretly stubbed". Each item cites the specification section that asks for it.
Items finished by phase 2 (spec §13.2) are marked **done** with what shipped and, where
relevant, what deliberately remains.

Priority bands:
- **P2** — the 0.1 desktop milestone (spec §13.2).
- **P3** — the 0.1 mobile milestone (spec §13.3).
- **P4** — quality and workflow (spec §13.4).
- **P5** — professional tools and local AI (spec §13.5).
- **P6** — expanded platforms and connectivity (spec §13.6).
- **P7** — the 2.0 roadmap (spec §13.7).

---

## P2 — 0.1 desktop

### P2-1 Cache real Latent-render thumbnails for files with no embedded preview — done (phase 2)
Shipped: import renders a preview-quality Latent render for files whose camera embeds no
preview (preference `render_thumbnails_on_import`, CLI `--no-thumbs-on-import` to disable),
downsamples it with a box area filter (`ImageRgb8::downscale_box`), and stores it with
`previews.kind = 'latent-render'`; the grid labels it with the core's provenance string, so a
rendered tile never passes for a camera preview. Covered by `latent-app` tests.

### P2-2 Basic editing with undo/redo and persistence — done (phase 2)
Shipped: exposure, white balance (temperature/tint), contrast, saturation and crop as
parameters in `latent-core::edits` (versioned `EDIT_SCHEMA_VERSION`), persisted in the catalog
(`edits` + append-only `edit_history`, schema v2) and re-applied at render time; reset,
undo/redo over the persisted history (cursor seeded from the persisted current revision, so it
survives restarts), before/after, and crop by dragging on the image. The desktop shell gained
an Adjustments dock with debounced preview renders (drag previews write nothing; release
commits one revision). The ordering rule holds by construction: edits are one flat parameter
state applied in a fixed pipeline order, so adding a stage later cannot discard or reorder
existing parameters.

### P2-3 JPEG and TIFF export with an embedded output profile — done for sRGB (phase 2)
Shipped: full-resolution JPEG (`jpeg-encoder`) and uncompressed TIFF at 8 or 16 bits per
sample, each embedding the exact sRGB profile the render used (JPEG APP2 `ICC_PROFILE`, TIFF
tag 34675), always through the full-quality path and with the stored edits applied. The
16-bit TIFF honestly reports that it zero-extends 8-bit display-encoded values rather than
claiming recovered precision. Remaining: output profiles beyond sRGB (Adobe RGB, Display P3,
ProPhoto) — the display transform can target them, but export and the UI offer sRGB only.

### P2-4 Real gamut mapping and a proper display transform
Spec §5. Replace the phase-1 per-channel clip with an ACES RRT/ODT (or a documented equivalent)
including gamut mapping, highlight reconstruction interaction and hue preservation. The phase-1
`Latent Neutral Display Transform v1` is honest but deliberately simple; this item is what makes
it photographic. Measured today: saturated fixture primaries clip, and the render report counts
the clipped samples. The real-camera addendum in `docs/PHASE1_REPORT.md` quantifies the look gap
against the camera's own JPEG on the owner's Panasonic files (sky, platform and shadow regions);
phase 2 added exposure/contrast/saturation controls that let a photographer compensate by hand,
but the transform itself is unchanged.

### P2-5 Tile-based, GPU-accelerated rendering with bounded caches
Spec §6. wgpu/Metal backend, WGSL shaders, tile borders without seams, preview pyramids,
cancellation of obsolete jobs, bounded memory budget with a live usage readout, and OS memory
pressure response. Phase 1 is single-threaded CPU with one full-size scene-linear buffer
(1.64 GiB peak measured at 48 MP).

### P2-6 Per-monitor display profiles
Spec §5, §8. Re-read the ICC profile when the window moves between displays; calibrated
wide-gamut display support. Phase 1 reads the main screen once at startup.

### P2-7 Performance preferences and diagnostics panel — partially done (phase 2)
Shipped: preferences persisted in the catalog (memory budget, thumbnail edge and quality,
render-thumbnails-on-import) with a CLI (`latent prefs`) and a Settings dialog in the shell;
cache statistics and clear (`latent cache`, Settings menu); the diagnostics report already
exists from phase 1 and now includes preferences and cache state. Remaining: the memory budget
is stored and reported but only enforced once the bounded cache lands (P2-5), and disk-cache
limits plus background concurrency limits are still missing.

### P2-8 Import modes beyond add-in-place
Spec §7. Copy to a chosen folder/drive/NAS, move (with explicit consent and a verified copy
before deleting the source), app-managed organisation, rename templates with live preview,
duplicate and collision detection, batch renaming after import.

### P2-9 Culling and library management
Spec §7. Ratings, colour labels, pick/reject, keyboard navigation, compare/survey, stacks,
flags, filters, sorting, keywords, smart collections, search, duplicate detection, missing-file
relinking and external-drive reconnect handling.

### P2-10 Metadata depth
Spec §7. Full EXIF/IPTC/GPS/copyright, XMP sidecar read/write, and preservation of source
metadata unless the user opts out. Phase 1 stores a small EXIF subset in the catalog.

### P2-11 Catalog backups and restore
Spec §7. Automatic consistent backups, integrity checks (the `integrity_check` plumbing exists),
crash recovery and restore tests.

### P2-12 Embedded-preview extraction coverage — done (phase 2 validation)
Shipped: `latent-dng-fixture` can write a second IFD carrying a synthetic embedded JPEG preview
(`FixtureSpec::embedded_preview_jpeg`), giving `latent_render::embedded_preview` and the
LibRaw thumbnail path an end-to-end test; this is also what reproduced and fixed the
zero-dimension thumbnail bug found during real-camera validation.

---

## P3 — 0.1 mobile

### P3-1 SwiftUI app with the shared Rust core over a narrow FFI
Spec §3, §13.3. `latent-capi` is already the versioned C ABI this needs; the remaining work is
the iOS build, packaging and the SwiftUI surface.

### P3-2 Smart preview format
Spec §10. A downsampled scene-linear (or equivalent RAW-like) proxy plus metadata, so phone edits
behave like RAW edits for exposure and white balance. Ordinary baked JPEGs are explicitly
insufficient. Must document precision, resolution and limitations.

### P3-3 Secure LAN pairing and two-way sync
Spec §10. Explicit device authorisation, revocation, authenticated encryption, no anonymous
access, no automatic public port forwarding. Stable asset IDs, revision numbers, unique operation
IDs, durable local outbox, idempotent retries, transactional application, offline edit queues,
conflict handling that preserves rather than discards.

### P3-4 Acceptance walkthrough
Spec §2. The seven-step walkthrough, including the disconnect/reconnect and matched-profile
comparison steps, run on real hardware.

---

## P4 — quality and workflow

### P4-1 Demosaic and camera-profile quality
Spec §4, §5. Evaluate and benchmark demosaicing algorithms beyond AHD (LibRaw DHT/LMMSE, and
others), highlight reconstruction, and calibrated per-camera input profiles. Verify the owner's
priority cameras against real files: Panasonic Lumix S9 and S1R II (RW2), Canon PowerShot V1
(CR3), OM System TG-7 (ORF), Ricoh GR IV and GR Digital IV (DNG).

### P4-2 Looks and tone
Spec §5. Neutral/Standard/Portrait/Vivid looks, highlight/shadow controls, curves, HSL, levels,
clarity, sharpening, noise reduction.

### P4-3 Optics
Spec §8. Lens profiles, distortion, vignetting, chromatic aberration.

### P4-4 Presets and LUTs
Spec §8. Create/save/import/export presets; `.cube` and `.3dl` LUT import with domain and
colour-space validation, correct interpolation, intensity, and clear rejection of malformed
files.

### P4-5 Export recipes and batch
Spec §8. Output profile, bit depth, resize, sharpening, watermark, naming, metadata options,
batch queue and conflict policy.

### P4-6 Reference comparison tooling
Spec §12. Controlled reference renders, numeric tolerances derived from measured baselines, and
a side-by-side comparison tool.

---

## P5 — professional tools and local AI

Layers and masks, healing/clone/retouch, blend-mode groundwork, virtual copies, snapshots,
tethered capture, workspaces, plugin architecture; then local AI denoise and masking with
verified weights, licences and offline inference (spec §9). All post-0.1.

## P6 — expanded platforms and connectivity

Secure remote sync and live desktop rendering, Windows desktop (Direct3D 12 backend), expanded
mobile tools, and optional accounts **only** after a separate product decision (spec §1, §10,
§13.6).

## P7 — 2.0 roadmap

Photoshop-style blend modes and deferred compositing capabilities (spec §8, §13.7). Architect for
extension now; do not block earlier milestones on them.

---

## Explicitly not planned here

- Any account, subscription, cloud storage or AI-credit requirement for core functionality
  (spec §1 forbids it).
- Telemetry or upload of any kind during normal editing (spec §12).
- Adobe or Capture One code, branding or assets (spec §14).
