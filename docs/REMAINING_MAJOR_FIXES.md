# Remaining major fixes

Status: planning document, 2026-12-12.

This lists the larger work items still needed after the first review-fix batch. It is not a
list of every minor defect; the smaller items are tracked in the review notes and in
`docs/BACKLOG.md`. Each item below includes the current state, why it matters, and an
acceptance test so "done" is checkable.

Priority key:

- **P0** — correctness or data-safety issue; do before calling the feature shipped.
- **P1** — product surface or robustness gap; required for the milestone claim.
- **P2** — quality/performance/test debt that will otherwise hide regressions.

---

## P0 — GPU renderer is not a correct renderer

**Current state.** `--gpu` is refused by the CLI, but `RenderMode::Gpu` remains callable
through the library and `latent-render` and is still wrong. The problems are:

- `crates/latent-render/src/gpu.rs` runs `EditKernel::process_row`, which already applies
  white balance, exposure/reference-white gain, contrast, saturation **and** the ACES
  RRT/ODT, producing display-linear AP1. The GPU path then feeds that into
  `process_aces_tiled`, which applies gain and ACES a second time.
- `crates/latent-gpu/src/shaders.rs` uses placeholder `pow(t, 0.9/0.95)` curves instead of
  the CTL c5/c9 segmented splines, transposes the AP0/AP1 matrices, uses the wrong axis of
  the cubic-basis matrix, and applies dim-surround gamma per channel rather than in xyY.
- The output path always applies the sRGB OETF to AP1 values. It never applies the
  AP1(D60)→destination-primaries transform or Little CMS, so `--icc`, `intent`, and
  `--high-precision` are ignored while the report claims they were used.
- `crates/latent-gpu/src/tests.rs` only checks length/uniformity/range and skips when no
  adapter exists. It never compares GPU output to the CPU reference, so all of the above
  passes CI.

**Why it matters.** A successful GPU render returns a wrong image, and the report says it
went through colour management it never performed.

**Fix.**

1. Split the edit kernel into a pre-tone stage (WB, exposure/gain, contrast, saturation)
   and the ACES display transform. The GPU path must receive **scene-linear AP1**, not the
   CPU kernel's display-linear output.
2. Port the real c5/c9 coefficient tables and the CTL glow/red-modifier/dim-surround math
   from `crates/latent-color/src/aces.rs` into WGSL, or generate the shader constants from
   a single shared table.
3. Fix matrix storage/order (row-major CPU vs column-major WGSL) and the cubic-basis axis.
4. Replace the sRGB-only shader tail with the true destination path: either produce
   display-linear AP1 and run the existing Little CMS band path, or add a shader/CPU stage
   that applies the selected display ICC transform. `intent` and `precision` must be
   honoured or the API must reject combinations it cannot support.
5. Make GPU failures explicit in `RenderReport`; silent CPU fallback is acceptable only if
   the report names the backend actually used.

**Acceptance test.**

- A CPU-vs-GPU test over at least: 18% neutral grey, a neutral ramp, saturated primaries,
  a dark saturated patch (glow/red modifier), and a cropped image.
- Every output sample must match the CPU path within a documented tolerance (e.g. ≤1 8-bit
  level), including the 18% grey anchor (`sRGB 91`) and display-profile output.
- The test must fail, not skip, when a GPU is unavailable in CI; either require a software
  adapter or mark the test ignored with an explicit CI job.

---

## P0 — Sync protocol hardening still needed

**Current state.** The lost-edit race, unchecked `base_revision`, cross-asset `op_id`
replay, unvalidated `asset_id` path, key-file permissions, transient `accept()` exits,
stale conflict value, and rejected-op local wipe were fixed in the first batch. Remaining:

- **Pairing code ambiguity.** `ServerStore::approve_by_sas` approves *any* pending request
  with a matching six-digit code. Two simultaneous requests with the same code can approve
  the wrong device, and an unauthenticated peer can create many pending requests. Tie
  approval to a request id (or make the owner confirm both id and code), and rate-limit
  pending pairing requests.
