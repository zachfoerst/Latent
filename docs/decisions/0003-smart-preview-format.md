# Decision record 0003: smart preview format (`.lsp` v1 container)

Status: **adopted for 0.1; P3-7 lossy default.** Date: 2026-12-11 (lossy default 2026-04-14).
Code: `crates/latent-smartpreview`.

## What it is

A smart preview is a **downsampled, scene-linear ACEScg image**. It is the same light the
desktop renderer starts from, taken after LibRaw demosaic + camera matrix and the conversion
to the working space, but *before* white balance edits, exposure, contrast, saturation, the
tone curve or any display encoding. It is not a JPEG and not display-referred. Spec §10 says
"ordinary baked JPEGs alone are insufficient"; this format follows that.

Production (Mac, `Library::share_photo` / `latent-syncd share`):
1. `latent_render::decode_to_working_space(path, DecodeOptions::full_quality())`. This is the identical decode the desktop uses (AHD, camera WB, camera matrix, linear 16-bit ProPhoto → ACEScg f32).
2. Measure the **reference white on the full-resolution image** (`analyse_default`) and store it, so that exposure 0 on the phone equals exposure 0 on the desktop.
3. Box-filter downsample to the long edge (default **2048 px**, `--long-edge` to change).
4. Encode (below), write-then-rename, and record the BLAKE3 of the file in the sync store.

## Container

```
"LATENTSP" | u32 version=1 | u32 M | M bytes JSON metadata | u64 P | P bytes payload
```

The metadata records:
- asset id, preview and source dimensions;
- working-space name and version;
- `reference_white` and `scene_range` (min/max);
- source file name and BLAKE3 content hash;
- camera, lens, ISO, shutter, aperture, focal length, capture time;
- the decoder report string (`produced_by`);
- encoding-specific precision fields (`units_per_stop` or `mantissa_bits`);
- `payload_blake3`, which is checked on every read (BLAKE3 of the canonical reconstructed f16 RGB).

Unknown container versions or encodings are refused (`Error::Unsupported`), never guessed.
Truncation, size mismatches and hash mismatches are detected (tests in the crate).
Legacy files with `encoding = f16q-med-zigzag-deflate/v1` remain fully readable.

## Default payload `log-med-zigzag-deflate/v1` (P3-7)

1. Each scene-linear sample is mapped through a signed soft-log
   `sign(x) · log₂(1 + |x| / toe)` with `toe = 1/1024`. Zero stays zero; small negatives
   (demosaic ringing) survive; for |x| ≫ toe a unit step is approximately one photographic stop.
2. The log value is quantised at **`units_per_stop = 128`** by default (≈ **0.0078 stops**,
   ≈ **0.54 % relative** for bright values). Configurable in 32..=1024 via `SourceInfo`.
3. RGB planes of the quantised codes use the same LOCO-I/JPEG-LS **MED** predictor, zigzag
   residual mapping, high/low byte split, and DEFLATE (level 6, `miniz_oxide`) as the legacy codec.

This is a **pointwise log transform** plus the proven image predictor — not a display-referred
JPEG. Relative error under an exposure push stays bounded by the log quantiser, which is the
property an 8-bit gamma JPEG lacks.

## Legacy payload `f16q-med-zigzag-deflate/v1`

Still decoded. Write it with `SourceInfo::force_v1 = true`.

1. IEEE binary16 (half float); mantissa optionally rounded to `mantissa_bits` (default 8).
2. Worst-case relative error at 8 bits: 2^-9 + 2^-11 ≈ **0.24 % (~0.0035 stops)**.
3. Same MED / zigzag / DEFLATE outer path.

## Measured sizes

Synthetic photo-like 2048×1365 (gradient + edges + fine grain), M6, release-equivalent test:

| Encoding | File size |
|---|---|
| **`log-med-zigzag-deflate/v1` (default)** | **~0.75 MB** |
| `f16q-med-zigzag-deflate/v1` (8-bit mantissa) | ~0.83 MB |

Earlier measurements on the owner's 44 MP Panasonic RW2s with the legacy codec at 2048 px were
**5.40 – 7.69 MB**. The lossy default is designed to land in the **1–3 MB** band on that class
of content (CI asserts `< 3 MB` on the synthetic stand-in and that lossy beats legacy there).

| Long edge (legacy, real RW2s) | Preview size | File size (6 photos) | Encode | Decode (LibRaw AHD) |
|---|---|---|---|---|
| **2048 (default)** | 2048×1365 | **5.40 – 7.69 MB** | 170–270 ms | ~690 ms |
| 2560 | 2560×1706 | 8.34 – 11.84 MB | 275–400 ms | ~690 ms |

## Fidelity (tests)

`crates/latent-syncd/tests/consistency.rs::smart_preview_render_matches_full_resolution_render`
compares two renders of a 1600×1200 hue-sweep fixture at the same 400×300 output size, with
the same edits (neutral; +1.3 EV with WB; −2 EV with contrast/saturation; crop):
- the decoded `.lsp` (default lossy encoding);
- the full-resolution working image.

Pass criterion: mean difference **< 0.25 levels**, worst **≤ 8 levels** (same band as the
legacy 8-bit-mantissa path; saturated near-black hues remain the worst case).

Unit tests in `latent-smartpreview` pin soft-log invertibility, relative-error bounds, size
vs legacy on a 2048×1365 stand-in, corruption detection, and dual-encoding readback.

## Limitations (known, documented)

- **Resolution.** 2048 px covers fit-to-screen viewing and moderate zoom. It is not enough for critical focus checks or large crops of a 44 MP frame, and phone exports are labelled as preview resolution.
- **Lossy midtones.** Default log quantisation is ~0.5 % relative (~1/128 stop). Prefer `force_v1` + `mantissa_bits = 10` when a bit-exact half-float proxy is required.
- **Baked-in decode choices.** Demosaic algorithm, highlight clipping (`highlight = 0`) and the camera's as-shot white balance come from the Mac decode. WB edits are relative adaptations on top of that (decision 0005).
- **Regeneration.** If the decoder, working space, or default encoding changes, previews must be regenerated: `produced_by`, `working_space_version`, and `encoding` record what made each one, and a new `preview_hash` makes devices download the new file automatically.
- No embedded thumbnail. The phone renders thumbnails from the proxy, about 30 ms each.
