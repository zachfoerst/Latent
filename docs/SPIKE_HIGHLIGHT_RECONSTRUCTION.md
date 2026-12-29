# Spike: RAW-domain highlight reconstruction

Date: 2026-12-29. Branch `zachfoerst/highlight-recovery-spike`. Experimental, off by default.

## Where values are clipped today

1. **Sensor saturation.** Unavoidable. On these files every channel tops out at raw code 16383.
2. **LibRaw's white-balance scaling (`highlight = 0`).** The avoidable loss. Every channel is cut at
   the level where the least amplified one (green) saturates, although red stays valid to 2.1-2.2x
   that level and blue to 1.6-1.8x. Set by the default in `crates/latent-raw/src/decode.rs`.
3. **LibRaw's 16-bit ProPhoto output.** Out-of-gamut negatives and anything above 65535 are cut.
4. **`DisplayTransform::clamp_display`.** The intended final clamp; it clips 0 samples in the default render of these files.

The float working space keeps values above 1.0, but step 2 means almost none reach it. The
requirement is in `docs/SPEC.md` section 5 ("avoid premature clipping"), not section 6.

## What the spike adds

- `crates/latent-raw/src/highlight.rs`: the reconstruction, run on the Bayer mosaic between white
  balance and demosaic through LibRaw's step callback. CLI: `latent render --highlight raw`.
- `roll_off_highlights` in `crates/latent-color/src/tone.rs`: a soft roll-off ahead of the ACES
  curve, driven by negative Highlights when `--soft-highlights` is given. CPU only.
- `latent highlight-spike <file>...`: the measurements below (`crates/latent-render/src/highlight_spike.rs`).
- Two existing bugs fixed because they blocked testing: the render cache key ignored the highlight
  mode, and the CLI ignored negative values (`--highlights -80`, `--exposure -1`).

Default renders of all six files are byte-identical to the base commit.

## Results on the six test files

Colour error is a*b* distance at equal luminance. "Before" is today's default decode.

| File | Pixels with 1 / 2 / 3 channels saturated | Valid R+B photosites cut today | Pixels at 16-bit ceiling | Colour error vs unsaturated neighbours, 1-2 channels lost | Same, LibRaw `reconstruct:5` | Pixels compared |
|---|---|---|---|---|---|---|
| P1022703 | 595,784 / 27,232 / 82,424 | 289,642 | 596,556 → 0 | 6.81 → 3.95 | 5.69 | 154,824 |
| P1022746 | 84 / 128 / 0 | 20,266 | 89,360 → 0 | 54.57 → 8.78 | 37.81 | 212 |
| P1022758 | 584 / 436 / 152 | 220 | 566 → 1 | 26.44 → 30.48 | 31.94 | 8 |
| P1022766 | 36,360 / 30,220 / 15,808 | 21,776 | 74,966 → 0 | 17.49 → 8.29 | 13.63 | 35,352 |
| P1022771 | 100,528 / 52,920 / 17,904 | 61,898 | 165,760 → 0 | 16.29 → 5.20 | 11.37 | 126,780 |
| P1022779 | 9,824,872 / 9,224 / 48 | 4,192,090 | 6,234,993 → 0 | 8.89 → 0.97 | 1.56 | 730,060 |

Reconstruction cannot reduce the first column: that light was never recorded. The neighbour comparison
covers only pixels close enough to an unsaturated highlight, and is partly circular because the method
borrows neighbour colour. The held-out test is the stronger evidence: the file is decoded as if the
sensor saturated at 0.7 or 0.5 of its real level, then compared with what it really measured. Cells
are colour error before → after; luminance error in stops before → after.

