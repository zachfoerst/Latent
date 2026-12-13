# Decision record 0001 — working space, decoder hand-off and display transform

Status: **adopted for phase 1**, with the replacements listed at the end queued in the backlog.
Date: 2026-12-11.

Spec §5 proposes ACEScg (AP1, D60) as the initial scene-linear working space and asks that the
choice be validated through real image tests before locking. This record states exactly what was
built, what was measured, and what is deliberately simple.

---

## The pipeline as implemented

```
RAW file
  │  LibRaw 0.22.3: open_file, unpack, dcraw_process with
  │      output_color = 4 (ProPhoto RGB), output_bps = 16,
  │      gamm = {1.0, 1.0} (linear), no_auto_bright = 1,
  │      use_camera_wb = 1, use_camera_matrix = 1, user_qual = 3 (AHD), highlight = 0 (clip)
  │  → black level subtracted, recorded white balance applied, camera matrix applied,
  │    real demosaic run. Output: linear 16-bit ProPhoto RGB, sensor saturation = 1.0.
  ▼
linear ProPhoto RGB (D50)
  │  prophoto_to_acescg() = XYZ→AP1 · Bradford(D50→D60) · ProPhoto→XYZ(D50)
  │  (one f32 3×3 multiply per pixel; matrices derived from published primaries)
  ▼
scene-linear ACEScg (AP1, D60)      ← the working space; values may exceed [0,1]
  │  Latent Neutral Display Transform v1:
  │    gain = 2^exposure_stops / reference_white
  │    luminance-based highlight shoulder (exponential, C1 at the knee, asymptote 1.0)
  │    per-channel clamp to [0,1] — the only deliberate clip in the pipeline
  ▼
display-linear AP1
  │  Little CMS 2: linear-AP1 profile (built in memory) → display ICC profile,
  │  relative colorimetric + black point compensation, 16-bit in / 8-bit out, banded
  ▼
display-referred 8-bit RGB
```

## Decisions and why

### 1. ACEScg as the working space — adopted, and validated by measurement
AP1 primaries `(0.713, 0.293)`, `(0.165, 0.830)`, `(0.128, 0.044)` with the ACES "D60" white
`(0.9526461, 1.0, 1.0088252)`. Two traps were found and are now pinned by tests:

- **AP1 ≠ AP0.** AP0 (ACES2065-1) primaries are `(0.7347, 0.2653)`, `(0.0, 1.0)`,
  `(0.0001, −0.0001)`. Using them produces a matrix that still round-trips and still maps white
  to white, so most sanity checks pass while every colour is wrong. The first version of this
  code made exactly that mistake; `ap1_and_ap0_are_distinct_primary_sets` now fails if it
  happens again.
- **The ACES white's Y is 1.0, not 1.0018.** Some tables list `(0.95265, 1.00180, 1.00880)`.
  With Y = 1.0018 the derived matrix scales every colour by that factor and AP1's luma
  coefficients stop summing to 1, which breaks neutrality. `luma_coefficients_are_the_y_row_and_sum_to_one`
  catches it.

Matrices are *derived* from primaries and white points via `rgb_to_xyz_from_primaries`, then
checked against published constant matrices to 1e-6 — so a transcription error fails a test
instead of tinting photographs.

### 2. ProPhoto as the decoder hand-off space, treated as D50
LibRaw's `dcraw_process` can emit several spaces; ProPhoto is the widest standard one, so nothing
visible clips before the working space. The white point matters:

- The published ROMM→XYZ matrix has row sums `(0.96430, 1.00000, 0.82510)`, which is D50's
  chromaticity `(0.3457, 0.3585)` — not D65's. Deriving the matrix with D65 produces a visibly
  wrong result.
- This was then **confirmed by measurement**, not by reading specifications: decoding one fixture
  with `output_color = 4` (ProPhoto) and again with `output_color = 5` (XYZ) and comparing through
  `prophoto_to_xyz()` agrees to within 16-bit quantisation *only* when the XYZ side is adapted
  D65→D50 first. That cross-check is
  `prophoto_output_converted_by_latent_matches_the_decoders_own_xyz_output`.

