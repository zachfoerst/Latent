# Decision record 0005: edit parameter model `latent-edit/v1`, and what desktop phase 2 must reconcile

Status: **Adopted by mobile, sync and desktop.** Decision [0006](0006-one-edit-store.md) records the desktop implementation and migration.
Date: 2026-12-11. Code: `crates/latent-edit`.

Phase 3 ran in parallel with desktop phase 2, which is building its own edit parameters,
undo/redo, persistence and export in the core and `desktop/`. The phone and the sync
protocol could not wait, so this crate defines a minimal, explicitly versioned model where
the core would own it. It touches no desktop code. This record says exactly what the two
branches must agree on.

## The model

The JSON document is `{"schema":"latent-edit/v1", …}`. A parser refuses unknown schemas.

| Wire name | Unit / range | Default | Semantics (implemented in `latent_edit::render::EditKernel`) |
|---|---|---|---|
| `exposure` | stops, −5…+5 | 0 | linear gain `2^ev / reference_white` on scene-linear ACEScg; `reference_white` is the phase-1 auto value measured on the full-resolution image |
| `temperature` | −100…+100 | 0 | the assumed illuminant moves `value` mireds along the Planckian locus (bluer for +), followed by a Bradford adaptation back to D60 in AP1. **+ renders warmer.** Relative to the as-shot WB (see "Kelvin" below) |
| `tint` | −100…+100 | 0 | illuminant offset perpendicular to the locus, 0.0002 Δuv per unit; **+ renders more magenta** |
| `contrast` | −100…+100 | 0 | luminance power curve `y' = 0.18·(y/0.18)^p`, `p = 1+0.6c` (c ≥ 0) or `1/(1−0.6c)`, applied as a ratio to RGB (hue-preserving), pivot at 18 % grey after exposure |
| `saturation` | −100…+100 | 0 | `rgb' = Y + (rgb−Y)·(1+s/100)` with AP1 luminance; −100 = monochrome |
| `crop` | `{x,y,w,h}`, fractions of the **oriented** frame, w,h ≥ 0.02 | full | atomic field |

Fixed order, independent of slider order:
**crop → WB → exposure → contrast → saturation → shared phase-1 shoulder
(`latent_color::DisplayTransform`, the same code, not a copy) → output.**

Values are clamped into range and quantised to 1e-4, so they compare bit-identically across
JSON and f32/f64 round trips. Sync uses equality to tell "the same edit twice" from "a
different edit".

## What the desktop branch must reconcile

1. **Use `latent-edit/v1` as the stored and synchronised parameter set, or map to it
   losslessly.** If phase 2 has its own struct, it must convert to and from this JSON with
   the same names, units, ranges and defaults. Otherwise phone and desktop edits mean
   different things. Adding fields (highlights/shadows, rotation…) means **v2**: a new
   schema string with a documented v1→v2 migration. Old phones then refuse v2 documents
   instead of misreading them.
2. **Render with the same maths.** The simplest correct route: desktop renders call
   `latent_edit::EditKernel` (scene-linear in, display-linear AP1 out), then keep phase 1's
   Little CMS display/export step for the real panel or output profile. The consistency
   test shows the iOS matrix output and Little CMS agree within 1/255 for sRGB. If phase 2
   implemented WB in camera space through LibRaw multipliers instead, the two will
   **disagree** and the matched-profile acceptance step (spec §2, step 6) will fail. Either
   adopt the working-space adaptation here, or change v1's definition on both platforms
   together.
3. **Kelvin labels.** v1 temperature is *relative* (mireds from as-shot) because the LibRaw
   shim does not expose the camera WB multipliers (`cam_mul`), so the as-shot CCT is
   unknown. If phase 2 adds `cam_mul` to `latent-raw`'s shim, the as-shot CCT can go into
   the smart-preview metadata, and the UI can show Kelvin (`as_shot_K` adjusted by the
   mired offset) **without changing the parameter**. Until then, no UI may label this
   slider in Kelvin.
4. **Persistence and sync ownership.** Synchronised edit state lives in `sync.sqlite`
   (`latent_sync::ServerStore`), with revisions, history and conflicts. Desktop edits enter
   through `ServerStore::apply_local_edit(asset, changes)`; today the
   `latent-syncd edit …` CLI is the stand-in. Phase 2's catalog-side edit storage must
   either (a) write through this API whenever a photo is shared, or (b) move these tables
   into the catalog with an append-only migration and keep the API. In both cases desktop
   undo/redo must produce *new revisions*; it must never rewrite history.
5. **Asset id = catalog `PhotoId`** (32 hex). Keep it stable. Sync relies on it.
6. **Reference white.** Exposure 0 means "phase-1 auto reference white on the full image".
   If phase 2 changes how the default exposure is derived, it must bump the working or
   engine version recorded in smart previews and regenerate them.
7. **Shared-crate edits made here (small, additive).**
   - `latent-color`: a new default-on `lcms` feature gates the `cms` and `display` modules
     and the shim build. No behaviour changes with default features.
   - Workspace `Cargo.toml`: five new members and new pinned dependencies (`serde`,
     `serde_json`, `snow`, `miniz_oxide`, `getrandom`).
   - `.gitignore`: iOS build products.
   - `THIRD_PARTY_LICENSES.md`: phase-3 crates.

   Nothing in `desktop/`, `latent-render`, `latent-catalog`, `latent-app` or `latent-capi`
   was modified.
