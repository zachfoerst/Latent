# Decision record 0007 — the ACES display transform (P2-4)

Status: **adopted**. Date: 2026-12-11.
Supersedes stages 3–4 of [decision 0001](0001-working-space-and-display-transform.md)
(the `Latent Neutral Display Transform v1` shoulder). The decoder hand-off, the ACEScg
working space and the Little CMS colour management stage are unchanged, which is what
0001's "replacement plan" intended.

## What was built

`Latent ACES Display Transform v2`: a faithful Rust port, in `latent-color/src/aces.rs`,
of the Academy's published CTL transforms from `aces-dev` **v1.3.1**:

| Stage | Source transform | What it does |
|---|---|---|
| RRT | `RRT.a1.0.3` (`urn:ampas:aces:transformId:v1.5:RRT.a1.0.3`) | glow module, red modifier, global desaturation (0.96), c5 filmic spline per channel; scene ACES (AP0) → OCES |
| ODT front | `ODT.Academy.RGBmonitor_100nits_dim.a1.0.3` | c9 output spline, cinema white/black scaling (48 / 0.02 nits), dim-surround gamma (Y^0.9811 in xyY), ODT desaturation (0.93); OCES → display-referred linear AP1 |
| ODT tail | — | **delegated to Little CMS**: output matrix, D60→D65 Bradford adaptation and the display's transfer function, against the *real* display or export profile rather than an assumed one |

The working space stays ACEScg (AP1), so the pipeline is `AP1 → AP0 → RRT → OCES → AP1 →
ODT front → display-referred AP1 → Little CMS → device`. Every output path shares it:
the desktop detail view and grid, the JPEG/TIFF exporters, `latent-syncd render-full`,
and the phone's `EditKernel` (which already consumed `DisplayTransform` for its tone
stage). One curve, one look, everywhere — the spec's matched-appearance rule keeps
holding by construction, and the cross-path agreement tests still pin it.

## Why these exact transforms

- Backlog P2-4 asked for "an ACES RRT/ODT (or a documented equivalent)". Porting the
  official CTL — coefficients, knot points and all — is the version that needs no
  equivalence argument.
- The distributed RRT.a1.0.3 glow module is **per-pixel** (it keys on the pixel's own
  YC luminance proxy); the ten-tap spatial blur belongs to the pre-1.0 film look. So
  the whole port is per-pixel maths: no spatial pass, no tiling constraint, and the
  banded renderer is untouched.
- The dim-surround ODT (γ 0.9811) is included because it is part of the official sRGB
  ODT. Dropping it would be an undocumented deviation for a ~1% mid-tone effect.

## Fidelity, and the two documented deviations

1. **Non-finite input.** CTL leaves NaN/Inf undefined. `tone_pixel` sanitises once at
   the boundary: NaN and negatives → scene black, +inf → `HALF_MAX` (which the splines
   roll off to display white). Pinned by `non_finite_input_is_sanitised_not_propagated`.
2. **Where the final clamp happens.** The official ODT clamps in *device* RGB after its
   output matrix; Latent clamps in display-referred AP1 before Little CMS, because
   Little CMS owns the device conversion (and must, to honour arbitrary display
   profiles). The two differ only for colours far outside the destination gamut, where
   both paths clip; all of the ACES gamut handling proper (the desaturation matrices,
   the spline compression, the red modifier) runs identically before that point.

