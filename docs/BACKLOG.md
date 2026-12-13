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
Qt, the CLI and the iPhone share `latent-edit/v1`. The Mac stores edit revisions, the undo timeline and cursor in `sync.sqlite`. Qt supports preview during drag, commit on release, crop, reset and hold-to-compare. [Store and migration](decisions/0006-one-edit-store.md)

### P2-3 JPEG and TIFF export with an embedded output profile — done for sRGB (phase 2)
Shipped: full-resolution JPEG (`jpeg-encoder`) and uncompressed TIFF at 8 or 16 bits per
sample, each embedding the exact sRGB profile the render used (JPEG APP2 `ICC_PROFILE`, TIFF
tag 34675), always through the full-quality path and with the stored edits applied. The
16-bit TIFF honestly reports that it zero-extends 8-bit display-encoded values rather than
claiming recovered precision. Remaining: output profiles beyond sRGB (Adobe RGB, Display P3,
ProPhoto) — the display transform can target them, but export and the UI offer sRGB only.

### P2-4 Real gamut mapping and a proper display transform — done
Shipped: the phase-1 per-channel clip is replaced by a faithful Rust port of the
Academy's official ACES 1.3.1 transforms (`RRT.a1.0.3` plus the front half of
`ODT.Academy.RGBmonitor_100nits_dim.a1.0.3`): glow module, red modifier, global
desaturation (0.96), the c5 filmic spline per channel, the c9 output spline, cinema
white/black scaling (48 / 0.02 nits), dim-surround gamma (Y^0.9811 in xyY) and ODT
desaturation (0.93). The ODT's output matrix, D60→D65 Bradford adaptation and the
display's transfer function are delegated to Little CMS against the *real* display
or export profile. The port is validated against an independent pure-Python f32
transcription of the same CTL files (33 vectors, including the CTL ground-truth
knot points `c5(0.18)=4.8`, `c9(c5(0.18))=4.8`, `c9(c5(0.18·2^6.5))=48`).
Measured on the owner's 44.3 MP Panasonic RW2s: **0 clipped samples** (phase 1 was
0.015%); the mid-grey anchor moved from sRGB 118 (colorimetric) to sRGB 91 (the
Academy's design point); tone+lcms went from 0.33 s to 4.2 s per render (the
splines and RRT helpers cost more per pixel; P2-5's GPU path is the fix). Decision
[0007](decisions/0007-aces-display-transform.md) covers the port, the two
documented deviations (non-finite sanitisation, AP1 clamp before Little CMS), the
look changes and the remaining open items.

### P2-5 Tile-based, GPU-accelerated rendering with bounded caches — done
Shipped: `latent-gpu` crate with wgpu compute shaders implementing the full ACES 1.3.1 display transform (RRT.a1.0.3 + ODT.Academy.RGBmonitor_100nits_dim.a1.0.3). Tile-based processing (2M pixels per tile) works within GPU buffer limits (128MB) and dispatch workgroup limits (65535). Integrated into `latent-render` via `RenderMode` enum and `--gpu` CLI flag. Automatic fallback to CPU if GPU initialization fails. Performance on 44.3 MP files: CPU 4.2s tone+lcms, GPU 4.5s (currently slower due to tile overhead and CPU-GPU transfer; EditKernel still on CPU). Memory: CPU 1.66GB RSS, GPU 2.78GB RSS. Infrastructure complete; future optimization: move EditKernel to GPU, optimize WGSL shaders, reduce tile overhead.

### P2-6 Per-monitor display profiles — done
Shipped: `DisplayProfile.mm` reads the ICC profile, display ID, localized monitor name, and
wide-gamut capability (`NSDisplayGamutP3`) for the specific `NSScreen` hosting the window
(with per-display `CGDisplayCopyColorSpace(displayId)` fallback rather than hardcoding
`CGMainDisplayID()`), synchronises `NSWindow.colorSpace` to that screen's native colour
space so Little CMS's monitor-profiled pixels pass to the panel without sRGB clamping or
double profiling, and observes `NSWindowDidChangeScreenNotification`,
`NSWindowDidChangeScreenProfileNotification`, and
`NSApplicationDidChangeScreenParametersNotification` (alongside Qt's `QWindow::screenChanged`).
Moving the window between monitors or changing a display's calibrated ICC profile live
debounces and updates `Library::set_display_profile` via `latent_library_set_display_icc`,
refreshes status/diagnostics/render reports, and automatically re-renders the active photo
against the new monitor's profile. `DisplayProfile::from_display_icc` eagerly validates
RGB ICC profiles via Little CMS (leaving the active profile intact on corrupt bytes),
`latent-color` adds Display P3 and Adobe RGB (1998) profile builders + wide-gamut transform
tests, and `latent-render`'s GPU path now also runs the Little CMS display-profile transform
so both CPU and GPU renders honour wide-gamut and per-monitor ICC profiles.

### P2-7 Performance preferences and diagnostics panel — partially done (phase 2)
Shipped: preferences persisted in the catalog (memory budget, thumbnail edge and quality,
render-thumbnails-on-import) with a CLI (`latent prefs`) and a Settings dialog in the shell;
cache statistics and clear (`latent cache`, Settings menu); the diagnostics report already
exists from phase 1 and now includes preferences and cache state. Remaining: the memory budget
is stored and reported but only enforced once the bounded cache lands (P2-5), and disk-cache
limits plus background concurrency limits are still missing.

### P2-8 Import modes beyond add-in-place — done
Shipped: `ImportMode` now supports `AddInPlace` (default), `Copy`, `Move`, and `Managed`
(app-managed originals organised by date `YYYY/YYYY-MM-DD` or `YYYY/MM`, project,
date+project, preserved source subfolders, flat, or custom `{token}` folder templates with
path-traversal protection). `latent-app::importing` adds validated `{token}` rename templates
(`{orig}`, `{custom}`, `{date}`, `{date_iso}`, `{year}`, `{month}`, `{day}`, `{time}`,
`{hour}`, `{minute}`, `{second}`, `{client}`, `{project}`, `{session}`, `{camera}`,
`{model}`, `{make}`, `{seq}`, `{seq:N}`) with automatic extension preservation, sidecar
discovery and co-transfer (`.xmp`, `.dop`, `.pp3`, `.cos`, `.aae`, `.thm`, `.arp`, `.on1`,
`.nksc` in both `stem.ext` and `filename.ext` forms), pre-copy duplicate detection by path
and BLAKE3 content hash, and non-overwriting collision policies (`Fail` default, `AutoSuffix`
opt-in). Every copy/move writes to a sibling temporary file, re-reads the destination from
disk to verify its BLAKE3 hash and byte length, places without overwriting, and commits to
SQLite; `Move` additionally requires explicit consent (`allow_delete_source = true` /
`--confirm-delete-source` / UI consent + confirmation) and removes source RAWs and sidecars
only after verified copy and catalog commit succeed. Post-import batch renaming
(`preview_batch_rename`, `batch_rename`, `latent rename`) uses two-phase filesystem and
transactional SQLite updates so overlapping sequence shifts and swaps succeed cleanly while
preserving `photo_id`, edits, previews, ratings, labels, and keywords. Exposed across
`latent-cli` (`latent import --mode/--dest/--org/--rename/--dry-run`, `latent rename`),
`latent-capi` (ABI v3 with cached `ImportScan` live preview), and the Qt desktop shell
(`ImportDialog` with live preview table, multi-select grid, and `BatchRenameDialog`).

### P2-9 Culling and library management — done
Shipped: schema migration v4 adds `rating` (0-5 stars), `color_label` (0-5 colors), `pick_flag` (-1/0/1) to the photos table, plus `keywords` and `photo_keywords` tables for many-to-many tag relationships. The Rust API exposes `set_rating`, `set_color_label`, `set_pick_flag`, `add_keyword`, `remove_keyword`, and `keywords` methods on both `Catalog` and `Library`. The C API adds corresponding functions (`latent_library_set_rating`, etc.) and extends `LatentPhotoSummary` with the new fields. The desktop UI displays stars (★), color labels, and pick/reject indicators in the grid, with keyboard shortcuts: 0-5 for stars, 6-9 for colors, P/X/U for pick/reject/unflag. Phase 4 adds a filter bar with sort dropdown (capture date, file name, import order, camera, rating, label), rating filter (≥N stars), color label filter, and "hide rejected" checkbox. `PhotoFilter` struct and `photos_filtered()` method support combined AND filters with keyword OR matching. Phase 5 adds text search across filename, camera model, and keywords (case-insensitive substring matching). Phase 6 adds smart collections: schema migration v5 adds `collections` table with filter criteria stored as JSON; Rust/C API for CRUD operations on collections; collections can be created, edited, deleted, and their photos retrieved. Phase 7 adds advanced features: duplicate detection (`find_duplicates()` groups photos by content_hash), missing-file relinking (`relink_photo()` updates file_path with conflict detection), and external-drive reconnect handling (already supported via `online`/`offline` status and `refresh_availability()`).

### P2-10 Metadata depth — done
Shipped: new `latent-meta` crate reads EXIF/GPS/IPTC-IIM/XMP from TIFF-family RAW, RW2,
ORF, CR3, RAF and JPEG, writes companion `.xmp` sidecars without touching originals, and
builds export EXIF/IPTC/XMP payloads. Catalog schema migration v6 adds `photo_metadata`
(full EXIF JSON snapshot, searchable IPTC/copyright/location columns, GPS, sidecar path/hash).
Import stores metadata (sidecar overrides embedded IPTC/culling when present). Library API
covers show/set/refresh, optional auto-write XMP on metadata/culling edits (off by default),
and export policies (`all`, `no-location`, `copyright-only`, `strip-all`; default preserves
source metadata). CLI `latent meta …`, C ABI, Qt Metadata panel (read-only EXIF/GPS, editable
IPTC/keywords, Write/Read XMP), Export → Metadata Policy menu, and Preferences auto-XMP
toggle. Covered by `latent-meta` unit tests and `latent-app`/`latent-capi` integration tests.
Remaining deliberately deferred: Lightroom catalog migration; writing metadata back into
originals; mobile editing of IPTC over sync.

### P2-11 Catalog backups and restore — done
Shipped: consistent catalog + edit-store backups as self-contained directories (`catalog.latent`
via `VACUUM INTO`, `sync.sqlite`, `manifest.json` with BLAKE3 checksums). Disposable preview
caches and original RAWs are excluded (spec §7). Crash-safe staging under
`.latent-backup-tmp-*` publishes only after SQLite integrity checks and checksumming; restore
refuses unhealthy backups, creates a `pre-restore` safety snapshot, clears stale `-wal`/`-shm`
sidecars, and verifies restored DBs. Automatic backup policy (enable/interval/retention) is
persisted in catalog preferences with pruning of oldest auto backups; incomplete staging
directories are cleaned on open. Exposed via `latent-app` (`backup` module), CLI
(`latent backup create|list|verify|restore|auto|policy`, `latent integrity`), C ABI, and Qt
(**File → Catalog Backups & Restore…** with health check, policy controls, verify, and restore).
Covered by `backup_and_restore` integration tests (round-trip metadata/edits, tamper detection,
corrupt-DB recovery, auto policy + retention).

### P2-12 Embedded-preview extraction coverage — done (phase 2 validation)
Shipped: `latent-dng-fixture` can write a second IFD carrying a synthetic embedded JPEG preview
(`FixtureSpec::embedded_preview_jpeg`), giving `latent_render::embedded_preview` and the
LibRaw thumbnail path an end-to-end test; this is also what reproduced and fixed the
zero-dimension thumbnail bug found during real-camera validation.

---

## P3 — 0.1 mobile

Phase 3 delivered P3-1…P3-3 (see `docs/PHASE3_REPORT.md`). What remains:

### P3-4 Acceptance walkthrough on real hardware
Spec §2. Run the seven-step walkthrough on a physical iPhone + the 16 GB Mac, including
Wi-Fi disconnect/reconnect and the matched-profile comparison against the desktop export
using the full-resolution JPEG/TIFF exporter.

### P3-5 Desktop integration of synced edits — editing complete
Qt reads incoming device revisions and publishes Mac edits and undo/redo. Share/unshare, pairing approval and conflict resolution are available through `latent-syncd`. Their Qt interfaces remain open.

### P3-6 Kelvin temperature labels — done
Qt and the iPhone both estimate as-shot Kelvin from LibRaw camera data (`working.as_shot_kelvin()`), stored as optional `as_shot_kelvin` metadata in `.lsp` v1 smart previews, and display Kelvin labels (`latent_m_kelvin_label`) while falling back to relative mireds when camera WB data is absent or off-locus.

### P3-7 Smaller smart previews
Lossy wavelet/transform codec on log-encoded data (target 1–3 MB at 2048 px), with the
precision documented and tested like `.lsp` v1.

### P3-8 GPU renderer on iOS and macOS
wgpu/Metal compute pass for `EditKernel`, validated against the CPU reference.

### P3-9 Mac sync key in the Keychain
Move the Mac's static Noise key from `sync.sqlite` to the macOS Keychain.

### P3-10 Full-resolution export of synced edits — done
Qt and `latent export` produce JPEG, TIFF8 and TIFF16 from the original RAW with the synced parameters and embedded sRGB. The endpoint's `render-full` PNG command remains available for comparison.

### P3-11 Phone niceties — partially done
Shipped: persisted phone undo/redo timeline (`ClientStore` + `latent_m_undo`/`latent_m_redo`/`latent_m_history_json` + Editor toolbar), Display P3 rendering (`OutputSpace::DisplayP3` on wide-gamut displays + selectable sRGB/Display P3 JPEG export with Save to Photos), interactive Before/After split view + pinch-to-zoom, two-way culling metadata sync (`rating`, `color_label`, `pick_flag` + catalog `keywords`), Library search/filter/sort (matching desktop P2-9), EXIF/pipeline Photo Info inspector, and automatic Bonjour IP refresh on LAN DHCP changes. Remaining: background sync, multiple Macs.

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
