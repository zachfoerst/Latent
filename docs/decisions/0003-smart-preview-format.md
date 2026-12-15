# Decision record 0003: smart preview format (`.lsp`)

Status: **adopted for 0.1; v2 lossy default (P3-7).** Date: 2026-12-11 (v1); 2026-12-14 (v2). Code: `crates/latent-smartpreview`.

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

New shares write the **v2 lossy** payload by default. Set `LATENT_SMARTPREVIEW_FORCE_V1=1` (or
`SourceInfo::force_v1`) to emit the near-lossless v1 payload for comparison tests. Decoders
always accept both encodings; unknown encodings are refused (`Error::Unsupported`).

## Container

```
"LATENTSP" | u32 version=1 | u32 M | M bytes JSON metadata | u64 P | P bytes payload
```

The metadata records:
- asset id, preview and source dimensions;
- working-space name and version;
- `reference_white` and `scene_range` (min/max of the **reconstructed** proxy);
- source file name and BLAKE3 content hash;
- camera, lens, ISO, shutter, aperture, focal length, capture time;
- the decoder report string (`produced_by`);
- encoding-specific fields (`mantissa_bits` for v1; `log_steps_per_stop`, `detail_qstep`,
  `dwt_levels` for v2);
- `payload_blake3`, which is the BLAKE3 of the reconstructed little-endian f16 interleaved RGB,
  checked on every read.

Unknown container versions or encodings are refused (`Error::Unsupported`), never guessed.
Truncation, size mismatches and hash mismatches are detected (tests in the crate).

---

## Payload `f16q-med-zigzag-deflate/v1` (near-lossless; still decoded)

1. IEEE binary16 (half float): ~30 stops of range, negative values preserved (demosaic ringing and out-of-gamut colours stay unclipped), values > 1 preserved.
2. The mantissa is rounded from 10 to **8 bits**. Worst-case relative error is 2^-9 + 2^-11 ≈ **0.24 % (~0.0035 stops)**, independent of brightness. A +5 EV shadow push therefore keeps the same 0.24 % relative precision, which is the property an 8-bit gamma JPEG lacks. `mantissa_bits = 10` gives lossless half floats.
3. RGB planes are coded separately with the JPEG-LS/LOCO-I MED predictor. Residuals are taken mod 2^16 and zigzag-mapped, then split into high and low byte planes.
4. The byte planes are DEFLATE-compressed at level 6 with pure-Rust `miniz_oxide`.

### Measured on real files (v1)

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

### Fidelity (v1)

`smart_preview_v1_render_matches_full_resolution_render` compares two renders of a 1600×1200
hue-sweep fixture at the same 400×300 output size, with the same edits (neutral; +1.3 EV with
WB; −2 EV with contrast/saturation; crop):
- the decoded `.lsp`;
- the full-resolution working image.

Results: mean difference **0.03–0.04 levels**, worst **1–6 levels**. The worst case is a
saturated hue whose smallest channel is close to zero after the WB matrix. There, mantissa
rounding of the large channels lands where sRGB's slope near black is steepest.

---

## Payload `log2q-haar-deflate/v1` (lossy default, P3-7)

Identifier: `log2q-haar-deflate/v1` (`ENCODING_V2`). Container version stays **1**; only the
metadata `encoding` string changes.

### Pipeline

1. **Signed log₂ domain.** Each scene-linear sample maps to a signed i16:
   `q = sign(v) · round((log2(|v|) − LOG_MIN) × steps_per_stop)`, with `LOG_MIN = −28` and a
   44-stop span (up to 2^16). Default `steps_per_stop = 48` → **1/48 stop ≈ 0.021 stops**
   of quantiser grain (≈ 1.4 % relative) before the transform. **Sign is preserved** so demosaic
   ringing (small negatives) survives, matching v1's behaviour for that case.
2. **Integer Haar DWT.** Separable lifting; default request is **5 levels**, capped so the LL
   band stays ≥16 px on each side; edge replication pads to a multiple of 2^levels.
