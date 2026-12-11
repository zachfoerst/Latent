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


---

# Addendum — real-camera validation (2026-12-11)

The owner supplied six real RAW files in `/Users/zacharyfoerst/Desktop/Testshotslatent`,
treated strictly as read-only originals: all work used a catalog and outputs under a temp
directory, and SHA-256 hashes, mtimes, sizes and the directory listing were recorded before and
after and compared. **All identical; nothing was written into the owner's folder.**

## The files

| File | Camera (from EXIF) | Pixels | Raw bits | White level | Decoder routine | Embedded preview |
|---|---|---|---|---|---|---|
| P1022703.RW2 (59.8 MB) | Panasonic DC-S1RM2 | 8152×5432 (44.3 MP) | 14 | 16319 | `panasonicC8_load_raw()` | 1920×1280 JPEG |
| P1022746.RW2 (50.2 MB) | Panasonic DC-S1RM2 | 8152×5432 | 14 | 16319 | `panasonicC8_load_raw()` | 1920×1280 JPEG |
| P1022758.RW2 (57.9 MB) | Panasonic DC-S1RM2 | 8152×5432 | 14 | 16319 | `panasonicC8_load_raw()` | 1920×1280 JPEG |
| P1022766.RW2 (55.6 MB) | Panasonic DC-S1RM2 | 8152×5432 | 14 | 16319 | `panasonicC8_load_raw()` | 1920×1280 JPEG |
| P1022771.RW2 (56.3 MB) | Panasonic DC-S1RM2 | 8152×5432 | 14 | 16319 | `panasonicC8_load_raw()` | 1920×1280 JPEG |
| P1022779.RW2 (55.1 MB) | Panasonic DC-S1RM2 | 8152×5432 | 14 | 16319 | `panasonicC8_load_raw()` | 1920×1280 JPEG |

So the set is the **Lumix S1R II**, the spec's high-priority high-resolution benchmark camera
(spec §4). Note that LibRaw 0.22.3's camera table lists "Panasonic DC-S1R" but *not*
"DC-S1RM2"; the files nonetheless decode correctly through the family codec. This is direct
evidence for spec §4's warning that a camera table is not the authority — only decoding a real
file is.

## Results

- `import --verify`: 6/6 imported, 0 rejected, 0 undecodable, **6 embedded previews cached**.
  Verify decodes every file at preview quality; all six decoded.
- Full-quality render of each: all six succeed, 8152×5432 output, no failures.
- Benchmark (largest file, P1022703.RW2, 59.8 MB), release build, `/usr/bin/time -l`:

```
mean 1.114s | best 1.072s | worst 1.198s over 3 runs
  libraw decode+demosaic (AHD) 664-764ms | to-working-space 20-38ms | tone+lcms 331-335ms
maximum resident set size 1622376448 bytes (1.51 GiB)
```

- Scene-linear ranges before tone mapping, e.g. `[-0.005382, 1.052113]`: out-of-range values
  preserved, no premature clipping. Clipped samples after the display transform: 0.015% of
  132.8 M, all in specular/emissive areas.

## Visual assessment (made by looking at the renders, not at numbers)

Renders were inspected at 1000-1100 px wide for all six frames. Findings:

- **White balance: plausible.** Overcast daylight reads neutral-cool; tungsten and fluorescent
  fixtures under the canopy read warm against it, i.e. mixed lighting is preserved rather than
  flattened. No green/magenta cast in any frame.
- **No magenta or coloured highlights.** Blown sky and lamp areas stay neutral.
- **Colour: plausible.** The yellow tactile strip, red signage, green window frames and MTA blue
  all land where they should; the hue sweep and primary-patch fixtures confirm channel routing.
- **Exposure: highlights correct, mid-tones conservative.** Measured against the camera's own
  embedded JPEG (which for these files is a *monochrome* picture style, so only luminance is
  comparable):

  | Region | Latent Y | Camera JPEG Y |
  |---|---|---|
  | sky, top-left | 236 | 246 |
  | sky, right | 31 | 29 |
  | platform concrete | 66 | 92 |
  | yellow strip | 123 | 150 |
  | dark canopy | 54 | 72 |
  | bench shadow | 18 | 8 |

  Highlights and deep shadows agree within ~10/255; mid-tones sit ~0.4-0.5 stop lower and deep
  shadows are held rather than crushed. That signature is a *tone-curve* difference, not an
  exposure error: the camera applies a styled S-curve (and a monochrome mix), while Latent's
  phase-1 transform is deliberately colorimetric and look-free. The reference-white statistic
  lands on the sky (0.94 of saturation), which is the correct diffuse white for these frames.
  The missing photographic look is backlog P2-4; it is not patched over here with an unvalidated
  curve.
- **The grid shows the camera's monochrome previews while the detail view shows Latent's colour
  render** — visible proof that provenance labelling works, since the two deliberately disagree.

Screenshot: `docs/screenshots/desktop-real-s1rII-render.png`.

## Bugs found by real files, fixed, with regression tests that do not use them

1. **Every real embedded preview was rejected as "corrupt".** LibRaw returns width/height 0 for
   an *encoded JPEG* thumbnail (it has not decoded it); the shim treated zero dimensions as a
   corrupt image. Fixed by taking dimensions from the container and only requiring dimensions
   for decoded bitmaps. Regression: the fixture generator now writes a second IFD with a
   synthetic 16×16 JPEG preview (`SYNTHETIC_PREVIEW_JPEG`, Latent's own pixels), and
   `an_embedded_jpeg_preview_is_extracted_verbatim_and_labelled` extracts it end to end. This
   also closes backlog P2-12. Note the test asserts structure, not byte equality: LibRaw rewrites
   a thumbnail's APP segments on extraction.
2. **The 48 MP benchmark was misleading.** The synthetic fixture is flat, and lcms2's 1-pixel
   cache made it look 6× faster than real photographs. Real-file measurement exposed that
   lcms2's 16-bit and float paths cost ~70 ns/pixel on cache-miss data. Fixed by adding
   `DisplayPrecision::Display8`: tone-map, encode with the sRGB OETF through a 64 KiB LUT, and
   hand lcms2 8-bit values against a display-referred AP1 profile (AP1 primaries, D60 white,
   tabulated sRGB TRC). 44.3 MP went from 3.89 s to **1.10 s**. Equivalence with the 16-bit path
   is bounded by tests (mean < 0.75 levels, worst ≤ 12 on worst-case saturated input, >2-level
   differences < 1% of samples). A parametric sRGB TRC was tried first and *rejected*: lcms2's
   ICC serialisation downgraded it to a plain X^2.4 gamma, which measured 13% dark in mid-tones;
   the tabulated curve matches the sRGB EOTF to 4 decimals and is asserted.
3. **Specular highlights hijacked the reference white.** Emissive pixels at sensor saturation
   anchored the auto exposure, darkening scenes that contain lights. Pixels at or above 0.98
   scene luminance are now excluded from the percentile (with a fallback for all-saturated
   frames), counted in `ExposureStats::specular_pixels_excluded`, and covered by
   `specular_highlights_do_not_hijack_the_reference_white`. On P1022703 the reference moved
   0.9985 → 0.9422.

Test count after Part A: **181 passing**.

Phase 2 (editing, undo/redo, export) builds on this validation; its results, the bugs it found
in the edit-history model and its real-camera checks are in `docs/PHASE2_REPORT.md`.
