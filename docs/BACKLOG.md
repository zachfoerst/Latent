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

### P2-3 JPEG and TIFF export with an embedded output profile — done
Shipped: full-resolution JPEG (`jpeg-encoder`) and uncompressed TIFF at 8 or 16 bits per
sample, each embedding the exact ICC profile the render used (JPEG APP2 `ICC_PROFILE`, TIFF
tag 34675), always through the full-quality path and with the stored edits applied. The
16-bit TIFF honestly reports that it zero-extends 8-bit display-encoded values rather than
claiming recovered precision. Output profiles: sRGB (default), Display P3, Adobe RGB (1998),
and ProPhoto RGB via `ExportProfile`, CLI `--profile`, C ABI v6
(`LATENT_EXPORT_PROFILE_*`), and the desktop Export → Output Profile menu. Embedded ICC
bytes always match the profile rendered against.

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
splines and RRT helpers cost more per pixel; P2-5 targets this cost). Decision
[0007](decisions/0007-aces-display-transform.md) covers the port, the two
documented deviations (non-finite sanitisation, AP1 clamp before Little CMS), the
look changes and the remaining open items.

### P2-5 Tile-based, GPU-accelerated rendering with bounded caches — done
Shipped: `latent-gpu` fuses EditKernel (WB, exposure, contrast, saturation) with the ACES
1.3.1 RRT/ODT in one WGSL compute pass per band; pooled GPU buffers avoid per-tile alloc
storms; tiles stay ≤2M pixels within Little CMS bands. CPU and GPU share clipping statistics
and destination-profile conversion (clamp + LCMS remain on the host). GPU requests fail
explicitly if no adapter is available. Parity test
`gpu_matches_cpu_through_colour_management` allows one 8-bit level per channel. Memory/disk
cache enforcement lives in P2-7. Full-frame scene buffers are still allocated at decode
(bounded interactive caches are P2-7); further speedups (persistent device in `Library`,
EditKernel-free decode banding) remain optional follow-ups.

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

### P2-7 Performance preferences and diagnostics panel — done
Shipped: preferences persisted in the catalog (memory budget, disk cache limit, background
concurrency, thumbnail edge/quality, render-thumbnails-on-import) with CLI (`latent prefs`),
C ABI v5, and the Qt Settings dialog. The memory budget bounds an in-memory LRU render cache
(automatic default 2048 MB; best-effort — a single interactive render is never refused). The
disk cache limit prunes least-recently-accessed preview payloads (schema v8
`accessed_at_unix`) after import and when prefs change. Background concurrency caps the
shared gate and is mirrored onto `QThreadPool`. Diagnostics report preferences, preview cache,
render-cache usage, and concurrency. Covered by `prefs_and_limits` and unit tests in
`memory_cache` / `concurrency`.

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
`latent-capi` (ABI v4 with cached `ImportScan` live preview), and the Qt desktop shell
(`ImportDialog` with live preview table, multi-select grid, and `BatchRenameDialog`).

### P2-9 Culling and library management — implemented

Qt supports ratings (0–5), labels (6–9 and Shift+0 for blue), pick/reject/unflag
(P/X/U), text search across filename, camera make/model and keywords, and smart
collection creation, editing, deletion and browsing. Collection filters and sort
order persist in the catalog. Keyword assignment is available in the Rust and C APIs.

