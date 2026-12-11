# Phase 1 (Foundation) — completion report

Date: 2026-12-11. Branch: `zachfoerst/latent-foundation` (commits `bedaab8`, `5269254`).
Not pushed, no PR, nothing posted — per instruction.

Machine: Apple M6 (Mac18,5), 12 cores, 24 GB unified memory, macOS 27.2.1 (Darwin 27.2.0).
Toolchain: Rust 1.100.0 (Homebrew), Apple clang 21.0.0, CMake 4.5.1, Ninja 1.13.2.
Native: LibRaw 0.22.3 (1258 cameras in its table), Little CMS 2.19, Qt 6.12.1 (qtbase),
SQLite 3.55.0 (bundled).

---

## 1. What runs, exactly

```sh
# Prerequisites (one-time)
brew install rust libraw little-cms2 qtbase cmake ninja

# Rust core + CLI
cargo build --release --workspace

# Qt desktop shell (builds the Rust staticlib first)
./desktop/build.sh

# Tests (176)
cargo test --release --workspace

# Headless end-to-end
./target/release/latent fixtures /tmp/photos          # synthetic DNGs (Latent's own work)
./target/release/latent import /tmp/photos --verify   # add in place; originals read-only
./target/release/latent info /tmp/photos/fixture-hue-sweep.dng --decode
./target/release/latent render /tmp/photos/fixture-hue-sweep.dng -o /tmp/out.png
./target/release/latent bench /tmp/photos/x.dng --iterations 3
./target/release/latent list | failures | integrity | diagnostics | capabilities --cameras

# Desktop app
open desktop/build/Latent.app
desktop/build/Latent.app/Contents/MacOS/Latent --catalog <path.latent> --assets <dir>
```

The app opens a catalog, shows a thumbnail grid, and on selection decodes the original through
LibRaw → ACEScg → Little CMS on a background thread, painting it with wheel-zoom and drag-pan.
A provenance banner is drawn over every image and the full render report is shown in a dock.

## 2. Test results (pasted)

```
$ cargo test --release --workspace
running 18 tests   test result: ok. 18 passed; 0 failed   (latent-app lib)
running 18 tests   test result: ok. 18 passed; 0 failed   (decoder_pipeline integration)
running  4 tests   test result: ok.  4 passed; 0 failed   (originals_untouched integration)
running 11 tests   test result: ok. 11 passed; 0 failed   (latent-catalog)
running 22 tests   test result: ok. 22 passed; 0 failed   (latent-capi)
running 53 tests   test result: ok. 53 passed; 0 failed   (latent-color)
running  9 tests   test result: ok.  9 passed; 0 failed   (latent-core)
running 15 tests   test result: ok. 15 passed; 0 failed   (latent-dng-fixture)
running 20 tests   test result: ok. 20 passed; 0 failed   (latent-raw)
running  6 tests   test result: ok.  6 passed; 0 failed   (latent-render)
                    176 passed, 0 failed, 0 ignored
$ cargo clippy --workspace --all-targets     # 0 errors, 43 style warnings
```

Key assertions, all passing:

- `eighteen_percent_grey_renders_to_srgb_118` — an 18%-grey fixture renders to RGB (118,118,118),
  the textbook sRGB encoding of 0.18 scene grey. Validates the whole chain at once.
- `prophoto_output_converted_by_latent_matches_the_decoders_own_xyz_output` — Latent's
  ProPhoto→XYZ(D50) matrix agrees with LibRaw's own XYZ output to within 16-bit quantisation.
- `import_render_and_preview_leave_the_original_byte_identical`,
  `import_succeeds_on_a_read_only_original`,
  `a_failed_import_still_leaves_the_original_untouched` — hash, size, mtime, permissions and the
  containing directory listing compared before/after.
- `the_neutral_ramp_decodes_linearly_in_sensor_code_value`,
  `saturated_primary_patches_render_as_the_correct_primaries`,
  `all_four_bayer_layouts_decode_to_the_same_image`,
  `the_working_space_preserves_out_of_range_values` (measured `[-0.0913, 1.1373]`).
- `an_edited_shipped_migration_is_detected_rather_than_silently_accepted`.
- `sixteen_bit_input_uses_native_byte_order_and_agrees_with_the_float_path` — this test caught a
  byte-order bug during development that would otherwise have rendered 18% grey as ~30%.

## 3. Measured performance (this Mac)

48 MP synthetic uncompressed DNG (8000×6000, GRBG, 92 MB), release build, `/usr/bin/time -l`:

