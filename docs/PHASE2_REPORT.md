# Phase 2 report — non-destructive editing on the Foundation milestone

## Shared desktop and iPhone edits — December 11, 2026

The Mac editor now reads and writes `latent-edit/v1` through the same local store that `latent-syncd` serves. The full-resolution JPEG and TIFF exporters render those parameters from the original through `EditKernel` and Little CMS. The retired `latent-core::edits` model was removed. Decision [0006](decisions/0006-one-edit-store.md) covers the catalog paths, SQLite transactions, migration, and the Mac's Kelvin estimate and mired fallback.

### Verification

On the owner's six 8152 × 5432 Panasonic RW2s, the CLI imported all six in place and shared P1022703.RW2. Qt was already displaying that photo when a Rust client paired over loopback, downloaded its actual smart preview and sent a crop, +0.75 EV and +15 mireds through the phone outbox. The endpoint recorded the approved device as author of revision 3. Qt refreshed without reselection. Its panel showed +0.75 EV, an estimated 5190 K (as shot approximately 4820 K), an 80% × 80% crop, and the device ID. The screenshot and client source are local validation artifacts outside Git.

| Export from revision 3 | Dimensions | Bytes | Profile reported by macOS |
|---|---:|---:|---|
| JPEG q92 | 6522 × 4346 | 7,418,925 | sRGB built-in |
| TIFF 8-bit | 6522 × 4346 | 85,034,576 | sRGB built-in |
| TIFF 16-bit | 6522 × 4346 | 170,068,412 | sRGB built-in |

The 16-bit container expands display-encoded 8-bit values. Separate CLI processes undid the synced revision to identity and redid it to the exact uploaded document. SHA-256 checks on all six originals passed after export.

```sh
cargo test --release --workspace
./desktop/build.sh
cargo build --release -p latent-cli -p latent-syncd
cargo test --release -p latent-syncd --test consistency -- --nocapture
```

The release workspace suite passed **257 tests, 0 failures**. The matched sRGB fixture compared desktop and phone with all six parameters active at three exposure settings. The largest difference was one 8-bit channel level. The cross-connection export regression also checks the synced TIFF's pixels against the expected full render, JPEG luminance, concurrent edits to different and overlapping fields, and protection against exporting over an original.

Local validation directory on the test Mac: `/private/tmp/latent-phase2.tlxZ92`. The import listing, server log, paired client source (`phone.rs`), complete UI capture (`phone-edit.png`), export logs and executable walkthrough (`bash verify.sh` from the repository with `LATENT_DATA_DIR` set) were kept outside the repository. The import, share and walkthrough commands were:

```sh
export LATENT_DATA_DIR=/private/tmp/latent-phase2.tlxZ92
shasum -a 256 /Users/zacharyfoerst/Desktop/Testshotslatent/* > "$LATENT_DATA_DIR/originals.sha256"
target/release/latent import /Users/zacharyfoerst/Desktop/Testshotslatent
target/release/latent-syncd share P1022703.RW2
bash "$LATENT_DATA_DIR/verify.sh"
```

The walkthrough launches the endpoint with `serve --port 53814 --no-bonjour`, opens Qt on the same catalog, runs the phone client, captures the Qt window, stops those processes, exports all three formats, runs undo and redo, inspects each file with `sips`, and verifies the saved hashes. It uses the same pairing, client-store, sync and server code as the app. A physical iPhone, the 16 GB Mac acceptance run, iPhone Kelvin labels, and Qt pairing/conflict administration remain open.

### Changes beyond the initial draft

The integrated implementation uses a banded kernel and Little CMS transform, keeps as-shot Kelvin outside the serialized model, and persists the desktop timeline with sync revisions. The final integration completed CLI and ABI callers, Qt refresh and source labels, custom sync paths, legacy migration, transaction snapshots, stale-gesture field merging and exporter regression coverage. Cropping an already cropped view maps the drag into original-frame coordinates.

## Historical phase-2 delivery before edit-model reconciliation


Spec section 13 step 2 / backlog P2. Phase 1 (`docs/PHASE1_REPORT.md`) delivered import,
catalog, decode and a colour-managed view; phase 2 adds the editing milestone on top of it,
with the edit parameter definitions in the shared Rust core so the iPhone app (spec §10)
reuses exactly these semantics.

Everything below was exercised locally against the owner's six Panasonic DC-S1R II `.RW2`
files (8152×5432, 44.3 MP) in addition to the synthetic-fixture test suite. The owner's
originals were treated as read-only: hashes, sizes, mtimes and the directory listing were
compared before and after and are unchanged.

---

## What shipped

### Edits as parameters, persisted non-destructively

- `latent-core::edits` owns the parameter definitions: exposure (±5 stops), temperature and
  tint (white balance, documented working-space approximation), contrast, saturation
  (±1 normalised), and a normalised crop rectangle. `EDIT_SCHEMA_VERSION` travels with every
  stored state; the catalog clamps and versions what it writes.
