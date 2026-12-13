# Architecture

How the crates are divided, what may depend on what, and where the boundaries are. The rules
below come from spec §3 ("Keep imaging logic separate from UI and transport", "Do not let
integrations write directly to the database") and are enforced by the dependency graph, not by
convention.

## Dependency rules

```
latent-core          no dependencies outside the workspace; no I/O policy, no colour, no UI
   ▲
latent-color         depends on core; owns ALL colour math and the lcms2 C shim
latent-raw           depends on core; owns the ONLY C++ boundary (LibRaw shim)
   ▲
latent-render        depends on core, color, raw; owns the pipeline composition and timings
latent-catalog       depends on core; owns ALL SQLite
latent-meta          depends on core; EXIF/GPS/IPTC/XMP read, XMP sidecars, export payloads
   ▲
latent-app           depends on the above; the ONE application API (import, list, render,
                     availability, diagnostics, metadata). No imaging logic, no SQL.
   ▲
latent-capi          depends on app + core; the narrow versioned C ABI. No logic of its own.
   ▲
desktop/ (C++)       links latent-capi statically; Qt Widgets only
latent-cli           depends on app; the headless driver and benchmark tool
```

Phase 3 (0.1 mobile) adds, without changing the edges above:

```
latent-edit          depends on core + color(no lcms); edit params latent-edit/v1 + CPU reference renderer
latent-smartpreview  depends on core + edit; the .lsp scene-linear proxy format
latent-sync          depends on edit; protocol, Noise channel, Mac store, device store/outbox
latent-mobile        depends on edit, smartpreview, sync; the iOS C ABI (staticlib → XCFramework)
latent-syncd         depends on app, render, edit, smartpreview, sync; Mac endpoint + CLI
ios/ (Swift)         links latent-mobile only; SwiftUI, Network, ImageIO, Security
```

The iOS build never links LibRaw, Little CMS or Qt (docs/decisions/0002-ios-core.md).

Forbidden edges, and why:

- `desktop/` → anything below `latent-capi`. The shell must not reach into the catalog or the
  renderer directly; every behaviour it needs must exist in the application API first, which is
  what keeps the iOS consumer possible later.
- `latent-catalog` → `latent-raw` / `latent-render`. The catalog stores facts it is *given*; it
  never decodes a file. Import orchestration lives in `latent-app`.
- `latent-color` → `latent-raw`. Colour math must not know which decoder produced the numbers,
  so a different decoder (or a GPU one) can be substituted without touching it.
- Any crate → Qt. Qt appears only in `desktop/`.

## Data flow for a render

```
path ─▶ latent-raw::RawFile::open        identify only; headers; metadata
      ─▶ RawFile::decode(DecodeOptions)  LibRaw: unpack + demosaic + black/WB/matrix
                                          → linear 16-bit ProPhoto (D50)
      ─▶ latent-render::to_working_space one f32 3×3 per pixel → ACEScg scene-linear
      ─▶ latent-color::exposure::analyse  reference white from the luminance histogram
      ─▶ latent-color::tone               luminance-based roll-off, banded
      ─▶ latent-color::cms                Little CMS, banded 16-bit → 8-bit, display profile
      ─▶ RenderResult { image, report }
```

`RenderReport` travels with every image. It records the decoder's own report (gamma, camera
matrix, auto-bright, output space), the working-space name and version, the tone curve and its
reference white, clipping counts, the render intent plus whether the intent could have any
effect, the destination profile's description and provenance, and per-stage timings. A caller
cannot display an image without also holding the account of how it was made — that is the
mechanism behind "no fake rendering".

## Provenance as a type

`latent_core::meta::PreviewKind` has exactly two values: `EmbeddedCameraPreview` and
`LatentRender`. Every image handed to a UI carries one, and the UI prints its `label()`. There is
no third "unknown" state: an image with no provenance cannot be constructed.

## Identity and durability

- `PhotoId` is a deterministic BLAKE3 derivation of (catalog key, content hash, canonical path).
  Re-importing a folder is idempotent; the same original in two catalogs gets two ids. No RNG.
- `ContentHash` is BLAKE3 of the file bytes, streamed in 4 MiB chunks.
- Catalog writes that must succeed together run in one SQLite transaction (insert + import log).
- Migrations are append-only and carry a BLAKE3 checksum of their own SQL; opening a catalog whose
  applied migrations no longer match their checksums is a hard error, so a shipped migration can
  never be silently edited.
- Preview payloads live in an asset directory beside the catalog, not inside it, so the catalog
  stays small enough to back up as a unit and the cache stays disposable.

## Threading

Phase 1 renders serially. The Qt shell renders on a `QtConcurrent` worker that owns its **own**
`Library` handle, because a handle owns a SQLite connection and an lcms transform, neither of
which is `Sync`. `latent_color::cms::Transform` documents the same constraint for future
tile-parallel work: one transform per worker thread.

## Where the C++ lives

Exactly two files, both shims:

- `crates/latent-raw/cpp/latent_raw_shim.cpp` — wraps LibRaw's C++ class in a plain C ABI;
  catches every exception at the boundary.
- `crates/latent-color/cpp/latent_cms_shim.c` — wraps the handful of lcms2 calls Latent needs,
  including building the linear-AP1 profile, so that lcms2's macro-encoded pixel formats are never
  transcribed into Rust.

Plus `desktop/src/DisplayProfile.mm`, the single AppKit call site.
