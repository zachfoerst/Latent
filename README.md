# Latent

**An offline-first RAW photo catalog, viewer, and non-destructive editor for Apple Silicon macOS — with a native iPhone companion app.**

[Features](#what-is-real-in-this-build) · [Architecture](#architecture-at-a-glance) · [Getting Started](#getting-started) · [Usage](#usage) · [iPhone Companion](#iphone-companion-and-lan-sync) · [Performance](#measured-performance) · [Known Limitations](#known-limitations) · [Documentation](#documentation)

---

Latent is built against [`docs/SPEC.md`](docs/SPEC.md) with a strict set of core invariants:

- **Offline-first & private by construction.** No accounts, no cloud storage, no telemetry, and no internet access anywhere in the codebase. LAN sync pairs directly between your Mac and iPhone with Noise XX mutual authentication.
- **Originals are immutable.** Source RAW files are opened read-only and never modified, moved, or renamed — enforced by automated integration tests (including `chmod 444` originals), not just promised in prose.
- **Honest rendering & explicit provenance.** Every rendered image travels with a `RenderReport` and a typed provenance label (`EmbeddedCameraPreview` vs. `LatentRender`). Nothing is silently faked or substituted.
- **Shared Rust imaging core.** The macOS Qt desktop shell, the headless `latent` CLI, the `latent-syncd` endpoint, and the iOS SwiftUI app share the same `latent-edit/v2` parameter semantics and ACES 1.3.1 display transform.

![Latent desktop shell showing a decoded RAW image, the Adjustments dock, and the live Render Report](docs/screenshots/desktop-phase2-adjustments.png)
*Latent desktop shell (Qt Widgets over the Rust core) displaying a 44.3 MP Panasonic S1R II RAW with non-destructive adjustments and the live render provenance report.*

---

## What is real in this build

Everything below is built, tested, and exercised on both synthetic DNG fixtures and real camera files. Anything not listed here is tracked explicitly in [`docs/BACKLOG.md`](docs/BACKLOG.md).

### Core Imaging & Color Pipeline

| Capability | Status | Verification |
|---|---|---|
| RAW decode via LibRaw (AHD demosaic, black/white levels, camera matrix) | **Real** | [`decoder_pipeline.rs`](crates/latent-app/tests/decoder_pipeline.rs) verifies linear output, camera matrix applied, auto-bright off |
| Scene-linear working space (`ACEScg` / AP1, D60) | **Real** | Matrices derived from published primaries and pinned against reference constants |
| ACES 1.3.1 display transform (`RRT.a1.0.3` + `ODT.Academy.RGBmonitor_100nits_dim.a1.0.3`) | **Real** | Validated against 33 independent CTL transcription vectors and published spline knots ([ADR 0007](docs/decisions/0007-aces-display-transform.md)) |
| Color-managed output via Little CMS 2 to the panel's ICC profile | **Real** | Reads macOS display ICC via AppKit; falls back to built-in sRGB and reports it explicitly |
| Tile-based GPU rendering via `wgpu` compute shaders (`--gpu`) | **Real** | Fused EditKernel + ACES in WGSL, pooled band buffers, explicit GPU error reporting |
| Originals never modified, moved, or renamed | **Real, tested** | [`originals_untouched.rs`](crates/latent-app/tests/originals_untouched.rs) checks hashes, sizes, mtimes, permissions, directory listings, and `chmod 444` files |

### Desktop App, Catalog & Editing (macOS)

| Capability | Status | Verification |
|---|---|---|
| Add-in-place SQLite catalog with deterministic BLAKE3 IDs & checksummed migrations | **Real** | `latent import`, `latent list`, `latent integrity`, catalog unit tests |
| Provenance-labelled thumbnail grid + zoom/pan detail view | **Real** | Embedded camera previews and `latent-render` thumbnails are explicitly labelled; `PhotoView` supports cursor zoom, drag pan, fit/100% |
| Non-destructive editing: looks, exposure, WB, tone, curves, HSL, detail, optics, crop | **Real** | `latent edit`, Qt Adjustments dock (Basic / Tone / HSL / Detail / Optics), [`editing_and_export.rs`](crates/latent-app/tests/editing_and_export.rs) |
| Persistent undo/redo, reset, hold-to-compare before/after, live Kelvin estimate | **Real** | Shared `latent-edit/v2` store & revision log in `sync.sqlite` ([ADR 0006](docs/decisions/0006-one-edit-store.md)) |
| Presets, `.cube`/`.3dl` LUTs, export recipes, batch export, side-by-side compare | **Real** | Qt Develop / Export / Edit menus, C ABI 11, `latent preset` / `lut` / `recipe` / `batch-export` / `compare` |
| Virtual copies, named snapshots, copy/paste adjustments | **Real** | Catalog schema v9, Qt Edit menu; copies share the original RAW and keep independent edits |
| Culling & library management: ratings, color labels, pick/reject, keywords, search, smart collections | **Real** | Schema migrations v4–v5, Qt filter bar & shortcuts (`0`–`5`, `6`–`9`, `P`/`X`/`U`), duplicate detection, missing-file relinking |
| Metadata: EXIF/GPS/IPTC/XMP reading, XMP sidecars, export metadata policies | **Real** | `latent meta`, Qt Metadata panel, [`metadata_and_xmp.rs`](crates/latent-app/tests/metadata_and_xmp.rs) |
| Capture One–style Sessions (`Capture/`, `Selects/`, `Output/`, `Trash/`) | **Real** | `latent session`, File menu, [`sessions.rs`](crates/latent-app/tests/sessions.rs) ([ADR 0008](docs/decisions/0008-sessions.md)) |
| Full-resolution JPEG & 8/16-bit TIFF export with embedded ICC (sRGB / Display P3 / Adobe RGB / ProPhoto) | **Real** | `latent export --profile`, Export → Output Profile, ICC read-back tests |
| Unsupported / malformed file reporting & diagnostics | **Real** | `latent failures`, `latent diagnostics`, `latent capabilities --cameras` |

### iPhone Companion & Local Sync

| Capability | Status | Verification |
|---|---|---|
| Native SwiftUI iPhone app over shared Rust core (`LatentCore.xcframework`) | **Real** | Cross-compiled to `aarch64-apple-ios` & `aarch64-apple-ios-sim` ([ADR 0002](docs/decisions/0002-ios-core.md)) |
| Scene-linear ACEScg smart previews (`.lsp`, lossy log/Haar v2 default, 2048 px) | **Real** | `latent-smartpreview`; v1 still decoded; matched-profile render consistency tests ([ADR 0003](docs/decisions/0003-smart-preview-format.md)) |
| Encrypted LAN pairing (Bonjour + Noise XX + 6-digit approval code, Keychain device key) | **Real** | `latent-sync` end-to-end suite (wrong code, revocation, impostor Mac, clock skew) ([ADR 0004](docs/decisions/0004-sync-and-pairing.md)) |
| Offline editing & two-way per-field revision sync with Qt live reload & full-res export | **Real** | Durable outbox, resumable transfers, conflict preservation ([Phase 3 report](docs/PHASE3_REPORT.md), [Phase 2 report](docs/PHASE2_REPORT.md)) |

### Not Built Yet

Local AI (denoise / masking), layers/masks, Windows support, and remote sync are **not built** and are tracked as explicit items in [`docs/BACKLOG.md`](docs/BACKLOG.md).

> [!TIP]
> **The one number that proves the colour pipeline:**
> A synthetic fixture written at exactly 18% of sensor white renders — through LibRaw demosaic → linear ProPhoto → ACEScg → ACES 1.3.1 RRT/ODT → Little CMS → sRGB — to **RGB `(91, 91, 91)`**. That is the Academy's exact design point: the RRT maps scene `0.18` to ~10.4% display luminance (`4.8 / 48` nits), encoding to `1.055 × 0.104^(1/2.4) − 0.055 = 0.356 → 90.8`. Getting `91` requires every stage (demosaic, camera matrix, white point, chromatic adaptation, splines, and ICC transfer function) to be right simultaneously; it is pinned by `eighteen_percent_grey_renders_to_the_aces_srgb_anchor` in [`crates/latent-app/tests/decoder_pipeline.rs`](crates/latent-app/tests/decoder_pipeline.rs).

---

## Architecture at a Glance

```text
RAW file ─▶ latent-raw (LibRaw C++ shim)   ─▶ linear 16-bit ProPhoto RGB (D50)
         ─▶ latent-render                  ─▶ ACEScg scene-linear (AP1, D60, f32)
         ─▶ latent-edit (EditKernel)       ─▶ looks, tone, curves, HSL, optics, crop, LUT
         ─▶ latent-color / latent-gpu      ─▶ ACES 1.3.1 RRT + ODT (CPU banded or wgpu tiles)
         ─▶ Little CMS 2                   ─▶ display ICC or sRGB export profile
         ─▶ RenderResult { image, report }
```

Crate boundaries are enforced by Cargo's dependency graph (see [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md)):

- `desktop/` (Qt Widgets, C++ / Objective-C++) only talks to `latent-capi` — zero imaging logic and zero SQL live in the UI.
- `ios/` (SwiftUI) only links `latent-mobile` (`LatentCore.xcframework`) — LibRaw, Little CMS, and Qt are never linked on iOS.
- `latent-catalog` never touches `latent-raw` or `latent-render`; `latent-color` never depends on `latent-raw`.

---

## Getting Started

### Prerequisites (Apple Silicon macOS)

Developed and verified on macOS 27.2.1 (Darwin 27.2.0), Apple M6 (`Mac18,5`), 24 GB unified memory.

```sh
# Rust toolchain (>= 1.85 required; verified with 1.100.0)
brew install rust            # or: rustup toolchain install stable

# Native libraries and desktop build tools
brew install libraw little-cms2 qtbase cmake ninja

# Xcode Command Line Tools (full Xcode is required for the iOS app)
xcode-select --install
```

<details>
<summary>Verified component versions &amp; build notes</summary>

| Component | Verified Version | Linking |
|---|---|---|
| Rust / Cargo | 1.100.0 (Homebrew; rustup for iOS targets) | Static (`rlib` / `staticlib`) |
| Apple `clang` | 21.0.0 (Xcode 21) | Build tool |
| CMake / Ninja | 4.5.1 / 1.13.2 | Build tools |
| LibRaw | 0.22.3 (1,258 cameras in table) | Dynamic (`libraw.25.dylib`) |
| Little CMS 2 | 2.19 (`LCMS_VERSION` 2190) | Dynamic (`liblcms2.2.dylib`) |
| Qt 6 (`qtbase`) | 6.12.1 (Widgets, Concurrent, Gui, Core) | Dynamic (Homebrew frameworks) |
| SQLite | 3.55.0 | Static (bundled via `libsqlite3-sys`) |
| `wgpu` | 26.0.1 (Metal backend on macOS) | Static (`rlib`) |

`latent-build` discovers LibRaw and Little CMS via `pkg-config` and honors `LIBRAW_LIB_DIR` / `LCMS2_LIB_DIR` overrides for custom prefixes. Full license and linking details are audited in [`THIRD_PARTY_LICENSES.md`](THIRD_PARTY_LICENSES.md).

</details>

> [!NOTE]
> **Homebrew `libraw.pc` quirk (handled automatically):** Homebrew's `libraw.pc` advertises `-lstdc++`, which does not exist on Apple platforms. `crates/latent-build` filters it out, links `libc++` instead, and emits a build warning when doing so.

### Build

```sh
# 1. Rust workspace (core crates, `latent` CLI, `latent-syncd` daemon)
cargo build --release --workspace

# 2. macOS Desktop app (builds the Rust staticlib, then Qt via CMake + Ninja)
./desktop/build.sh
```

`./desktop/build.sh` produces `desktop/build/Latent.app`. It links the Rust core statically and links Qt, LibRaw, and Little CMS **dynamically** (see [`docs/decisions/qt.md`](docs/decisions/qt.md) for the LGPL analysis).

For building the iOS companion app (`LatentCore.xcframework` + XcodeGen), see [`ios/README.md`](ios/README.md).

### Library management

Use **Smart collections** above the grid to save a query, select a saved view, or
edit its filters and sort order. Choose **All photos** to return to the ordinary
filter bar. Deleting a collection leaves the matching photos and edits intact.

Normal import skips identical files. **Library → Import Folder Including Duplicates**
adds each distinct path once. In **Library → Review Duplicates**, select a file
and click **Set as keeper** to mark the preferred copy for that content hash.
All copies remain visible with independent edits. **Library → Relink Missing Files**
checks availability, lists missing originals and verifies the selected replacement
against the original content hash before updating the catalog.

The CLI emits one JSON value per line for collection lists, matching photos,
duplicate groups and relink results. Substitute the IDs returned by your catalog.

```sh
latent import /tmp/photos --allow-duplicates
latent duplicates
latent duplicates --keep /tmp/photos/fixture-neutral-ramp.dng
latent collections create Favorites --filter '{"min_rating":4,"exclude_rejected":true}' --sort rating-desc
latent collections list
latent collections update 1 --name Picks --filter '{"pick_flag":1}'
latent collections show 1
latent collections delete 1
latent relink --missing
latent relink <photo-id> /Volumes/Photos/renamed.dng
```

`--filter` replaces the saved filter. Omitted options retain the current settings
on update. Filter fields include `min_rating`, `color_label`, `pick_flag`,
`exclude_rejected`, `search_text` and `any_keyword` (an array of strings).
Sort choices are `capture-desc`, `capture-asc`, `name`, `import`, `camera`,
`rating-desc`, `rating-asc` and `label`.

Opening a catalog upgrades its schema to version 9. Older binaries may refuse
the upgraded catalog. Rebuild the desktop app and Rust core together for C ABI 11.

To exercise the Qt dialogs with generated DNGs and a temporary catalog on macOS,
run the following from the repository root.

```sh
cmake -S desktop -B desktop/build -G Ninja -DLATENT_DESKTOP_TESTS=ON
cmake --build desktop/build --parallel 1
ctest --test-dir desktop/build --output-on-failure
```

### Test

```sh
cargo test --release --workspace
```

The workspace test suite (**414 tests**) covers:
- Color math, ACES 1.3.1 CTL vectors/knot points, and banded vs. single-pass agreement
- SQLite schema migrations, checksum verification, culling/filtering/smart collections, and C ABI struct layouts
- End-to-end LibRaw decoding of synthetic DNG fixtures asserting byte-identical originals afterwards
- Edit commit, undo/redo, restart persistence, and independent JPEG/TIFF/ICC read-back verification
- `wgpu` GPU tile pipeline tests and Noise XX pairing/offline sync/conflict-resolution tests

See [`docs/TEST_FIXTURES.md`](docs/TEST_FIXTURES.md) for what the synthetic fixtures prove and what requires real camera files.

---

## Usage

### Desktop App

```sh
# Launch against the default catalog
open desktop/build/Latent.app

# Or point at an isolated catalog and preview directory
desktop/build/Latent.app/Contents/MacOS/Latent \
  --catalog /tmp/demo.latent \
  --assets /tmp/previews
```

**Default storage paths:**
- Catalog: `~/Library/Application Support/Latent/default.latent`
- Disposable preview cache: `~/Library/Application Support/Latent/default.previews/`
- Shared edit & sync store: `~/Library/Application Support/Latent/sync/sync.sqlite`

Override paths with `--catalog` / `--assets`, `LATENT_DATA_DIR`, or `LATENT_SYNC_STATE_DIR`.

> [!IMPORTANT]
> Keep the SQLite catalog file on a **local disk**. Original RAW files may live anywhere readable (including external drives or a NAS); they are referenced in place and never copied into the catalog.

**Desktop culling shortcuts:** `0`–`5` star ratings · `6`–`9` color labels · `P` pick · `X` reject · `U` unflag.

**Desktop develop workflow:** Develop → Apply/Save/Import Preset, Apply/Clear LUT, Compare Before/After. Export → Export with Recipe, Batch Export Selected. Edit → Copy/Paste Adjustments, Create Virtual Copy, Save/Restore Snapshot.

### Headless CLI (`latent`)

The `latent` binary exercises the exact same `latent-app` API as the desktop shell.

```sh
# Generate legally clean synthetic DNG test files (no camera data)
./target/release/latent fixtures /tmp/photos

# Import a folder in place (originals untouched; --verify decodes every file at preview quality)
./target/release/latent import /tmp/photos --verify

# Inspect decoder metadata and render a RAW through the pipeline (add --gpu for wgpu tiles)
./target/release/latent info /tmp/photos/fixture-hue-sweep.dng --decode
./target/release/latent render /tmp/photos/fixture-hue-sweep.dng -o /tmp/out.png
./target/release/latent render /tmp/photos/fixture-hue-sweep.dng -o /tmp/out-gpu.png --gpu

# Benchmark decode + render timings and memory
./target/release/latent bench /tmp/photos/fixture-hue-sweep.dng --iterations 3

# Non-destructive edits (shared edit store; temperature is a relative mired offset)
./target/release/latent edit <id|file> set --exposure 0.75 --temperature 25 --crop 0.1,0.1,0.8,0.8
./target/release/latent edit <id|file> show|history|undo|redo|reset

# Full-resolution export with embedded sRGB profile (format inferred from flags or extension)
./target/release/latent export <id|file> -o out.jpg --quality 90
./target/release/latent export <id|file> -o out-p3.jpg --profile display-p3
./target/release/latent export <id|file> -o out.tif --tiff-bits 16 --profile adobe-rgb

# Preferences, cache, and catalog diagnostics
./target/release/latent prefs --memory-budget 2048 --disk-cache-limit 4096 --background-concurrency 2 --thumb-edge 320
./target/release/latent cache stats|clear
./target/release/latent list
./target/release/latent failures
./target/release/latent integrity
./target/release/latent diagnostics
./target/release/latent capabilities --cameras
```

---

## iPhone Companion and LAN Sync

Latent pairs your Mac and iPhone over the local network with zero cloud involvement. The Mac owns the originals and generates scene-linear ACEScg smart previews (`.lsp`, 2048 px default, lossy log/Haar v2 targeting ~1–3 MB for 44 MP RAWs; near-lossless v1 still decoded); the iPhone edits offline and syncs revisions back over an authenticated Noise XX channel.

```sh
# 1. Share one photo or the whole catalog and start the LAN endpoint
./target/release/latent-syncd share <photo>     # or: share-all
./target/release/latent-syncd serve

# 2. In a second terminal, approve the request ID and 6-digit code displayed on the iPhone
./target/release/latent-syncd approve <request-id> <6-digit-code>
```

When the iPhone sends a new revision, the Mac Qt app refreshes the active photo automatically, displays the originating device and revision in the Adjustments dock, and uses the synced parameters for full-resolution RAW exports.

For custom libraries, pass the same catalog path to both Qt and `latent-syncd` (and set `LATENT_SYNC_STATE_DIR` if overriding the sync directory). See [`ios/README.md`](ios/README.md) for XcodeGen setup, iOS Simulator steps, and physical iPhone signing instructions.

---

## Measured Performance

All numbers below are real measurements on an **Apple M6 (`Mac18,5`), 12 cores, 24 GB unified memory, macOS 27.2.1** (`cargo build --release`, `-O3`, thin LTO).

The GPU figures predate the colour corrections and have not been remeasured.

### Interactive editing in the desktop app

44.3 MP synthetic DNG (8152×5432), measured with an offscreen Qt window before and after the
colour stage moved to all cores and the app began holding the decoded photo in memory:

| Action | Before | After |
|---|---:|---:|
| Select a photo: first render on screen | 4.4 s | 0.27 s (half-resolution preview) |
| Select a photo: full resolution on screen | 4.4 s | 1.5 s |
| Picture updates during a 4 s slider drag | 0 | 26 |
| Release the slider: full resolution on screen | 4.3 s | 1.0 s |

The decoded photo counts against the render memory budget (Settings → Preferences). At most
two decodes are held, about 660 MB for a photo of this size.

The table below predates this change; its CPU row is the older single-core colour stage.

### ACES 1.3.1 Pipeline — Real 44.3 MP Panasonic S1R II `.RW2` (8152×5432)

| Backend | `tone + lcms` | Total Render | Peak RSS | Clipped Samples |
|---|---:|---:|---:|---:|
| **CPU** (default, banded 16-bit lcms2) | 4.2 s | 4.95 s | 1.66 GiB | **0** (0.0000%) |
| **GPU** (`--gpu`, `wgpu` 2M-px tiles) | 4.5 s | 5.23 s | 2.78 GiB | **0** (0.0000%) |

- **Why ACES costs more per pixel than Phase 1:** Replacing the simple Phase 1 shoulder (`0.33 s` tone+lcms, `0.015%` clipped samples) with the full Academy ACES 1.3.1 RRT/ODT splines eliminated highlight/gamut clipping on real photos at a higher per-pixel math cost.
- **Why GPU is not faster than CPU yet:** The `wgpu` tile infrastructure is complete and functional, but `EditKernel` still runs on the CPU, and tile dispatch plus CPU↔GPU buffer copies currently outweigh the compute speedup. Moving `EditKernel` to WGSL and optimizing tile transfers is the primary next performance step.

### Synthetic Fixtures & Little CMS Banding History

Smaller synthetic DNGs (shell-side wall clock including catalog lookup):

| Fixture | Resolution | Render Time |
|---|---|---:|
| `fixture-mid-grey.dng` | 128×96 (0.01 MP) | 4.1 ms |
| `fixture-colour-patches.dng` | 384×256 (0.1 MP) | 15.2 ms |
| `fixture-hue-sweep.dng` | 800×532 (0.4 MP) | 47 ms |

<details>
<summary>Banding optimization note (Phase 1 neutral shoulder on 48 MP synthetic DNG)</summary>

The initial float32 full-frame Little CMS pass measured **3.65 s total / 2.30 GiB peak RSS** on an 8000×6000 (48 MP, 92 MB) synthetic DNG — with **3.07 s in Little CMS alone** because lcms2's float path is unoptimized. Processing display-referred values in 256-row 16-bit bands into lcms2's fast integer path dropped that same workload to **0.95 s mean / 1.64 GiB peak RSS** while staying within one 8-bit level of single-pass float (pinned by `banding_produces_the_same_image_as_a_single_pass_would`). Scene-linear values are never quantized.

</details>

---

## Known Limitations

1. **GPU rendering fuses EditKernel + ACES but decode still allocates a full-frame buffer.** `--gpu` runs WB/exposure/contrast/saturation and the ACES RRT/ODT in one WGSL pass with pooled band buffers; further wins (persistent device, decode banding) remain optional.
2. **Render intent has no visible effect on matrix/TRC profiles.** Little CMS resolves relative colorimetric, perceptual, and absolute colorimetric identically for matrix/shaper profiles; `RenderReport` states this explicitly rather than implying a change took effect.
3. **Import validates headers only by default.** Files truncated after their IFD are catalogued and fail on first render unless imported with `--verify` (or via the desktop Import dialog).
4. **Local adjustments are not built.** Looks, curves, HSL, optics, presets, LUTs, and export recipes are in this build. Layers, masks, healing, and local AI remain on the backlog (`P5`).
5. **Mobile & sync gaps for 0.1.** Physical iPhone + 16 GB Mac acceptance testing (`P3-4`) remains open. Lossy smart previews (`P3-7`, default `log2q-haar-deflate/v1`), Qt Phone Sync (`P3-5`), Keychain (`P3-9`), iOS GPU EditKernel (`P3-8`), and background sync / multi-Mac registry (`P3-11`) are done; re-measure real RW2 sizes if the 1–3 MB band needs a second pass.
6. **Synthetic fixtures do not prove camera model coverage.** They validate the decode and color pipeline, not proprietary maker notes or compressed sensor layouts. Run `latent capabilities --cameras` to inspect what the linked LibRaw build supports, and test with real camera RAWs.

---

## Repository Layout

```text
Cargo.toml                  Workspace root; all third-party dependency versions pinned (`=`)
THIRD_PARTY_LICENSES.md     Audited inventory of every native library and Rust crate + linking model
crates/
  latent-build/             Build-time pkg-config helper for LibRaw & Little CMS (never linked)
  latent-core/              Value types, image buffers, BLAKE3 hashing, deterministic IDs
  latent-color/             Working-space matrices, ACES 1.3.1 RRT/ODT, Little CMS C shim
  latent-raw/               LibRaw C++ shim + safe Rust wrapper (the only C++ crate boundary)
  latent-meta/              EXIF/GPS/IPTC/XMP parsing, XMP sidecars & export metadata payloads
  latent-edit/              Shared `latent-edit/v2` parameter model & portable CPU EditKernel
  latent-gpu/               `wgpu` compute shaders & tile-based GPU pipeline for ACES transform
  latent-render/            Full RAW-to-display pipeline, CPU/GPU dispatch, render reports, timings
  latent-catalog/           SQLite schema, checksummed migrations (v1–v9), culling, collections, LUTs, virtual copies, snapshots
  latent-app/               Shared application API (import, catalog, render, edit, export, prefs)
  latent-capi/              Narrow versioned C ABI over `latent-app` for the Qt shell
  latent-cli/               `latent` headless driver, exporter, diagnostics, and benchmark CLI
  latent-smartpreview/      `.lsp` scene-linear ACEScg proxy (lossy log/Haar v2 default; v1 decoded)
  latent-sync/              Noise XX encrypted LAN transport, pairing, outbox & per-field merge
  latent-syncd/             Mac sync endpoint daemon + CLI (`share`, `serve`, `approve`, `devices`)
  latent-mobile/            iOS C ABI staticlib packaged into `LatentCore.xcframework`
  latent-dng-fixture/       Generator for synthetic, legally clean DNG 1.4 test fixtures
desktop/                    macOS Qt Widgets shell (C++ / Objective-C++), CMake + Ninja build
ios/                        Native SwiftUI iPhone companion app, XcodeGen spec & build script
docs/
  SPEC.md                   Verbatim product specification
  ARCHITECTURE.md           Crate dependency rules, data flow, provenance & durability invariants
  BACKLOG.md                Authoritative tracker of completed items and remaining roadmap work
  PHASE1_REPORT.md          Foundation milestone report + real-camera validation
  PHASE2_REPORT.md          Desktop editing, shared edit store, and ACES 1.3.1 report
  PHASE3_REPORT.md          iOS companion, smart previews, and LAN sync milestone report
  TEST_FIXTURES.md          What synthetic DNG fixtures prove, their license, and their limits
  decisions/                Architecture Decision Records (0001–0008 + qt.md)
  screenshots/              Captures of the running desktop application
tools/
  inspect_png.py            Stdlib-only PNG inspector used to verify rendered output
```

---

## Documentation

| Document | Purpose |
|---|---|
| [`docs/SPEC.md`](docs/SPEC.md) | Verbatim product specification and milestone plan |
| [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) | Crate dependency graph, data flow, provenance rules, and threading model |
| [`docs/BACKLOG.md`](docs/BACKLOG.md) | Explicit status of completed items and remaining P2–P7 roadmap items |
| [`docs/PHASE1_REPORT.md`](docs/PHASE1_REPORT.md) | Phase 1 (Foundation) verification and real-camera validation |
| [`docs/PHASE2_REPORT.md`](docs/PHASE2_REPORT.md) | Phase 2 (Desktop editing, shared store, export, ACES 1.3.1) report |
| [`docs/PHASE3_REPORT.md`](docs/PHASE3_REPORT.md) | Phase 3 (iOS app, `.lsp` smart previews, Noise XX LAN sync) report |
| [`docs/PHASE4_REPORT.md`](docs/PHASE4_REPORT.md) | Phase 4 (quality, develop tools, presets/LUTs, export recipes, compare) report |
| [`ios/README.md`](ios/README.md) | iOS build, simulator launch, LAN pairing, and physical-device signing guide |
| [`docs/TEST_FIXTURES.md`](docs/TEST_FIXTURES.md) | Synthetic DNG generator design, licensing, and coverage boundaries |
| [`THIRD_PARTY_LICENSES.md`](THIRD_PARTY_LICENSES.md) | Complete dependency license and dynamic/static linking audit |

<details>
<summary>Architecture Decision Records (<code>docs/decisions/</code>)</summary>

- [`0001-working-space-and-display-transform.md`](docs/decisions/0001-working-space-and-display-transform.md) — ACEScg working space, LibRaw hand-off, and Phase 1 display transform
- [`0002-ios-core.md`](docs/decisions/0002-ios-core.md) — Rust core on iOS (rustup targets, C ABI vs. UniFFI, no LibRaw/LCMS on device)
- [`0003-smart-preview-format.md`](docs/decisions/0003-smart-preview-format.md) — `.lsp` scene-linear smart preview (lossy v2 default; near-lossless v1)
- [`0004-sync-and-pairing.md`](docs/decisions/0004-sync-and-pairing.md) — LAN pairing, Noise XX encryption, and per-field revision sync
- [`0005-edit-params-v1.md`](docs/decisions/0005-edit-params-v1.md) — Shared `latent-edit/v1` parameter model
- [`0006-one-edit-store.md`](docs/decisions/0006-one-edit-store.md) — Unified edit store for Qt, CLI, and `latent-syncd`
- [`0007-aces-display-transform.md`](docs/decisions/0007-aces-display-transform.md) — ACES 1.3.1 RRT/ODT display transform port and validation
- [`0008-sessions.md`](docs/decisions/0008-sessions.md) — Capture One–style Sessions and sync protocol v2
- [`qt.md`](docs/decisions/qt.md) — Qt / Rust desktop shell spike and LGPL dynamic-linking analysis

</details>

---

## Next Actionable Tasks

Tracked in [`docs/BACKLOG.md`](docs/BACKLOG.md):

1. **Physical hardware acceptance (`P3-4`)** — Complete the 7-step acceptance walkthrough on a physical iPhone + 16 GB Mac (Mac half: `scripts/p3-4-mac-half.sh`; checklist: `docs/P3-4_CHECKLIST.md`).
2. **Quality & workflow (`P4`)** — Demosaic benchmarking, calibrated camera profiles, Neutral/Standard/Portrait/Vivid looks, highlights/shadows, curves, HSL, and LUT/preset support.
3. **Optional P3-7 size pass** — Re-measure real 44 MP RW2 shares against the 1–3 MB band if needed.