```
mean 950.7ms | best 934.9ms | worst 980.7ms over 3 runs
  libraw decode+demosaic (AHD) ~380-400ms | to-working-space ~22-37ms | tone+lcms ~472-477ms
maximum resident set size 1758773248 bytes (1.64 GiB); peak memory footprint 1.63 GiB
```

Before the banded 16-bit display path the same render measured 3.65 s and 2.30 GiB, of which
3.07 s was Little CMS's float path. The change is asserted pixel-equivalent to within one 8-bit
level. Small images: 0.01 MP in 4 ms, 0.1 MP in 15 ms, 0.4 MP in 47 ms.

## 4. Real vs not yet done

**Real:** add-in-place import into SQLite with stable IDs/hashes/EXIF; thumbnail grid; zoom+pan
detail view; LibRaw demosaic with black/white levels and camera matrix; linear ProPhoto hand-off;
ACEScg working space; documented neutral display transform; Little CMS transform against the
panel's real ICC profile (read from macOS via AppKit); clear unsupported/malformed reporting;
non-destructive originals; checksummed append-only migrations; versioned C ABI; Qt Widgets shell;
headless CLI with benchmarking.

**Not done (backlog, `docs/BACKLOG.md`):** editing/undo/persistence, JPEG/TIFF export, gamut
mapping and ACES RRT/ODT, GPU/tiled rendering, real-render grid thumbnails, per-monitor profiles,
import modes beyond add-in-place, culling, metadata depth, backups, mobile/sync/AI/Windows.

**Deliberate, documented simplifications:** grid tiles use the camera's embedded preview when
present and are labelled as not-a-render (fixtures have none, so they show honest placeholder
tiles); render intent has no visible effect with matrix/TRC profiles and the report says so;
import validates headers by default and `--verify` adds a decode check.

## 5. Screenshot

`docs/screenshots/desktop-hue-sweep-render.png` — the running app decoding
`01-hue-sweep.dng` through the real pipeline, with the green provenance banner
("Latent render — LibRaw demosaic + LCMS display transform · 124%"), the placeholder grid tiles,
the render report panel and the status bar showing the real display ICC profile
(sRGB IEC61966-2.1). `docs/screenshots/desktop-checkerboard-render.png` shows a second render.

## 6. Licence notes

Full inventory in `THIRD_PARTY_LICENSES.md`. Headlines:

- **Qt 6.12.1** is linked **dynamically** and confined to `desktop/`; the Rust core contains no
  Qt symbols. That configuration is compatible with Qt's LGPL v3 for local builds; distribution
  packaging must keep Qt replaceable (recorded in `docs/decisions/qt.md`). No commercial licence
  purchased or needed yet.
- **LibRaw 0.22.3** (LGPL-2.1-only OR CDDL-1.0) linked dynamically via a hand-written C++ shim.
- **Little CMS 2** (MIT) linked dynamically via a hand-written C shim.
- **SQLite** public domain, compiled from source by `libsqlite3-sys`.
- All Rust crates are MIT/Apache-2.0-family or CC0/0BSD; versions pinned with `=` in the root
  manifest and reproduced in `Cargo.lock`.
- **No generated-bindings crates** (no bindgen/cxx/cxx-qt/cbindgen) — the FFI is hand-written and
  layout-pinned by tests.
- **Test fixtures are Latent's own generated DNGs** (`docs/TEST_FIXTURES.md`); no third-party or
  owner photographs are in the repository.

## 7. Blockers

None for the milestone. Two environment quirks were found and handled, both documented:
Homebrew's `libraw.pc` advertises `-lstdc++` (absent on Apple platforms) and is filtered by
`latent-build`; LibRaw 0.22 removed its separate C API header, so the shim wraps the C++ class.

Remaining unknowns that need the owner, not code: real camera files to validate the priority
camera list (spec §4/§12), and a distribution/licensing decision for Qt (spec §14).

## 8. Next actionable tasks (phase 2, in order)

1. **P2-1** Cache real Latent-render thumbnails for files with no embedded preview (schema column
   already exists; needs a proper area-filter downsample and a generation path at import).
2. **P2-2** Basic editing — exposure, WB, contrast, saturation, crop — with undo/redo and
   persistence; `RenderRequest` in `latent-app` is the seam.
3. **P2-3** JPEG/TIFF export with an embedded output profile, full-quality path only.
4. **P2-4** Gamut mapping / ACES RRT+ODT to replace the per-channel clip.
5. **P2-12** A fixture DNG with an embedded JPEG preview so the extraction path has an
   end-to-end test.