### 3. `no_auto_bright = 1`, and Latent owns exposure normalisation
With automatic brightening on, the decoder's output depends on the image histogram, so the same
file renders differently after an unrelated change and caches cannot be trusted. With it off,
sensor saturation maps to 1.0 deterministically — and a normally exposed photograph then has its
18% grey near 0.02, far too dark to display.

Phase 1 therefore derives a **reference white** from the image: the 99.5th percentile of scene
luminance, computed on a strided sample of at most ~1M pixels, and reported in every render
report (`reference_white 0.929403 (auto)`). The percentile arithmetic is integer-based because a
floating-point target (`1.0 - 0.995 = 0.005000000000000004`) made a 50-out-of-10000-pixel bright
tail fall through to the dark majority in testing.

This is an *auto exposure*, and it is labelled as one. The exposure control in the next milestone
overrides it rather than fighting it, and `ExposureMode::Fixed` always bypasses it for tests and
benchmarks.

### 4. The tone curve is luminance-based and deliberately minimal
`Latent Neutral Display Transform v1`: linear below 0.75 display-referred, then
`s + k(1 − e^(−(x−s)/k))` with `k = 1 − s`, applied by scaling RGB with `tone(Y)/Y` so hue and
saturation ratios survive highlight roll-off. It is C1 at the knee, strictly monotonic until f32
precision saturates at 1.0, and never exceeds 1.0 — so a neutral over-bright value rolls off
instead of clipping, and the clip counter only fires for genuinely out-of-gamut channels.

What it is **not**: a filmic look, a gamut map, or an ACES RRT/ODT. Spec §5 says ACEScg "is not
itself a finished photographic look or a display profile", so the tone curve and the colour
management are separate stages with separate names in the render report.

### 5. Colour management is Little CMS, against the real panel
The display transform builds a linear-AP1 profile in memory (via `cmsCreateRGBProfile` with one
tone curve **per channel** — passing a single curve is type-compatible C but reads past the end of
it, which is how this was first found: as a segfault) and transforms to the ICC profile macOS
reports for the main display, read in `DisplayProfile.mm`. If no profile is available, Latent
uses lcms2's built-in sRGB and every report, status line and UI label says *fallback*.

Measured validation of the whole chain: an 18%-grey fixture renders to **sRGB (118, 118, 118)**,
the textbook encoding of 0.18 scene grey. See `README.md`.

### 6. The display path is banded and 16-bit, and the report says when intent cannot matter
Measured on 48 MP: a whole-image float→u8 Little CMS transform took **3.07 s** and forced a
576 MB intermediate (3.65 s total, 2.30 GiB peak RSS). Banded 256-row processing with 16-bit
input runs lcms2's optimised integer path: **0.47 s** for tone+transform, 0.95 s total, 1.64 GiB
peak. Pixels are asserted identical to the single-pass float result within one 8-bit level.

Separately, with matrix/TRC profiles on both sides Little CMS resolves *every* render intent to
the same matrix. Rather than offering a control that silently does nothing, the render report
carries an `intent_note` derived from inspecting the destination profile's tag table for
AToB/BToA entries.

## What is knowingly wrong or missing

- Saturated colours outside the destination gamut are clipped per channel (backlog P2-4).
- LibRaw's 16-bit output quantises scene light at the sensor's own precision; true float HDR
  preservation from raw sensor data (spec §5's "avoid premature clipping" in the strictest sense)
  is not implemented. The working space itself does preserve out-of-range values — measured
  `scene-linear range before tone map: [-0.091348, 1.137343]` on the hue-sweep fixture.
- Highlights at or above sensor saturation are clipped by the decoder before Latent sees them
  (`highlight = 0`). LibRaw's reconstruction modes invent highlight colour and are deliberately
  not enabled silently.
- The display profile is read once, for the main screen (backlog P2-6).

## Replacement plan

P2-4 replaces stages 3-4 with an ACES RRT/ODT plus gamut mapping; P2-5 replaces the CPU banded
loop with tiled GPU rendering; P2-2 makes the reference white the default value of the exposure
control. None of these require changing the decoder hand-off or the working space, which is the
point of having chosen them now.