- Catalog schema v2 adds `edits` (current state per photo, with the revision it points at)
  and `edit_history` (append-only committed states). Migration is checksummed like the
  phase-1 ones; a phase-1 catalog opens and migrates in place.
- Rendering applies the stored state by default; `RenderRequest::edits_override` lets a
  shell preview an uncommitted state without writing anything. Application order is fixed
  (crop → exposure → white balance → tone/contrast → saturation → display transform), which
  is what makes the spec's ordering rule hold: the photographer edits in any order and adding
  a stage later cannot discard or reorder existing parameters.
- Undo/redo walk the persisted history through a cursor that is **seeded from the persisted
  current revision**, so a session resumes where the previous one left off — across an app
  restart and across separate CLI invocations. Committing after an undo truncates the forward
  history (the standard "editing discards redo" rule), in-session or not.
- Reset commits the identity state as an undoable revision. Before/after shows the same crop
  with the adjustments zeroed, so the comparison is tonal rather than framing.

### Desktop shell (Qt)

- An **Adjustments** dock: five sliders with live labels, Reset / Undo / Redo, a hold-to-compare
  Before button, and Crop… / Clear crop with a rubber-band drag on the image
  (`docs/screenshots/desktop-phase2-adjustments.png` shows it with stored edits loaded).
- Dragging a slider previews through a 70 ms debounce and writes nothing; releasing commits
  one revision. A 44 MP decode per slider tick would queue dozens of renders otherwise.
- Export menu: full-resolution JPEG, TIFF 8-bit, TIFF 16-bit. Settings menu: preferences
  (memory budget, thumbnail edge/quality, render-thumbnails-on-import) and cache
  statistics/clear. Edit menu: undo/redo/reset with the usual shortcuts.
- The shell still contains no imaging logic: every call goes through `latent-capi`, and all
  `latent_*` calls stay inside `LatentCore.cpp`.

### Export with an embedded output profile

- JPEG via `jpeg-encoder` with the sRGB profile inserted as an APP2 `ICC_PROFILE` segment
  immediately after SOI; uncompressed little-endian TIFF written in-tree with the profile in
  tag 34675. The bytes embedded are the exact profile the render's display transform used,
  read back from Little CMS.
- Export always runs the full-resolution, full-quality path with the stored edits applied; it
  can never be an upscaled preview. The 16-bit TIFF says in its report that it zero-extends
  8-bit display-encoded values rather than claiming recovered precision.
- Verified on the owner's files with an independent parser: all three containers carry a valid
  588-byte `mntr`/`RGB ` profile whose only difference between files is the ICC creation-date
  header field (each export embeds the profile it rendered against, generated at export time).

### Real-render thumbnails (P2-1)

- Import renders a preview-quality Latent render for files whose camera embeds no preview
  (preference `render_thumbnails_on_import`), downsamples with a box area filter and stores it
  as `previews.kind = 'latent-render'`. The grid labels those tiles with the core's provenance
  string, so a rendered tile never passes for a camera preview.

### Preferences, cache and error reporting

- Preferences persist in the catalog (`preferences` table) and are exposed via `latent prefs`
  and the shell's Settings dialog. The memory budget is stored and reported but enforced only
  once the bounded cache lands (P2-5); the report and UI say so rather than implying otherwise.
- `latent cache stats|clear` and the Settings menu report rows/files/bytes of the disposable
  preview cache; clearing removes derived data only.

---

## Verification on the owner's RAWs

- Edit lifecycle per photo through the CLI in **separate processes**: set → show → history →
  undo → redo (fresh process) → commit-after-undo truncates forward history → reset. Revisions
  stay unique and monotonic; redo after a cross-process undo restores the exact state.
- Exports of a 44.3 MP original with edits applied: JPEG q90 10.1 MB, TIFF8 132.8 MB,
  TIFF16 265.7 MB, each 8152×5432 with the embedded sRGB profile (independent parser check).
  Wall clock per export on this Mac, process start to file closed: **JPEG 4.3 s, TIFF8 4.0 s,
  TIFF16 4.1 s** (decode + high-precision display transform + encode).
- App launched against a catalog of the edited original: the Adjustments dock loaded the
  stored +1.00 EV / contrast 0.30 from the catalog, Undo enabled and Redo disabled at the
  history tip, and the render report confirmed `auto exposure +1.00 stops` in the pixels
  (`docs/screenshots/desktop-phase2-adjustments.png`).
- `cargo test --release --workspace`: **222 tests, 0 failures**, including two new regressions
  for the cursor/revision bugs below and export pixel checks that decode written JPEGs with an
  independent decoder.

## Bugs found and fixed while validating

1. **Undo cursor snapped to the history tip in every new session**, so redo never survived a
   restart (or a separate CLI invocation), and the seeded cursor contradicted the persisted
   current state. The cursor is now seeded from `edits.revision`.
2. **Revision numbers were derived from the current-state row** (`edits.revision + 1`) instead
   of the history, so a commit after an undo reused a revision number an older history row
   still owned, and the forward history survived when it should have been truncated. Revisions
   now come from `MAX(edit_history.revision) + 1`, and truncation keys off revision numbers.