- **Stale conflict `server_value`.** A conflict stores the Mac value at creation time. A
  later Mac edit of the same field does not refresh it, so the phone displays and
  "Keep Mac"-applies an outdated value. Update open conflicts when the Mac's current value
  changes, and include the revision the value belongs to.
- **Capabilities are advertised but not negotiated.** `CAPABILITIES` is sent in `Welcome`
  but nothing checks the peer list. Either enforce capabilities before using a feature, or
  remove the claim from the protocol docs.
- **No connection/thread budget.** One thread and one SQLite connection per TCP connection,
  with no cap; an unauthenticated pairing connection can hold a thread for the pairing
  timeout. Add a connection limit and a short pre-auth deadline.
- **Pairing/re-pairing trust.** An already-authorized peer can re-pin the Mac key without a
  fresh SAS confirmation. Document this as intentional or require a fresh confirmation.
- **WAL/sidecar permissions.** The DB is chmodded 0600, but SQLite `-wal`/`-shm` files and
  the parent directory may still be readable in custom state directories. Verify the
  effective modes, and set a private state-directory mode when Latent creates it.

**Acceptance test.**

- Two pending pairing requests with the same SAS cannot be approved by code alone.
- A Mac-side edit of a field with an open conflict updates the value the phone displays.
- A peer that did not advertise `preview-resume/v1` is never sent a resumable preview.
- A flood of unauthenticated connections does not exhaust unbounded threads/fds.

---

## P1 — Library management is not a usable product feature

**Current state.** The schema, Rust APIs and C APIs exist for ratings, labels, keywords,
smart collections and relinking. The desktop grid and filter bar work, and keyboard
shortcuts were fixed. However:

- **Duplicate detection is unreachable.** `Catalog::insert_photo` rejects a second row with
  the same `content_hash`, so `find_duplicates()` has nothing to group on a real catalog.
  The only test fabricates duplicates with a raw `UPDATE`.
- **Collections have no desktop UI.** C CRUD exists now (including
  `latent_library_update_collection`), but no collection list, editor or “show photos in
  collection” path is wired into Qt.
- **No duplicate/relink workflow.** There is no UI or CLI to inspect duplicates, choose a
  keeper, or relink a missing file.
- **P2-9 is marked partially done in `docs/BACKLOG.md`; the product claim should remain
  partial until these paths exist.**

**Fix.**

1. Decide the duplicate model: either add an explicit “allow duplicates” import mode (so
   two locations can be catalogued and grouped), or define duplicates by a weaker
   criterion (e.g. same content hash while allowing one canonical keeper and explicit
   aliases). Implement the chosen model in `insert_photo`/`find_duplicates`.
2. Add a Qt collection sidebar/dialog using the existing C API, with create/update/delete,
   filter editor, and `latent_library_collection_photos`.
3. Add a duplicate review and relink dialog; show offline/missing files and let the user
   point one at a new path.
4. Add CLI equivalents for scripting (`latent collections`, `latent duplicates`, `latent
   relink`) if the CLI is meant to expose library management.

**Acceptance test.**

- Import two files with identical bytes under an explicit duplicate mode; both appear, are
  grouped, and the user can choose which to keep.
- Create a collection in the desktop UI, reopen the app, edit its filter, and see the
  filtered photos.
- Relink an offline photo through the UI; its filename, path, size/mtime and online state
  all update.

---

## P1 — P2-5’s “bounded caches” and memory budget are still missing

**Current state.** `docs/BACKLOG.md` now marks P2-5 partial, but the implementation still
has no cache module. The memory-budget preference is stored and displayed but not enforced.
The GPU path allocates a full-image CPU `edited` buffer, and a non-full crop allocates a
second crop-sized f32 buffer; a 44 MP export can hold several full-size buffers at once.

**Fix.**

1. Define what is bounded: decoded source buffers, render tiles, generated thumbnails,
   preview cache bytes, and concurrent renders.
2. Implement a byte-accounted cache/arena with an LRU or equivalent eviction policy and a
   hard budget from `Preferences::memory_budget_mb`.
3. Make render paths request memory from that budget (or fail with a clear “memory budget
   exceeded” error) instead of allocating unmetered full-frame buffers.
4. Report enforced usage in diagnostics and make the preference control reflect reality.

