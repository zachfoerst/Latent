# Backlog — everything not built in phase 1

Phase 1 implemented spec section 13 step 1 ("Foundation") only. This file is the authoritative
list of what remains, written as explicit items so that "not built" is never mistaken for
"broken" or "secretly stubbed". Each item cites the specification section that asks for it.

Priority bands:
- **P2** — the 0.1 desktop milestone (spec §13.2).
- **P3** — the 0.1 mobile milestone (spec §13.3).
- **P4** — quality and workflow (spec §13.4).
- **P5** — professional tools and local AI (spec §13.5).
- **P6** — expanded platforms and connectivity (spec §13.6).
- **P7** — the 2.0 roadmap (spec §13.7).

---

## P2 — 0.1 desktop

### P2-1 Cache real Latent-render thumbnails for files with no embedded preview
Spec §6, §7. Today a file without an embedded camera preview gets a text placeholder tile.
Add an import option that decodes at preview quality, downsamples with a proper area filter
(not the nearest-neighbour `downscale_to_fit`), and stores the result with
`previews.kind = 'latent-render'` so the grid can label it as a Latent render. The schema
column already exists; only the generation path is missing.

### P2-2 Basic editing with undo/redo and persistence
Spec §2, §8, §5. Exposure, white balance (temperature/tint), contrast, saturation, crop; reset;
undo/redo; before/after. Edits are parameters on a versioned graph, stored in the catalog, and
re-applied at render time — the `RenderRequest` in `latent-app` is the seam where they enter.
Must include the spec's ordering rule: the photographer edits in any order and adding a stage
later must not discard or reorder existing parameters.

### P2-3 JPEG and TIFF export with an embedded output profile
Spec §2, §8. sRGB default; Adobe RGB, Display P3 and ProPhoto where supported. Full-resolution
export must use the full-quality path, never a preview. TIFF must embed the ICC profile and
preserve 16-bit depth.

### P2-4 Real gamut mapping and a proper display transform
Spec §5. Replace the phase-1 per-channel clip with an ACES RRT/ODT (or a documented equivalent)
including gamut mapping, highlight reconstruction interaction and hue preservation. The phase-1
`Latent Neutral Display Transform v1` is honest but deliberately simple; this item is what makes
it photographic. Measured today: saturated fixture primaries clip, and the render report counts
the clipped samples.

### P2-5 Tile-based, GPU-accelerated rendering with bounded caches
Spec §6. wgpu/Metal backend, WGSL shaders, tile borders without seams, preview pyramids,
cancellation of obsolete jobs, bounded memory budget with a live usage readout, and OS memory
pressure response. Phase 1 is single-threaded CPU with one full-size scene-linear buffer
(1.64 GiB peak measured at 48 MP).

### P2-6 Per-monitor display profiles
Spec §5, §8. Re-read the ICC profile when the window moves between displays; calibrated
wide-gamut display support. Phase 1 reads the main screen once at startup.

### P2-7 Performance preferences and diagnostics panel
Spec §2, §12. Memory budget (GB or percent), disk cache limit, background concurrency limits,
and the opt-in local diagnostics report (camera/format, engine and profile versions, edit
parameters, timings, memory, errors) with a preview before sharing.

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

### P2-12 Embedded-preview extraction coverage
Spec §12. The synthetic fixtures carry no preview IFD, so the extraction path is covered only by
the catalog-level tests. Generate a fixture DNG that *does* contain an embedded JPEG preview so
`latent_render::embedded_preview` has an end-to-end test.

---

## P3 — 0.1 mobile

Phase 3 delivered P3-1…P3-3 (see `docs/PHASE3_REPORT.md`). What remains:

### P3-4 Acceptance walkthrough on real hardware
Spec §2. Run the seven-step walkthrough on a physical iPhone + the 16 GB Mac, including
Wi-Fi disconnect/reconnect and the matched-profile comparison against the desktop export
(needs phase 2's JPEG/TIFF export, see P3-10).

### P3-5 Desktop integration of synced edits
Reconcile phase 2's edit model with `latent-edit/v1` and route desktop edits through
`ServerStore::apply_local_edit` (docs/decisions/0005-edit-params-v1.md); add share/unshare,
pairing approval and conflict resolution to the Qt shell via the Rust API.

### P3-6 Kelvin temperature labels
Expose LibRaw `cam_mul` from the shim, store the as-shot CCT in smart-preview metadata and
show Kelvin in both UIs (parameter semantics unchanged).

### P3-7 Smaller smart previews
Lossy wavelet/transform codec on log-encoded data (target 1–3 MB at 2048 px), with the
precision documented and tested like `.lsp` v1.

### P3-8 GPU renderer on iOS and macOS
wgpu/Metal compute pass for `EditKernel`, validated against the CPU reference.

### P3-9 Mac sync key in the Keychain
Move the Mac's static Noise key from `sync.sqlite` to the macOS Keychain.

### P3-10 Full-resolution export of synced edits
`latent-syncd render-full` renders PNG through the edit kernel; replace with phase 2's
JPEG/TIFF export with embedded profile once it lands.

### P3-11 Phone niceties
Undo/redo on the phone, Display P3 output, background sync, multiple Macs, before/after
split view, star ratings sync.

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
