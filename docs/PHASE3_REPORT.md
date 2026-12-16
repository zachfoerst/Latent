# Phase 3 (0.1 mobile) — report

Date: 2026-12-11. Branch: `zachfoerst/latent-mobile`, which builds on the local phase 1 branch
`zachfoerst/latent-foundation` (`e3b59b1`). It contains local commits only: nothing was pushed,
no PR was opened, and nothing was posted.

The work ran on the same machine as phase 1: Apple M6, 24 GB, macOS 27.2.1, with
Xcode 27.2 (27B52), the iOS 27.2 simulator and Rust 1.100.0 (Homebrew for macOS, rustup for iOS).

## Commands

```sh
cargo test --release --workspace                  # 212 tests (176 phase 1 + 36 phase 3)
cargo test -p latent-sync                         # the sync/pairing end-to-end suite
cargo test --release -p latent-syncd -- --nocapture   # desktop/mobile consistency measurements
cargo build --release -p latent-syncd             # Mac endpoint
./ios/build-rust.sh && (cd ios && xcodegen generate)
xcodebuild -project ios/Latent.xcodeproj -scheme Latent -configuration Debug \
  -destination 'generic/platform=iOS Simulator' -derivedDataPath ios/DerivedData build
```

Run and install instructions, signing and physical-device steps are in `ios/README.md`.

## Real today

Everything below is built, tested, and was run on the owner's real RW2 files.

- **Shared Rust core on iOS.** `latent-edit`, `latent-smartpreview`, `latent-sync` and `latent-mobile` cross-compile to `aarch64-apple-ios` and `aarch64-apple-ios-sim`. They are packaged as `LatentCore.xcframework` behind a 19-function versioned C ABI. LibRaw, Little CMS and Qt are not linked on the device (decision 0002).
- **Smart previews.** These are real scene-linear ACEScg half-float proxies made with the desktop's own LibRaw decode, with the full-resolution reference white. For six 44 MP Panasonic RW2s: 2048×1365 previews of **5.4–7.7 MB**, about 0.7 s decode plus 0.2 s encode each on the Mac (decision 0003).
- **SwiftUI app**:
  - library grid of rendered thumbnails;
  - editor with Light (exposure, contrast), Color (temperature, tint, saturation) and Crop (draggable rectangle, aspect presets);
  - press-and-hold before/after, double-tap a slider label to reset it, Reset all;
  - edits persisted in the phone's SQLite and queued in the durable outbox in the same transaction;
  - JPEG export labelled as preview resolution (file name, embedded description, export sheet), sRGB profile embedded;
  - conflict banner with Keep Mac / Keep iPhone;
  - sync status bar.
- **Secure LAN pairing**:
  - Bonjour advertisement on the Mac, `NWBrowser` on the phone, manual address fallback;
  - Noise XX encryption with mutual key authentication;
  - 6-digit code derived from the handshake, typed on the Mac (`latent-syncd approve <request-id> <code>`);
  - Mac key pinned on the phone;
  - device key in the iOS Keychain;
  - revocation effective on the next request;
  - LAN-only peer filter, no port forwarding (decision 0004).
- **Two-way sync**:
  - stable asset ids (catalog `PhotoId`), revisions, random 128-bit op ids;
  - durable outbox, idempotent retries, per-field merge with preserved conflicts and full revision history;
  - resumable, hash-verified preview transfer.
- **Simulator walkthrough performed**:
  1. paired the iPhone 17 simulator with `latent-syncd serve` by typing the displayed code;
  2. 6 previews downloaded and rendered;
  3. a phone edit (+0.7 EV, temp +20, contrast +15, sat +10, crop) arrived on the Mac as revision 3 with the iPhone's device id as origin;
  4. a Mac edit (tint −25) arrived on the phone;
  5. `latent-syncd render-full` rendered the synced edit from the original RAW at 7337×4346 (the cropped size) in 6.7 s with 1.86 GB peak RSS.

### Test output (summary)

```
cargo test --release --workspace → TOTAL passed 212, failed 0
latent-edit 13 · latent-smartpreview 5 · latent-sync 3 unit + 12 end-to-end · latent-mobile 1 (C ABI) · latent-syncd 2
ios_output_encoding_matches_little_cms_srgb: ev +0 worst 1 level (mean 0.0021); ev +1 worst 1 (0.0014); ev -1.5 worst 1 (0.0028)
smart_preview_render_matches_full_resolution_render: mean 0.028–0.043 levels, worst 1–6 levels
```

