# Decision record 0003: smart preview format (`.lsp` v1)

Status: **adopted for 0.1.** Date: 2026-12-11. Code: `crates/latent-smartpreview`.

## What it is

A smart preview is a **downsampled, scene-linear ACEScg image**. It is the same light the
desktop renderer starts from, taken after LibRaw demosaic + camera matrix and the conversion
to the working space, but *before* white balance edits, exposure, contrast, saturation, the
tone curve or any display encoding. It is not a JPEG and not display-referred. Spec §10 says
"ordinary baked JPEGs alone are insufficient"; this format follows that.

Production (Mac, `latent-syncd share`):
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
- `mantissa_bits`, and `payload_blake3`, which is checked on every read.

Unknown container versions or encodings are refused (`Error::Unsupported`), never guessed.
Truncation, size mismatches and hash mismatches are detected (tests in the crate).

## Payload `f16q-med-zigzag-deflate/v1`

1. IEEE binary16 (half float): ~30 stops of range, negative values preserved (demosaic ringing and out-of-gamut colours stay unclipped), values > 1 preserved.
2. The mantissa is rounded from 10 to **8 bits**. Worst-case relative error is 2^-9 + 2^-11 ≈ **0.24 % (~0.0035 stops)**, independent of brightness. A +5 EV shadow push therefore keeps the same 0.24 % relative precision, which is the property an 8-bit gamma JPEG lacks. `mantissa_bits = 10` gives lossless half floats.
3. RGB planes are coded separately with the JPEG-LS/LOCO-I MED predictor. Residuals are taken mod 2^16 and zigzag-mapped, then split into high and low byte planes.
4. The byte planes are DEFLATE-compressed at level 6 with pure-Rust `miniz_oxide`.

## Measured on real files

These are the owner's test shots, Panasonic RW2 from a 44 MP sensor (8152×5432 decoded),
encoded on the M6:

| Long edge | Preview size | File size (6 photos) | Encode | Decode (LibRaw AHD) |
|---|---|---|---|---|
| **2048 (default)** | 2048×1365 | **5.40 – 7.69 MB** | 170–270 ms | ~690 ms |
| 2560 | 2560×1706 | 8.34 – 11.84 MB | 275–400 ms | ~690 ms |

The alternatives were measured on the same files before choosing (2560 px):

| Variant | Size |
|---|---|
| lossless f16, row delta, byte split | 12.8 – 16.6 MB |
| 8-bit mantissa, left / average / MED predictor | 13.7 / 13.4 / 13.5 MB |
| 8-bit mantissa, MED + zigzag | 11.5 MB |
| …plus G, R−G, B−G channel decorrelation | 11.4 MB (≤1 %, not adopted) |
| 7-bit mantissa, MED + zigzag | 10.0 MB (precision cost not worth 13 %) |

Peak Mac memory while sharing six 44 MP files was 1.98 GB RSS, set by the full-resolution
decode.

## Fidelity (tests)

`crates/latent-syncd/tests/consistency.rs::smart_preview_render_matches_full_resolution_render`
compares two renders of a 1600×1200 hue-sweep fixture at the same 400×300 output size, with
the same edits (neutral; +1.3 EV with WB; −2 EV with contrast/saturation; crop):
- the decoded `.lsp`;
- the full-resolution working image.

Results: mean difference **0.03–0.04 levels**, worst **1–6 levels**. The worst case is a
saturated hue whose smallest channel is close to zero after the WB matrix. There, mantissa
rounding of the large channels lands where sRGB's slope near black is steepest.

## Limitations (known, documented)

- **Resolution.** 2048 px covers fit-to-screen viewing and moderate zoom. It is not enough for critical focus checks or large crops of a 44 MP frame, and phone exports are labelled as preview resolution.
- **Size.** 5–8 MB per 44 MP photo at 2048 px is larger than a lossy proxy would be. A lossy wavelet or transform codec on the log-encoded data would probably reach 1–3 MB; that is backlog P3-7.
- **Baked-in decode choices.** Demosaic algorithm, highlight clipping (`highlight = 0`) and the camera's as-shot white balance come from the Mac decode. WB edits are relative adaptations on top of that (decision 0005). They are not a re-run of LibRaw's camera-space WB, so very large WB moves can differ slightly from a future camera-space desktop implementation.
- **Regeneration.** If the decoder or working space changes, previews must be regenerated: `produced_by` and `working_space_version` record what made each one, and a new `preview_hash` makes devices download the new file automatically.
- No embedded thumbnail. The phone renders thumbnails from the proxy, about 30 ms each.