Everything else is the CTL, in f32 like the CTL, with the matrices derived from the
published primaries (per the crate's standing rule) rather than transcribed.

## Validation

- **Independent transcription cross-check.** A pure-Python f32 transcription of the same
  CTL files (kept outside Git with the other validation artifacts) produced 33 reference
  vectors — neutral ramp, AP1 primaries, over-range channels, negatives, skin/sky tones
  and 12 pseudo-random triplets — capturing both the OCES intermediate and the final
  display-referred output. `rust_port_matches_the_python_ctl_transcription` pins the Rust
  port to them within float noise (1e-4 + 1e-5 relative).
- **CTL ground truth independent of both transcriptions:** the spline knot points from
  the published parameter tables — `c5(0.18) = 4.8`, `c9(c5(0.18)) = 4.8`,
  `c9(c5(0.18·2^6.5)) = 48 = CINEMA_WHITE`, `c5(0.18·2^18) = 10000` — plus monotonicity
  over 22 orders of magnitude, neutrality of neutrals, and the published AP0↔AP1
  matrices to 2e-6.
- **A real transcription bug was caught by this process:** the first Python draft
  returned Z instead of Y from `XYZ_2_xyY`, which collapsed saturated reds to black;
  the knot and vector checks made it obvious before any Rust was written.

## The look changes — deliberately

These are the Academy's design points, measured and now pinned by tests:

| Anchor | v1 (neutral) | v2 (ACES) |
|---|---|---|
| Scene 0.18 mid grey → display linear | 0.18 | **0.1041** |
| Same, sRGB 8-bit (the old "118" golden test) | 118 | **91** |
| Scene 1.0 diffuse white → display linear | ~0.93 (shoulder) | **0.6243** |
| Scene blue at 2× saturation | clipped (counted) | **0.777, no clip** |
| Scene 100× white | 1.0 (asymptote) | **1.049 → clamped, counted** |

Consequences to state plainly:

- **Mid-tones sit ~0.8 stops below the old colorimetric render**, and further below the
  camera's styled JPEG (the phase-1 addendum measured that gap). ACES holds highlight
  headroom instead: diffuse white lands at 62%, leaving room above it. The exposure
  control (±5 stops, already shipped) is the intended way to place the mid-tone; a
  default-exposure shift was considered and rejected because it would break the
  documented meaning of exposure 0 ("the auto reference white maps to scene 1.0").
- **Gamut clipping is now rare.** The v1 curve clipped any channel above display white
  (the hue-sweep fixture's saturated primaries, 0.015% of samples on the owner's S1R II
  files); v2's desaturation and splines bring scene values of ~2× saturation back in
  range, and the clip counter only fires for genuinely extreme light (~50× the
  reference white) or AP1-outside colours. The counter keeps its meaning: it still
  counts what the pipeline could not represent.
- **Highlights roll off with the ACES hue/saturation behaviour**, including the red
  modifier's pivot at deep reds — the filmic look the backlog item existed for.

## Performance

Measured on the reference Mac (M6, 24 GB), 44.3 MP Panasonic RW2, release build,
full-quality render: *(filled in by the validation run — see the report section in
PHASE2_REPORT.md)*.

The port costs more per pixel than the v1 shoulder (two spline evaluations per channel
plus the RRT helpers, all f32). It runs inside the existing banded loop, so memory is
unchanged. If the measurement shows an unacceptable regression for interactive use, the
fix belongs in P2-5 (GPU), not in approximating the curve — but the numbers below decide
that, not this paragraph.

## Cache and compatibility notes

- Cached *latent-render* thumbnails in existing catalogs were baked with v1 and will
  keep the old look until `latent cache clear` re-renders them. Camera-embedded
  previews are unaffected (they are the camera's own pixels).
- Smart previews store **scene-linear** data and carry `working_space_version`, which
  is unchanged (`latent-working/v1`): previews remain valid; only the display transform
  that consumes them changed, and phones re-render with their own copy of the curve.
- `DisplayTransform` lost its `shoulder_start` field. It is not serialized anywhere
  (`latent-edit/v1` stores edit parameters, not tone parameters), so no data migration
  is needed; render reports simply no longer print a shoulder value.

## Open items moved to the backlog

- Output devices beyond the sRGB ODT front: the P3-D65 and Rec2020 ODTs differ only in
  their tail (which Little CMS already handles), but HDR (PQ/HLG) ODTs would need real
  work — parked under P2-3/P6.
- The v1 curve is gone, not selectable. If a "neutral/colorimetric" look is ever
  wanted, it returns as a *look* (P4-2), not as the display transform.
- LibRaw highlight *reconstruction* modes (invent highlight colour from unsaturated
  channels) remain deliberately off (0001); the RRT roll-off reduces the need, and the
  interaction stays documented in P4-1.