The end-to-end tests cover:
- duplicates and a lost ack (retry with no double apply);
- an interrupted preview transfer combined with an app kill (resume, fetching only the missing bytes, then hash check);
- app kill with pending edits;
- clock skew of −3, +5 and +10 years (identical outcome);
- reconnects without duplication;
- same-field conflicts preserved on both sides, independent fields merged;
- wrong pairing code, revoked device, impostor Mac, protocol version mismatch.

### Screenshots

These show the owner's photos, which are not redistributable, so they are **not committed**:

- `/private/tmp/claude-501/-Volumes-Models-Orca-home-orca-workspaces-Latent-latent-mobile/46e890ba-dc3d-4503-a008-dacb6dc9ced1/scratchpad/screenshots/ios-pairing-code.png`
- `/private/tmp/claude-501/-Volumes-Models-Orca-home-orca-workspaces-Latent-latent-mobile/46e890ba-dc3d-4503-a008-dacb6dc9ced1/scratchpad/screenshots/ios-library.png`
- `/private/tmp/claude-501/-Volumes-Models-Orca-home-orca-workspaces-Latent-latent-mobile/46e890ba-dc3d-4503-a008-dacb6dc9ced1/scratchpad/screenshots/ios-editor-synced-edit.png`

## Open at the phase-3 milestone

The subsequent desktop integration completed Qt display, Mac Kelvin labels and full-resolution JPEG/TIFF export of synced edits. [Desktop integration report](PHASE2_REPORT.md)

- **No physical-iPhone run.** It needs the owner's Apple ID or team for signing (steps in `ios/README.md`). Phone render times have been measured only in the simulator: 68 ms for the first full-screen render including the preview decode, 6–8 ms for re-renders.
- **The Qt desktop does not show synced edits yet.** Phase 2 owns desktop editing. Synced edits live in `sync.sqlite` and are visible and editable through `latent-syncd` (`edits`, `edit`, `render`, `render-full`). Full-resolution **JPEG/TIFF** export of synced edits depends on phase 2's exporter; `render-full` writes PNG.
- **Kelvin labels.** Temperature is a relative (mired) offset until `cam_mul` is exposed (P3-6).
- Smart previews are larger than ideal at 5–8 MB (P3-7 follow-up). GPU EditKernel+ACES is on Mac and iOS via wgpu/Metal with CPU fallback (P3-8). Keychain Mac key (P3-9), Qt Phone Sync (P3-5), and background sync / multi-Mac registry (P3-11) are done.

## Decisions

- `docs/decisions/0002-ios-core.md`: rustup for iOS targets; C ABI over UniFFI; no LibRaw or LCMS on device; CPU reference first.
- `docs/decisions/0003-smart-preview-format.md`: `.lsp` v1 with f16 and an 8-bit mantissa, MED/zigzag/deflate; 2048 px default.
- `docs/decisions/0004-sync-and-pairing.md`: Noise XX, code typed on the Mac, per-field revision merge, outbox.
- `docs/decisions/0005-edit-params-v1.md`: the edit model, and **the list the desktop phase 2 branch must reconcile**.

## What phase 2 must reconcile

The full list is in decision 0005. In short:
1. Adopt `latent-edit/v1` names, units, ranges and defaults, or map to them losslessly. New fields mean v2.
2. Render desktop edits through `latent_edit::EditKernel` (then Little CMS), or the mobile and desktop looks will differ. This matters most for WB, which is a working-space Bradford adaptation, not LibRaw camera-space multipliers.
3. Write desktop edits for shared photos through `ServerStore::apply_local_edit`, or migrate the sync tables into the catalog behind the same API. Undo/redo creates revisions and never rewrites them.
4. Keep `PhotoId` stable, and keep exposure 0 meaning the full-image auto reference white.
5. Shared-crate changes made here:
   - the `lcms` feature in `latent-color` (default on);
   - new workspace members and pinned dependencies;
   - `.gitignore`;
   - `THIRD_PARTY_LICENSES.md`.

   Nothing else in `desktop/`, render, catalog, app or capi was touched.

## Blockers

None for the build. The physical-device run needs the owner's signing team.

## Next tasks

1. Owner: install on an iPhone (`ios/README.md`). Pair it on the same Wi-Fi, then run the offline-edit and reconnect walkthrough on hardware.
2. Merge with phase 2 and do the 0005 reconciliation. Show synced edits in Qt and export JPEG/TIFF from the synced params (P3-5, P3-10). Then run the matched-profile comparison (spec acceptance step 6).
3. Expose `cam_mul` → Kelvin labels (P3-6). Lossy smart-preview codec (P3-7).
4. Measure render latency and memory on a physical iPhone. Decide on GPU (P3-8).
