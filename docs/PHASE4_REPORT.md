# Phase 4 (quality and workflow) — report

Date: 2026-12-19. Local `main`, 10 commits ahead of `origin/main`. Nothing in this follow-up was pushed.

Hardware used for the engine and desktop builds: Apple M6, macOS 27.2 / Darwin 27.2.0. iOS verification used the iOS Simulator SDK installed with the local Xcode.

## Commands

```sh
cargo test --workspace                         # 414 passed, 0 failed
./desktop/build.sh                             # Qt shell, C ABI 10
./ios/build-rust.sh && (cd ios && xcodegen generate)
xcodebuild -project ios/Latent.xcodeproj -scheme Latent -configuration Debug \
  -destination 'generic/platform=iOS Simulator' -derivedDataPath ios/DerivedData build
```

CLI smoke on generated DNG fixtures:

```sh
latent fixtures /tmp/latent-p4-ui/photos
latent import /tmp/latent-p4-ui/photos --catalog /tmp/latent-p4-ui/demo.latent --assets /tmp/latent-p4-ui/previews
latent --catalog /tmp/latent-p4-ui/demo.latent preset apply clean-daylight <id>
latent --catalog /tmp/latent-p4-ui/demo.latent batch-export web-srgb-2048 --dest /tmp/latent-p4-ui/export <id>
latent render <file> -o before.png --max-edge 256
latent render <file> -o after.png --max-edge 256 --preset clean-daylight
latent compare before.png after.png --side-by-side side.png --json
```

The Qt app launched offscreen against that fixture catalog (`C ABI 10` matched). Fixture originals were opened read-only.

## Real today

Phase 4 tools are in the shared Rust core and reachable from the CLI. This follow-up also wired the desktop shell and the practical iPhone surfaces.

- **P4-1 Demosaic and camera profiles.** LibRaw Bayer methods, highlight modes, camera-profile I/O, `latent demosaic-bench`, and `latent camera-audit`. Owner verification on real RW2/CR3/ORF/DNG samples is still open.
- **P4-2 Looks and tone.** `latent-edit/v2`: Neutral/Standard/Portrait/Vivid, highlights/shadows/whites/blacks, levels, luma/RGB curves, 8-band HSL, clarity, sharpening, noise reduction. Qt tabbed Adjustments dock and iOS editor tools.
- **P4-3 Optics.** Scene-linear distortion, CA, vignette, and defringe, plus built-in lens profiles. Qt Optics tab and iOS Optics tool.
- **P4-4 Presets and LUTs.** Five built-in presets, user preset library, `.cube`/`.3dl` parse with colour-space and domain checks, intensity blend. Catalog schema v9 stores per-photo LUT bindings. Desktop **Develop** menu applies/saves/imports presets and binds/clears LUTs. Catalogued preview, JPEG/TIFF, and recipe export apply the bound LUT. iPhone applies the built-in presets to smart-preview edits.
- **P4-5 Export recipes and batch.** Four built-in recipes covering profile, bit depth, resize, sharpening, watermark, naming, metadata, and conflict policy. CLI `latent recipe` / `latent batch-export`. Desktop **Export → Export with Recipe** and **Batch Export Selected**.
- **P4-6 Reference comparison.** Numeric metrics (max/mean error, RMSE, PSNR, SSIM, ΔE76), CLI `latent compare` / `latent baseline`. Desktop **Develop → Compare Before/After** and **Compare to Reference PNG** show a side-by-side PNG plus the metrics.
- **P5-1 start.** Virtual copies share the original RAW (`photos.copy_index`); snapshots store edit JSON and LUT bindings; copy/paste preserves the destination crop. Desktop Edit menu and iPhone copy/paste.

Catalog schema is v9. Desktop C ABI is 10. iPhone C ABI is 5.

## Verification notes

- `presets_luts_virtual_copies_snapshots_and_compare` in `crates/latent-app/tests/editing_and_export.rs` covers preset apply, LUT bind, snapshot restore, independent virtual-copy edits, and before/after compare.
- `latent-mobile` C ABI test applies `clean-daylight` without clobbering exposure or crop, then pastes contrast while keeping crop.
- Fixture batch export wrote `fixture-neutral-ramp_web.jpg` (512×384, 12,178 bytes) with recipe `web-srgb-2048`.
- Comparing identity vs `clean-daylight` on `fixture-neutral-ramp.dng` produced a non-zero side-by-side difference (max |Δ| 24 on that pair).

## Open at the phase-4 milestone

- **P4-1 real-camera verification** on the owner's six priority bodies. Synthetic DNGs do not prove proprietary RAW layouts. `latent camera-audit` still reports Panasonic S1R II and Canon PowerShot V1 as missing from LibRaw 0.22.3's camera table.
- **P3-4 physical iPhone + 16 GB Mac walkthrough** and Apple signing remain owner hardware tasks.
- iPhone LUT apply and recipe/batch export are Mac/CLI workflows: the phone edits smart previews and has no LibRaw decode path.
- CLI commands for virtual copies and snapshots are not written yet; the desktop shell and C ABI cover that workflow.
- Layers, masks, healing, tethered capture, and local AI remain P5 remainder.

## Next tasks

1. Owner: physical iPhone + 16 GB Mac acceptance (`P3-4`) and signing.
2. Owner: real RAW demosaic/profile verification (`P4-1`).
3. Continue P5: layers/masks, healing, and CLI virtual-copy/snapshot commands.