3. **Detail handling.** Default `detail_qstep = 1` keeps the Haar **reversible** (loss is the
   log quantiser + a small finest-HH deadzone of ±2 log steps). Setting `detail_qstep ≥ 2`
   enables band-wise quantisation (finest LH/HL ×2, HH ×4) for smaller files at the cost of
   saturated chroma edges — metadata records the chosen value.
4. **Entropy coding.** LL is MED-predicted + zigzag; each HL/LH/HH sub-band is packed as raw
   zigzagged i16 in Mallat order (zeros cluster for DEFLATE). Pure-Rust `miniz_oxide` level 6.
5. **Integrity.** `payload_blake3` hashes the reconstructed f16 RGB (same contract as v1).

Defaults are constants in `latent-smartpreview`
(`DEFAULT_LOG_STEPS_PER_STOP`, `DEFAULT_DETAIL_QSTEP`, `DEFAULT_DWT_LEVELS`) and are also
stored in metadata so any build that knows the encoding string can decode exactly.

### Precision (v2)

| Metric | Typical | Worst (documented bound in tests) |
|---|---|---|
| Scene-linear stop error (synthetic midtones) | **~0.02–0.05 stops** | **< 0.40 stops** on high-frequency sine fixtures |
| Log quantiser alone | 1/48 stop ≈ 0.021 stops | same |
| Display-referred vs full-res (hue-sweep, 400 px) | mean **~0.14–0.22** 8-bit levels | worst **11–15** levels (test ceiling mean&lt;0.5, worst≤16) |

The stop-error test is `encode_decode_v2_round_trips_with_bounded_stop_error`. The
display-referred check is `smart_preview_render_matches_full_resolution_render` (default v2)
in `crates/latent-syncd/tests/consistency.rs`; v1 keeps its own tighter test.

### Size (v2)

| Content | Long edge | v1 size | v2 size |
|---|---|---|---|
| Synthetic photographic tone + soft chroma (unit test) | 2048×1365 | ~1.57 MB | **~1.22 MB** (~22 % smaller) |
| Owner 44 MP RW2 (v1 table above) | 2048 | 5.4–7.7 MB | **target 1–3 MB** — re-measure on a share pass; if above band, raise `detail_qstep` (metadata-carried) or add chroma decorrelation in a follow-up |

Default settings favour fidelity over the aggressive end of the size target. The log/Haar path
is in place and already smaller than v1 on structured content; hitting 1–3 MB on noisy 44 MP
RW2s may need a second quantiser/chroma pass. Pure-Rust only — no new C codec dependency.

### Fidelity vs full-res render (v2)

Same hue-sweep / edit matrix as v1. Tolerances are looser than v1 (`mean < 0.5`, `worst ≤ 16`
8-bit levels) because log quantisation is coarser than an 8-bit mantissa near pathological
saturated hues. Phone viewing at fit-to-screen remains the design point; critical 1:1 focus
checks were already out of scope for 2048 px proxies.

---

## Limitations (known, documented)

- **Resolution.** 2048 px covers fit-to-screen viewing and moderate zoom. It is not enough for critical focus checks or large crops of a 44 MP frame, and phone exports are labelled as preview resolution.
- **Size.** v1 was 5–8 MB per 44 MP photo at 2048 px. v2 (P3-7) is the default lossy log/Haar path; synthetic content is ~22 % smaller than v1 at matched resolution. Re-measure on real RW2; a second pass (stronger `detail_qstep` or chroma decorrelation) may still be needed for a firm 1–3 MB band.
- **Baked-in decode choices.** Demosaic algorithm, highlight clipping (`highlight = 0`) and the camera's as-shot white balance come from the Mac decode. WB edits are relative adaptations on top of that (decision 0005). They are not a re-run of LibRaw's camera-space WB, so very large WB moves can differ slightly from a future camera-space desktop implementation.
- **Regeneration.** If the decoder or working space changes, previews must be regenerated: `produced_by` and `working_space_version` record what made each one, and a new `preview_hash` makes devices download the new file automatically. Switching the default encoding (v1 → v2) likewise changes `preview_hash` and triggers a re-download.
- No embedded thumbnail. The phone renders thumbnails from the proxy, about 30 ms each.