3. **`latent export` chose the container from flags only**, so `-o out.tif` without `--tiff`
   silently wrote JPEG bytes into a `.tif` path (the report line did say JPEG, but the trap was
   real). The container now comes from the flags when given, otherwise from the output
   extension.
4. Carried over from phase-1 validation and fixed here in passing: the dead parametric-sRGB
   lcms profile builder (the source of the original mid-tone bug) is removed, and four
   unnecessary `unsafe` blocks in the capi tests are gone; the workspace builds warning-free.

## What phase 2 deliberately does not include

- Output profiles beyond sRGB for export (Adobe RGB, Display P3, ProPhoto): the transform can
  target them, export and UI offer sRGB only (remainder of P2-3).
- Memory-budget enforcement and bounded caches (P2-5); per-monitor profiles (P2-6).

---

## P2-4: ACES RRT/ODT display transform — December 11, 2026

The phase-1 `Latent Neutral Display Transform v1` shoulder is replaced by a faithful Rust port
of the Academy's official ACES 1.3.1 transforms: `RRT.a1.0.3` (glow module, red modifier,
global desaturation 0.96, c5 filmic spline per channel) plus the front half of
`ODT.Academy.RGBmonitor_100nits_dim.a1.0.3` (c9 output spline, cinema white/black scaling
48/0.02 nits, dim-surround gamma Y^0.9811 in xyY, ODT desaturation 0.93). The ODT's output
matrix, D60→D65 Bradford adaptation and the display's transfer function are delegated to
Little CMS against the *real* display or export profile. Decision [0007](decisions/0007-aces-display-transform.md)
covers the port, the two documented deviations (non-finite sanitisation, AP1 clamp before
Little CMS), the look changes and the remaining open items.

### Validation

- **Independent transcription cross-check.** A pure-Python f32 transcription of the same CTL
  files (kept outside Git with the other validation artifacts) produced 33 reference vectors
  — neutral ramp, AP1 primaries, over-range channels, negatives, skin/sky tones and 12
  pseudo-random triplets — capturing both the OCES intermediate and the final display-referred
  output. `rust_port_matches_the_python_ctl_transcription` pins the Rust port to them within
  float noise (1e-4 + 1e-5 relative).
- **CTL ground truth:** the spline knot points from the published parameter tables —
  `c5(0.18) = 4.8`, `c9(c5(0.18)) = 4.8`, `c9(c5(0.18·2^6.5)) = 48 = CINEMA_WHITE`,
  `c5(0.18·2^18) = 10000` — plus monotonicity over 22 orders of magnitude, neutrality of
  neutrals, and the published AP0↔AP1 matrices to 2e-6.
- **A real transcription bug was caught:** the first Python draft returned Z instead of Y
  from `XYZ_2_xyY`, which collapsed saturated reds to black; the knot and vector checks made
  it obvious before any Rust was written.

### Look changes (by design)

| Anchor | v1 (neutral) | v2 (ACES) |
|---|---|---|
| Scene 0.18 mid grey → display linear | 0.18 | **0.1041** |
| Same, sRGB 8-bit (the old "118" golden test) | 118 | **91** |
| Scene 1.0 diffuse white → display linear | ~0.93 (shoulder) | **0.6243** |
| Scene blue at 2× saturation | clipped (counted) | **0.777, no clip** |

Mid-tones sit ~0.8 stops below the old colorimetric render; diffuse white lands at 62%,
leaving highlight headroom. The exposure control (±5 stops) is the intended way to place
the mid-tone.

### Real-file measurement (P1022703.RW2, 44.3 MP)

| Metric | Phase 1 | Phase 2 (ACES) |
|---|---|---|
| Clipped samples | 0.015% (~20,000) | **0.0000%** (0) |
| Reference white (auto) | 0.942179 | 0.942179 (unchanged) |
| Scene-linear range | [-0.005382, 1.052113] | [-0.005382, 1.052113] (unchanged) |
| tone+lcms timing | 0.33 s | **4.2 s** |
| Total render time | 1.1 s | 5.0 s |
| Peak RSS | 1.51 GiB | 1.55 GiB |

The gamut mapping eliminates clipping on real photographs. The tone stage is 12.6× slower
(the splines and RRT helpers cost more per pixel); P2-5's GPU path is the fix.

### Test suite

The workspace test suite grew from 257 to 268 tests (added 12 ACES tests in `aces.rs`,
consolidated some tone tests). All pass. The `display8_and_high_precision_agree_within_a_level`
test's worst-case tolerance was re-measured under ACES: 13 levels (v1 was 12; the RRT/ODT
desaturation shifts the cancelling residue by a level on the most pathological pixels of
the worst-case noise input; same mechanism, same bound shape). The
`all_four_bayer_layouts_decode_to_the_same_image` test's dominant-channel tolerance was
re-measured: 8 levels (v1 was 2; ACES no longer clamps saturated bands to identical 255s,
so sub-quantum demosaic differences now surface; a real CFA misread would be hundreds of
levels).