**Acceptance test.**

- A synthetic image whose full pipeline needs more than the configured budget either
  succeeds within a documented tile/streaming path or fails with a clear budget error.
- Peak resident memory stays under the configured budget (plus a measured fixed overhead)
  for a 44 MP render.
- Clearing the cache returns the accounted bytes to zero and deletes only derived files.

---

## P1 — iOS editor can lose in-progress edits during auto-sync

**Current state.** `ios/Latent/Views/EditorView.swift` replaces the entire `params` and
`committed` state when pulled params differ. A 20-second auto-sync landing mid-drag can
discard an uncommitted slider value on an unrelated field.

**Fix.** Track dirty fields (or a per-field edit epoch) and merge pulled values only into
fields the user is not currently editing. Keep an explicit “commit” boundary for a drag.

**Acceptance test.**

- While dragging exposure, a sync that brings a contrast change preserves the in-progress
  exposure value and only updates contrast.
- Releasing the slider commits both the user's exposure and the pulled contrast without a
  conflict unless the same field changed.

---

## P2 — Desktop model reloads are still too expensive for culling

**Current state.** Selection is preserved now, but every rating/label/pick change still
resets the entire `PhotoListModel` and reloads every thumbnail from the catalog/disk. The
search box also reloads the whole grid on every keystroke.

**Fix.**

- Update only the changed row for metadata changes (or swap in a new row snapshot).
- Cache decoded QPixmaps by photo id + preview hash, with a bounded UI-side cache.
- Debounce text search, and consider a short-lived filtered-id cache.

**Acceptance test.**

- Rating 100 photos in a row does not decode the full grid 100 times.
- Typing in the search box does not block the UI or reload unchanged thumbnails.

---

## P2 — Colour provenance of cached thumbnails needs a decision

**Current state.** Latent-render thumbnails are generated through the *display* profile and
stored as plain JPEG without an ICC profile. The grid decodes them with `QImage::fromData`
and paints them as untagged images, while the detail view separately renders through Little
CMS. Depending on Qt/macOS colour management, the tile and the detail view can disagree,
and a thumbnail generated on a wide-gamut display is not portable.

**Fix.** Choose one policy and document it:

- generate cache thumbnails against sRGB and tag them as sRGB (portable, recommended for a
  cache), or
- generate them against the display profile and attach/set that colour space when decoding
  and painting.

Apply the same policy to `latent render` PNG output: either tag the output with the ICC
profile used, or write sRGB and say so.

**Acceptance test.**

- A Latent-render thumbnail and the detail render of the same photo match visibly on a
  wide-gamut display.
- A PNG rendered with `--icc` either carries that profile/tag or is documented as
  display-encoded.

---

## P2 — Regression-test coverage for the fixes above

Add tests that would have caught the original defects:

- **C ABI layout:** a C/C++ compile-time `sizeof` assertion plus a Rust `size_of` assertion
  (the latter is now present); run the Qt build in CI, not only `cargo check`.
- **GPU vs CPU:** the acceptance test above, not a uniformity check.
- **Exposure percentile:** the new interpolation test is present; keep it and add a
  flat-frame case that pins the intended bin policy.
- **Sync:** an edit committed during an outbox push must survive the acknowledgement; a
  reused `op_id` across assets must be rejected; a future `base_revision` must be rejected.
- **Catalogue:** duplicate-import mode, relink metadata/online state, make/model search,
  partial collection JSON, and `set_rating` on an unknown id.
- **Colour:** invalid ICC bytes rejected at construction; empty-ICC TIFF has no tag;
  oversized JPEG ICC returns an error.
- **Desktop:** selection survives a rating reload; `0`/`1` set ratings after the shortcut
  change; `Shift+0` sets blue.

---

## Suggested order

1. GPU correctness (or keep `--gpu` disabled and remove the “done” claim until it is).
2. Sync pairing/conflict hardening and explicit backend reporting.
3. Duplicate/collection/relink product surface.
4. Bounded cache and memory enforcement.
5. iOS concurrent-sync merge.
6. Desktop incremental model + thumbnail cache.
7. Colour-provenance policy and the regression tests above.