| File | 0.7, one channel lost | 0.5, one lost | 0.5, two lost | Pixels (0.5, two) |
|---|---|---|---|---|
| P1022703 | 5.61 → 1.06; 0.184 → 0.020 | 5.54 → 4.25; 0.439 → 0.069 | 5.93 → 5.40; 0.813 → 0.081 | 1,101,356 |
| P1022746 | 5.85 → 1.63; 0.225 → 0.027 | 6.88 → 5.50; 0.391 → 0.086 | 5.75 → 2.20; 0.802 → 0.043 | 628,624 |
| P1022758 | 1.41 → 0.58; 0.088 → 0.013 | 1.93 → 1.00; 0.350 → 0.019 | 1.33 → 0.96; 0.731 → 0.018 | 313,024 |
| P1022766 | 12.47 → 3.17; 0.190 → 0.053 | 14.54 → 4.54; 0.311 → 0.075 | 28.54 → 5.64; 0.810 → 0.106 | 5,788 |
| P1022771 | 15.96 → 1.85; 0.266 → 0.031 | 17.69 → 3.00; 0.375 → 0.049 | 28.42 → 2.88; 0.834 → 0.065 | 52,292 |
| P1022779 | 10.10 → 1.17; 0.293 → 0.021 | 6.15 → 3.25; 0.454 → 0.058 | 10.49 → 3.24; 0.790 → 0.067 | 4,564,988 |

Decode time on P1022779, one run each with nothing else of ours running: 0.64 s default, 0.69 s with reconstruction.

## Where the flag applies

`--highlight <mode>` has one meaning everywhere, defaults to `clip`, and is not stored.

| Program | Paths |
|---|---|
| `latent` | render, export, batch-export, recipes, import thumbnails, bench, compare, baseline, `info --decode` |
| `latent-syncd` | import thumbnails, share, share-all, render-full |
| Desktop app (`Latent --highlight raw`) | interactive and full renders, exports, comparisons, import thumbnails, sharing |

Things to know:

- Thumbnails and smart previews already made keep their mode. Share a photo again to replace its
  smart preview. The iPhone app and `latent-syncd render` draw whatever the smart preview holds.
- Camera-embedded previews are not Latent renders, so the flag does not affect them.
- The import option that verifies files can be decoded keeps the default, so an unsupported sensor
  layout is not reported as a damaged file.
- `demosaic-bench` compares fixed modes and ignores the flag.
- `--soft-highlights` is unchanged: `latent render`, `bench`, `compare` and `baseline` only.

Default output was compared with commit 9c7fa6f on the six test files (CLI render at full and half
size, 16-bit TIFF export, smart preview, `render-full`, and both desktop render sizes): 42 of 42
byte-identical, ignoring the creation time in exported ICC profiles. With `raw`, all 42 changed.

## What did not work

- **The soft roll-off is not better than the existing Highlights slider.** On the P1022779 sky at
  Highlights -80, tonal variation (standard deviation of 8-bit green) is 3.6 with it and 7.1 with the
  existing slider; reconstruction alone gives 5.9 and today's default 3.3. ACES already has a shoulder.
- **Areas with all three channels lost are not recovered.** They become smooth neutral white. Their
  colour error against neighbours is about the same as today, and worse on P1022779 (48 pixels).
- **The first version failed on P1022703** with two channels lost (colour error 15.3, against 5.9 for
  plain clipping). Using repaired one-channel pixels as colour evidence fixed it (5.4), but that change
  was tuned on these six files.
- **P1022758** has only 8 comparable pixels and its neighbour error rose (26.4 to 30.5); too few to mean anything.

## Limits

- Bayer only. Other sensors return an error in this mode. One camera model tested.
- Samples are stored about 4x darker in LibRaw's 16-bit buffers to make headroom, so roughly one
  output code per raw code. Effect on deep shadows not measured.
- The GPU path has no soft roll-off; those renders run on the CPU and the report says so.

## Licensing

No code or constants from another RAW engine. LibRaw is still only linked, through its public
callback API, under its existing LGPL-2.1/CDDL-1.0 terms. No new dependency.

## Recommendation

Take the reconstruction forward and drop the soft roll-off. Before making it the default: test more
cameras and saturated coloured lights, and measure shadow precision. All six test files are from one
camera, so files from others are still needed.

## Backing out

Revert the spike commit. To keep only the bug fixes, keep the changes to `Args::parse` and `render_cache_key`.
