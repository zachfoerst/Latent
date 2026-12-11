# Phase 2 report — non-destructive editing on the Foundation milestone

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
- Any change to the display transform itself: the look gap quantified in the phase-1 addendum
  remains, and P2-4 is still the item that closes it. Phase 2 gives the photographer hand
  controls to compensate, labelled as such.
