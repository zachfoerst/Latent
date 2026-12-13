# Latent — phase 2 (non-destructive editing on the Foundation milestone)

An offline-first RAW photo catalog, viewer and non-destructive editor for Apple Silicon
macOS, built against `docs/SPEC.md` (a verbatim copy of the owner's product specification).
Phase 1 implemented **section 13, step 1** (import/view foundation, `docs/PHASE1_REPORT.md`);
phase 2 implements **section 13, step 2** (editing, undo/redo, export — `docs/PHASE2_REPORT.md`).
Everything else is written up as explicit backlog items in `docs/BACKLOG.md` and is *not* built.

There is no account, no cloud, no network access and no telemetry anywhere in this code.
Originals are opened read-only and are never modified, moved or renamed; that is asserted by
tests, not promised in prose.

---

## What is real in this build

| Capability | Status | How it is verified |
|---|---|---|
| Import real RAW files (add in place) into a SQLite catalog | **Real** | `latent import`; `tests/originals_untouched.rs` |
| Stable photo IDs, file refs, basic EXIF, content hash | **Real** | `latent list`, `latent info`; catalog unit tests |
| Thumbnail grid | **Real**, with a caveat | Grid tiles use the camera's *embedded preview* when the file has one, labelled as such; files without one show an honest placeholder tile. See "Known limitations". |
| Selected image with zoom and pan | **Real** | `PhotoView`: wheel zoom about the cursor, drag pan, double-click fit/100% |
| RAW decode via LibRaw: real demosaic, black/white levels, camera matrix | **Real** | `tests/decoder_pipeline.rs` asserts the decoder reports linear output, camera matrix applied, auto-bright off |
| Scene-linear working space (ACEScg / AP1, D60) | **Real** | Matrices derived from published primaries and checked against published constants; `tests/` |
| Colour-managed output through Little CMS to the display profile | **Real** | Reads the panel's ICC profile from macOS; falls back to sRGB and *says so* |
| Unsupported / malformed files reported clearly | **Real** | `tests/decoder_pipeline.rs`, `tests/originals_untouched.rs` |
| Originals never modified | **Real, tested** | Hashes, sizes, mtimes, permissions and the *containing directory listing* compared before/after; also tested against a `chmod 444` original |
| Non-destructive edits: exposure, white balance, contrast, saturation, crop | **Real** | `latent edit`; Adjustments dock; `latent-app/tests/editing_and_export.rs` |
| Reset, undo/redo, before/after, edits persisted with a processing version | **Real** | Shared `latent-edit/v1` state, revision log and persisted desktop cursor in `sync.sqlite` |
| Full-resolution JPEG / TIFF export with an embedded sRGB profile | **Real** | `latent export`; ICC read-back tests plus an independent parser check against real-camera exports |
| Real Latent-render thumbnails for files with no embedded preview | **Real** | Preference `render_thumbnails_on_import`; stored as `previews.kind='latent-render'` and labelled as such in the grid |
| Paired iPhone edits in Qt and full-resolution exports | **Real** | The Mac app reloads the selected photo when the sync endpoint receives a new revision. See [edit-store ownership](docs/decisions/0006-one-edit-store.md). |
| AI, export profiles beyond sRGB | **Not built** | `docs/BACKLOG.md` |

### The one number that proves the colour pipeline

A fixture written at exactly 18% of the sensor white level renders, through LibRaw demosaic →
linear ProPhoto → ACEScg → the Academy's RRT/ODT display transform → Little CMS → sRGB, to
**RGB (91, 91, 91)**. That is the ACES design point: the RRT maps scene 0.18 to ~10.4% display
luminance (4.8 of the cinema's 48 nits), which encodes to `1.055·0.104^(1/2.4) − 0.055 = 0.356
→ 90.8`. (Phase 1's colorimetric transform rendered the textbook 118 here; the darker mid
grey is the Academy curve's deliberate design point, see [decision 0007](docs/decisions/0007-aces-display-transform.md).)
It is asserted by `eighteen_percent_grey_renders_to_the_aces_srgb_anchor` in
`crates/latent-app/tests/decoder_pipeline.rs`. Getting it requires every stage to be correct at
once; a wrong white point or a stray gamma curve shows up as a different number.

---

## Prerequisites (Apple Silicon macOS)

Verified on macOS 27.2.1 (Darwin 27.2.0), Apple M6 (Mac18,5), 24 GB RAM.

```sh
# Rust toolchain (Homebrew or rustup; the code needs >= 1.85, verified with 1.100.0)
brew install rust            # or: rustup toolchain install stable

# Native libraries and build tools
brew install libraw little-cms2 qtbase cmake ninja

# Xcode command line tools (clang); the full Xcode is used here for the macOS SDK
xcode-select --install
```

Versions this build was developed and measured against:

| Component | Version |
|---|---|
| Rust / cargo | 1.100.0 (Homebrew) |
| clang (Apple) | 21.0.0 (Xcode 21) |
| CMake / Ninja | 4.5.1 / 1.13.2 |
| LibRaw | 0.22.3 (1258 cameras in its table) |
| Little CMS 2 | 2.19 as linked (`LCMS_VERSION` 2190) |
| Qt | 6.12.1 (qtbase only: Widgets, Concurrent, Gui, Core) |
| SQLite | 3.55.0 (bundled, compiled from source by `libsqlite3-sys`) |

No other system packages are required. `latent-build` locates LibRaw and Little CMS through
`pkg-config`, with `LIBRAW_LIB_DIR` / `LCMS2_LIB_DIR` overrides if you install them elsewhere.

> **Homebrew quirk, handled:** Homebrew's `libraw.pc` advertises `-lstdc++`, which does not
> exist on Apple platforms. `crates/latent-build` filters it and links `libc++` instead, and
> prints a build warning when it does. If you see a link error mentioning `stdc++`, that
> filter has stopped working.

---

## Build

```sh
# Rust core + CLI (release)
cargo build --release --workspace

# Desktop shell (Qt). Builds the Rust staticlib first, then CMake + Ninja.
./desktop/build.sh
```

The shell is produced as `desktop/build/Latent.app`. It links Qt, LibRaw and Little CMS
**dynamically** (see `docs/decisions/qt.md` for why that matters for licensing) and the Rust
core statically.

## Run

```sh
# Headless: generate synthetic DNG test files (Latent's own work; no camera data)
./target/release/latent fixtures /tmp/photos

# Import a folder in place (add-in-place only; originals untouched)
./target/release/latent import /tmp/photos --verify

# Inspect what the decoder reports about a file, and decode it
./target/release/latent info /tmp/photos/fixture-hue-sweep.dng --decode

# Render through the real pipeline to a PNG
./target/release/latent render /tmp/photos/fixture-hue-sweep.dng -o /tmp/out.png

# Benchmark one RAW: per-stage timings and resident memory
./target/release/latent bench /tmp/photos/fixture-hue-sweep.dng --iterations 3

# Edits use the shared edit store. Temperature is a relative mired offset.
./target/release/latent edit <id|file> set --exposure 0.75 --temperature 25 --crop 0.1,0.1,0.8,0.8
./target/release/latent edit <id|file> show|history|undo|redo|reset

# Full-resolution export with the embedded sRGB profile (container from flags or extension)
./target/release/latent export <id|file> -o out.jpg --quality 90
./target/release/latent export <id|file> -o out.tif --tiff-bits 16

# Preferences and the disposable preview cache
./target/release/latent prefs --memory-budget 2048 --thumb-edge 320
./target/release/latent cache stats|clear

# Catalog inspection
./target/release/latent list
./target/release/latent failures
./target/release/latent integrity
./target/release/latent diagnostics
./target/release/latent capabilities --cameras

# Desktop app
open desktop/build/Latent.app
# or, pointed at a specific catalog:
desktop/build/Latent.app/Contents/MacOS/Latent --catalog /tmp/demo.latent --assets /tmp/previews
```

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

Opening a catalog upgrades its schema to version 6. Older binaries may refuse
the upgraded catalog. Rebuild the desktop app and Rust core together for C ABI 4.

To exercise the Qt dialogs with generated DNGs and a temporary catalog on macOS,
run the following from the repository root.

```sh
cmake -S desktop -B desktop/build -G Ninja -DLATENT_DESKTOP_TESTS=ON
cmake --build desktop/build --parallel 1
ctest --test-dir desktop/build --output-on-failure
```

### Catalog location and sync

Default catalog location: `~/Library/Application Support/Latent/default.latent`, with previews
in `default.previews/` and edit state in `sync/sync.sqlite`. Override with `--catalog` / `--assets`, or `LATENT_DATA_DIR`.

Run `target/release/latent-syncd share <photo>` and `target/release/latent-syncd serve` for a paired iPhone. For a custom library, give Qt and the daemon the same catalog path in its own directory. Set `LATENT_SYNC_STATE_DIR` in both environments when using a custom sync state directory. The Adjustments dock shows the incoming revision and device, and the Export menu uses that state on the original RAW. [Pairing instructions](ios/README.md) · [Desktop verification](docs/PHASE2_REPORT.md)


The catalog file must live on a **local disk**. Originals may live anywhere Latent can read,
including a NAS; they are referenced, never copied into the catalog.

## Test

```sh
cargo test --release --workspace
```

The release workspace suite includes unit tests for the colour transforms, catalog migrations and
FFI struct layouts; integration tests that decode real (synthetic) DNG files through LibRaw and
assert the originals are byte-identical afterwards; edit/export tests that commit, undo, redo,
reopen and decode exported pixels back with an independent decoder. See `docs/TEST_FIXTURES.md`
for what the fixtures are and are not.

---

## Measured performance on this Mac

Machine: Apple M6 (Mac18,5), 12 cores, 24 GB unified memory, macOS 27.2.1. Release build
(`cargo build --release`, `-O3`, thin LTO). Input: a synthetic uncompressed DNG, 8000×6000
(48.0 MP, GRBG Bayer, 14-bit levels in a 16-bit container, 92 MB on disk) — comparable in
pixel count to the Panasonic S1R II benchmark target in spec section 6.

```
$ /usr/bin/time -l latent bench <48 MP DNG> --iterations 3
run 1: wall   980.7ms | identify 154µs | libraw decode+demosaic 401.2ms | to-working-space 37.3ms | tone+lcms 477.2ms | total 916.0ms
run 2: wall   936.5ms | identify  63µs | libraw decode+demosaic 381.3ms | to-working-space 22.0ms | tone+lcms 472.8ms | total 876.2ms
run 3: wall   934.9ms | identify  63µs | libraw decode+demosaic 379.3ms | to-working-space 23.7ms | tone+lcms 471.5ms | total 874.5ms
mean 950.7ms | best 934.9ms | worst 980.7ms over 3 run(s)
maximum resident set size: 1758773248 bytes  (1.64 GiB)
peak memory footprint:     1756137152 bytes  (1.63 GiB)
```

Smaller images, same pipeline (shell-side wall clock, includes catalog lookup):

| Image | Pixels | Render |
|---|---|---|
| `fixture-mid-grey.dng` | 128×96 (0.01 MP) | 4.1 ms |
| `fixture-colour-patches.dng` | 384×256 (0.1 MP) | 15.2 ms |
| `fixture-hue-sweep.dng` | 800×532 (0.4 MP) | 47 ms |

### What the 48 MP numbers mean, and one change they drove

The first implementation ran the Little CMS transform on 32-bit float over the whole image.
That measured **3.65 s total with 2.30 GiB peak RSS**, of which **3.07 s was Little CMS alone** —
lcms2's float path is not its optimised one, and the float intermediate is the ~576 MB buffer
spec section 6 warns about by name.

The display path now processes the image in 256-row bands, quantising *display-referred* values
to 16 bits and letting Little CMS run its optimised integer path straight into the 8-bit output.
Result: **0.95 s and 1.64 GiB**, with the tone curve and the profile transform provably producing
the same pixels as the single-pass float version (asserted to within one 8-bit level by
`banding_produces_the_same_image_as_a_single_pass_would`). Scene-linear data is never quantised;
only the display-referred values are, at ~1.5e-5 relative precision against an 8-bit output.

Remaining cost at 48 MP: LibRaw's AHD demosaic (~380-400 ms) is now the dominant stage. That is
expected and is the first target for the tile/GPU work in the backlog.

---

## Known limitations (honest list)

1. **Grid thumbnails are labelled by what they are.** A tile is either the camera's embedded
   preview or a real Latent render, and every tile carries the core's own provenance string
   saying which; the detail view always shows a real decode. Files with no embedded preview get
   a Latent-render thumbnail at import when `render_thumbnails_on_import` is on (the default),
   and an honest text placeholder tile when it is off or the render fails.
2. **No gamut mapping.** Out-of-gamut colours are clipped per channel after the tone curve.
   Saturated fixture primaries clip visibly (the render report counts them). A real gamut
   mapping is part of the ACES RRT/ODT work (P2-4).
3. **Render intent has no visible effect yet.** With matrix/TRC ("shaper") profiles on both
   sides — which is all phase 1 has — Little CMS resolves relative colorimetric, perceptual and
   absolute colorimetric to the same matrix. The render report *says this* rather than implying
   a choice took effect. It becomes meaningful with display profiles carrying AToB/BToA tags.
4. **Import validates headers by default.** A file truncated after its IFD is catalogued and
   fails on first render. `--verify` (and the app's Import dialog) decodes every file at preview
   quality during import and reports undecodable files in the import report and log.
5. **Rendering still requires a full-frame decode.** The optional `--gpu` path runs ACES
   in tiles and requires a working GPU adapter. CPU rendering remains the default.
6. **Display profile is read once, for the main screen.** Moving the window to another monitor
   does not re-read that monitor's profile (P2-6).
7. **Edits adjust, they do not yet grade.** The phase-2 controls are parameter adjustments on
   the phase-1 display transform; there are no looks, curves or HSL (P4-2), and export offers
   sRGB only. AI and Windows support remain on the backlog.
8. **Synthetic fixtures cannot validate camera coverage.** They exercise the decode path; they
   say nothing about whether a Lumix S9 or a Ricoh GR IV decodes correctly. That needs the
   owner's own files (spec section 12). `latent capabilities --cameras` prints what the linked
   LibRaw build claims to know.

---

## Repository layout

```
Cargo.toml                  workspace; all dependency versions pinned here
crates/
  latent-build/             build-time helper: locates LibRaw / Little CMS (never linked)
  latent-core/              value types, image buffers, BLAKE3 hashing, deterministic IDs
  latent-color/             matrices, chromatic adaptation, tone curve, Little CMS wrapper
  latent-raw/               C++ shim over LibRaw + safe Rust wrapper (the only C++ boundary)
  latent-render/            the pipeline: file -> working space -> display image
  latent-catalog/           SQLite schema, checksummed migrations, transactional writes
  latent-app/               the shared application API (import, list, render, availability)
  latent-capi/              narrow versioned C ABI over latent-app, for the Qt shell
  latent-cli/               the `latent` binary: import, render, bench, diagnostics
  latent-dng-fixture/       generator for synthetic, legally clean DNG test files
desktop/                    Qt Widgets shell (C++ / Objective-C++), CMake build
docs/
  SPEC.md                   verbatim copy of the product specification
  BACKLOG.md                everything not built, as explicit items, with done-items marked
  PHASE1_REPORT.md          foundation milestone report + real-camera validation addendum
  PHASE2_REPORT.md          editing milestone report: what shipped, how it was verified
  TEST_FIXTURES.md          what the synthetic DNGs are, their licence, their limits
  ARCHITECTURE.md           crate boundaries and the data flow between them
  decisions/qt.md           the Qt/Rust spike result and the LGPL analysis
  decisions/0001-*.md       working space, display transform, exposure normalisation
  screenshots/              captures of the running app
tools/inspect_png.py        stdlib-only PNG reader used to check rendered output
THIRD_PARTY_LICENSES.md     every third-party component, its licence and how it is linked
```

## Next actionable tasks

See `docs/BACKLOG.md`. The first three, in order:

1. **P2-4** Real gamut mapping and a proper display transform (ACES RRT/ODT or documented
   equivalent) — the item that makes the look photographic instead of honest-but-simple.
2. **P2-5** Tile-based, GPU-accelerated rendering with bounded caches and an enforced memory
   budget (the preference for it already persists).
3. **P2-3 remainder** Output profiles beyond sRGB for export (Adobe RGB, Display P3, ProPhoto).