The Library menu and CLI support optional duplicate imports, review of identical
content, keeper selection and relinking missing files after checking the content hash.
Migration 7 adds the keeper table. Selecting a keeper retains all copies and their
edits. See the [library workflow](../README.md#library-management) and
[offscreen Qt test](../desktop/tests/LibraryWorkflow.cpp).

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

### P3-4 Acceptance walkthrough on real hardware — prep done; device pending
Spec §2. Mac half scripted (`scripts/p3-4-mac-half.sh`) with a step checklist in
`docs/P3-4_CHECKLIST.md`. Remaining: run the seven-step walkthrough on a physical iPhone + the
16 GB Mac, including Wi-Fi disconnect/reconnect and the matched-profile comparison against the
desktop export using the full-resolution JPEG/TIFF exporter.

### P3-5 Desktop integration of synced edits — done
Qt reads incoming device revisions and publishes Mac edits and undo/redo. File → Phone Sync… provides pairing approval (six-digit code), device revoke, conflict keep-Mac / take-device, and share/unshare of the grid selection. The same operations remain available through `latent-syncd`. C ABI v7.

### P3-6 Kelvin temperature labels — done
Qt and the iPhone both estimate as-shot Kelvin from LibRaw camera data (`working.as_shot_kelvin()`), stored as optional `as_shot_kelvin` metadata in `.lsp` v1 smart previews, and display Kelvin labels (`latent_m_kelvin_label`) while falling back to relative mireds when camera WB data is absent or off-locus.

### P3-7 Smaller smart previews — done
Shipped: default `.lsp` payload `log2q-haar-deflate/v1` (signed log₂ scene-linear → integer
Haar DWT → optional band quant / HH deadzone → zigzag/DEFLATE) in `latent-smartpreview`.
Near-lossless v1 remains decodable; `SourceInfo::force_v1` / `LATENT_SMARTPREVIEW_FORCE_V1`
keep the old encoder for tests. Precision, size, and fidelity are in
[ADR 0003](decisions/0003-smart-preview-format.md). Default settings favour fidelity (~22 %
smaller than v1 on synthetic 2048 px); re-measure on real 44 MP RW2 and raise `detail_qstep`
or add chroma decorrelation if the 1–3 MB band needs a second pass.

### P3-8 GPU renderer on iOS and macOS — done
Shipped earlier on macOS (P2-5): fused EditKernel + ACES WGSL in `latent-gpu`. iOS
`latent_m_render` now uses the same Metal/wgpu pass when an adapter is available, then the
shared CPU output matrix + OETF (`encode_display_ap1`); falls back to the CPU reference
otherwise. Status JSON reports `"gpu": true|false`. Parity test allows one 8-bit level.

### P3-9 Mac sync key in the Keychain — done
The Mac's static Noise key lives in the macOS Keychain
(`app.latent.desktop.sync-identity`, `AfterFirstUnlockThisDeviceOnly`). A legacy value
in `sync.sqlite` is migrated once and deleted from the database.

### P3-10 Full-resolution export of synced edits — done
Qt and `latent export` produce JPEG, TIFF8 and TIFF16 from the original RAW with the synced parameters and embedded sRGB. The endpoint's `render-full` PNG command remains available for comparison.

### P3-11 Phone niceties — done
Shipped earlier: undo/redo timeline, Display P3, Before/After + pinch-zoom, culling sync,
library filter/sort, Photo Info, Bonjour IP refresh. **P3-11 remainder:** iOS
`BGAppRefreshTask` background sync (`app.latent.mobile.refresh`) plus a brief
`UIApplication` background flush when leaving with a non-empty outbox; multi-Mac
`known_servers` registry with activate / remove / discard-outbox (one active pin at a
time; switch refused while unsent edits exist). Mobile C ABI v4.

## P4 — quality and workflow

### P4-1 Demosaic and camera-profile quality
Spec §4, §5. Evaluate and benchmark demosaicing algorithms beyond AHD (LibRaw DHT/LMMSE, and
others), highlight reconstruction, and calibrated per-camera input profiles. Verify the owner's
priority cameras against real files: Panasonic Lumix S9 and S1R II (RW2), Canon PowerShot V1
(CR3), OM System TG-7 (ORF), Ricoh GR IV and GR Digital IV (DNG).

- **Shipped (tooling & pipeline):**
  - Expanded `latent-raw` C++ shim and `DecodeOptions` to expose all 7 verified LibRaw 0.22.3 Bayer demosaic algorithms (`Fast`, `Vng`, `Ppg`, `Ahd`, `Dcb`, `Dht`, `Aahd`), full highlight modes (`Clip`, `Unclip`, `Blend`, `Reconstruct(3..=9)`), `green_matching`, `dcb_iterations`/`dcb_enhance`, `CameraMatrixMode`, and ICC input camera-profile pass-through (`camera_profile` / `-p`).
  - Added `latent_color::CameraProfile` & `CameraProfileRegistry` (validated neutral-preserving scene-linear AP1 3×3 calibration matrices + optional EV offset) and `.json`/`.icc`/`.icm` profile I/O (`load_camera_profile`, `decode_to_working_space_with_profile`, `render_with_camera_profile`) in `latent-render`.
  - Added `latent_render::benchmark_demosaic_and_highlights` and CLI commands `latent demosaic-bench <file>`, `latent camera-audit`, plus `--demosaic`, `--highlight`, `--camera-profile`, and `--green-matching` flags on `latent render`.
  - Live LibRaw 0.22.3 audit (`latent camera-audit`): Panasonic Lumix S9 (`Panasonic DC-S9`), OM System TG-7 (`Olympus TG-7`), and Ricoh GR Digital IV are listed; Ricoh GR IV decodes via standard native DNG tags; Panasonic Lumix S1R II (`DC-S1RM2`) and Canon PowerShot V1 (`CR3`) are not yet in LibRaw 0.22.3's camera table (pending newer LibRaw or DNG conversion).
- **Remaining (owner hardware verification):** Run `latent demosaic-bench` and visual/ColourChecker verification against real RAW samples from the 6 priority bodies once available (kept out of the repo per spec §12).

### P4-2 Looks and tone
Spec §5. Neutral/Standard/Portrait/Vivid looks, highlight/shadow controls, curves, HSL, levels,
clarity, sharpening, noise reduction.

- **Done:** `latent-edit/v2` (backward-compatible `v1` reader) implements the full P4-2 toolset
  across CPU `EditKernel`, fused Metal/wgpu WGSL compute shader (parity ≤1 8-bit level),
  Little CMS desktop export (`latent-render`, consistency ≤1 8-bit level), `latent-sync`
  capabilities, `latent-cli`, `latent-syncd`, desktop C ABI v8 + tabbed Qt `EditPanel` (Basic,
  Tone with interactive curve canvas + Levels, 8-band HSL, Detail), and iOS SwiftUI `EditorView`:
  - Built-in `Look` (`Neutral`, `Standard`, `Portrait`, `Vivid`, neutral-preserving AP1 grade matrices)
  - Scene-linear `Highlights`, `Shadows`, `Whites`, `Blacks` (guaranteed strictly monotonic, hue-preserving)
  - `Levels` (`black`, `gamma`, `white`) in perceptual log-tone space
  - `ToneCurve` (Luma + R/G/B Fritsch-Carlson monotone cubic splines baked to 256-entry LUTs)
  - 8-band `HSL` (`Red..Magenta`, raised-cosine partition of unity, Rodrigues chroma rotation, chroma-gated neutral protection)
  - Spatial filters (`crates/latent-edit/src/spatial.rs`): opponent-chroma NR, edge-preserving bilateral luma NR, midtone log-luma `Clarity`, and display-linear thresholded luminance `Sharpening`.

### P4-3 Optics
Spec §8. Lens profiles, distortion, vignetting, chromatic aberration.

- **Done:** Full-frame scene-linear optical correction stage (`crates/latent-edit/src/optics.rs`) running before crop across CPU, Metal/wgpu GPU, full-resolution export, smart previews, desktop Qt, and iOS:
  - `OpticsParams` inside `latent-edit/v2` (`Field::Optics`, backward-compatible default identity): Brown-Conrady radial distortion (`distortion`, `distortion_k2`) with automatic corner-fill zoom (`auto_scale`), single-pass Catmull-Rom bicubic fused radial distortion + Red/Cyan & Blue/Yellow transverse chromatic aberration (`ca_red`, `ca_blue`), multiplicative scene-linear radial vignetting (`vignette`, `vignette_midpoint`), and luminance-edge-gated axial purple/green defringe (`defringe_purple`, `defringe_green`).
  - `LensProfile` & `LensProfileRegistry` with focal-length zoom interpolation, EXIF auto-matching, built-in profiles (`ricoh-gr-18mm`, `panasonic-s-20-60mm`, `canon-powershot-v1`, `om-tg7-lens`), and JSON profile I/O (`load_lens_profile` / `save_lens_profile`).
  - CLI (`--lens-profile`, `--focal-mm`, `--distortion`, `--distortion-k2`, `--vignette`, `--vignette-midpoint`, `--ca-red`, `--ca-blue`, `--defringe-purple`, `--defringe-green`, `--no-auto-scale`, and `latent lens-profiles [file]`), Desktop C ABI v9 + 5th **Optics** tab in Qt `EditPanel`, and iOS `Models.swift` + **Optics** tool tab in `EditorView.swift`.

### P4-4 Presets and LUTs
Spec §8. Create/save/import/export presets; `.cube` and `.3dl` LUT import with domain and
colour-space validation, correct interpolation, intensity, and clear rejection of malformed
files.

- **Done:**
  - `crates/latent-edit/src/lut.rs`: pure-Rust `.cube` (1D & 3D, R-fastest) and Autodesk/Lustre `.3dl` (3D, B-fastest with shaper header & bit-depth normalisation) parser with strict domain, colour-space (`srgb`, `ap1-display`, `ap1-scene`), finiteness, and row-count validation; tetrahedral 3D interpolation + linear 1D interpolation; `0..100%` intensity blending; clear line-numbered rejection of malformed files.
  - `crates/latent-edit/src/preset.rs` & `crates/latent-render/src/preset_io.rs`: `EditPreset` (`latent-preset/v1`) with selective field-level merging (preserves untouched exposure, WB, optics, and crop), 5 built-in presets (`clean-daylight`, `soft-portrait`, `vivid-landscape`, `monochrome-classic`, `matte-film`), and directory-backed `PresetLibrary` supporting create, save, import, export, and delete.
  - Wired LUT application into both CPU and Metal/wgpu GPU render paths (`render_with_camera_profile_and_lut`, verified ≤1 8-bit level GPU↔CPU parity) and added CLI commands `latent preset list|create|apply|export|import|delete`, `latent lut inspect <file>`, and `--lut / --lut-intensity / --lut-space / --preset` on `latent render`.
  - Desktop: catalog schema v9 stores per-photo LUT bindings; C ABI 10 + Qt **Develop** menu applies, saves, and imports presets and binds/clears LUTs. Catalogued renders and JPEG/TIFF/recipe exports apply the bound LUT.
  - iPhone: mobile C ABI 5 lists and applies the five built-in presets onto smart-preview edits. User LUT files stay a Mac/CLI workflow because the phone has no RAW/LUT catalog.

### P4-5 Export recipes and batch
Spec §8. Output profile, bit depth, resize, sharpening, watermark, naming, metadata options,
batch queue and conflict policy.

- **Done:**
  - `crates/latent-render/src/recipe.rs`: `ExportRecipe` (`latent-export-recipe/v1`) covering output colour profile (`srgb`, `display-p3`, `adobe-rgb`, `prophoto`), container & bit depth (`Jpeg { quality }`, `Tiff8`, `Tiff16`), resize (`None`, `LongEdge`, `ShortEdge`, `FitBox`, `ScalePercent` with optional upscale guard), luminance-only Gaussian output sharpening, deterministic bitmap text watermark (position, opacity, margin, scale, drop shadow), tokenised naming template (`{orig}`, `{recipe}`, `{camera}`, `{model}`, `{seq}`, `{seq:N}`), metadata policy, and conflict policy (`fail`, `skip`, `auto-suffix`, `overwrite`, always refusing RAW overwrite); 4 built-in recipes + directory-backed `RecipeLibrary` (`list`, `resolve`, `save`, `import`, `export`, `delete`).
  - `crates/latent-app/src/exporting.rs`: `Library::export_file_with_recipe` and `Library::batch_export` queue runner returning per-item `BatchExportOutcome` (`Exported`, `SkippedConflict`, `Failed`) with atomic temp-file publish and post-processed dimensions embedded in EXIF/XMP metadata.
  - `crates/latent-cli/src/main.rs`: `latent recipe list|show|export|import|delete` and `latent batch-export <recipe> --dest <dir> [--all | <id|file> ...] [--conflict ...] [--max-edge ...] [--watermark ...] [--seq-start ...]`.
  - Desktop: Qt **Export → Export with Recipe** and **Batch Export Selected** call the same `Library` recipe runner through C ABI 10.

### P4-6 Reference comparison tooling
Spec §12. Controlled reference renders, numeric tolerances derived from measured baselines, and
a side-by-side comparison tool.

- **Done:**
  - `crates/latent-render/src/compare.rs`: full numeric image comparison (`compare_images` -> `ImageMetrics`: max/mean overall & per-channel error, RMSE, PSNR, luminance SSIM on 8×8 windows, outlier percentages >1/>2/>4 levels, and CIE76 ΔE mean/p99/max); `ComparisonTolerance` with `strict_parity()` and `from_measured_baseline(metrics, headroom)` to derive numeric tolerances directly from measured baselines; `ReferenceBaseline` (`latent-reference-baseline/v1`) JSON manifests with BLAKE3 pixel hashing and regression verification; visual output generators (`render_side_by_side`, `render_diff_heatmap`, `render_triptych`) and PNG RGB8 I/O helpers.
  - `crates/latent-cli/src/main.rs`: `latent compare <ref> <cand>` (accepting PNGs or RAWs directly, emitting `--side-by-side`, `--diff`, `--triptych`, `--json`, and enforcing `--max-diff`/`--min-psnr`/`--min-ssim`/`--max-de` with non-zero exit on failure) and `latent baseline create|verify` for controlled reference-render regression checking.
  - Desktop: Qt **Develop → Compare Before/After** and **Compare to Reference PNG** write a side-by-side PNG and show max/mean error, RMSE, PSNR, SSIM, and ΔE76.

---

## P5 — professional tools and local AI

Layers and masks, healing/clone/retouch, blend-mode groundwork, virtual copies, snapshots,
tethered capture, workspaces, plugin architecture; then local AI denoise and masking with
verified weights, licences and offline inference (spec §9). All post-0.1.

### P5-1 Virtual copies, snapshots, copy/paste — desktop done
- **Done:** Schema v9 stores virtual copies as extra `photos` rows sharing `file_path` with a distinct `copy_index`. Copies keep independent ratings, keywords, edits, and LUTs. Named snapshots persist edit documents plus LUT bindings. Copy/paste pastes adjustments while preserving the destination crop.
- Qt **Edit** menu: Copy/Paste Adjustments, Create Virtual Copy, Save/Restore Snapshot. iPhone editor can copy and paste adjustments (crop preserved) and apply built-in presets.
- **Remaining:** CLI commands for copies/snapshots; phone virtual copies (Mac catalog remains the owner of originals).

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
