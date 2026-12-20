# Latent for iPhone (0.1)

This is a SwiftUI app over the shared Rust core (`crates/latent-mobile` → `LatentCore.xcframework`, ABI v5).
With it you can:
- browse, search, filter, and sort the smart previews your Mac shares;
- cull photos with star ratings, color labels, and pick/reject flags (synced two-way);
- edit exposure, temperature (with Kelvin labels when camera WB data is available), tint, contrast, saturation and crop offline, with persisted undo/redo, pinch-to-zoom, hold-to-compare, and interactive before/after split view;
- apply the five built-in develop presets, and copy/paste adjustments between photos (destination crop is kept);
- view full EXIF, smart-preview, and ACES 1.3.1 pipeline metadata in the Photo Info sheet;
- sync both ways over your local network with automatic Bonjour IP recovery;
- export preview-resolution JPEGs in sRGB or Display P3 (Share or Save to Photos).

Design records: `docs/decisions/0002`–`0005`.

## Requirements (as built and tested)

| | Version |
|---|---|
| macOS | 27.2.1 on Apple silicon |
| Xcode | **27.2 (27B52)**, iOS 27.2 SDK and simulator runtime |
| Deployment target | iOS 17.0, iPhone only, arm64 |
| Rust | 1.100.0 through **rustup** (`brew install rustup`; Homebrew's `rust` has no iOS std) |
| XcodeGen | 2.49.0 (`brew install xcodegen`) |

One-time setup:

```sh
brew install rustup xcodegen
/opt/homebrew/opt/rustup/bin/rustup toolchain install 1.100.0 --profile minimal \
    --target aarch64-apple-ios --target aarch64-apple-ios-sim
```

## Build and run in the simulator

```sh
./ios/build-rust.sh                      # → ios/build/LatentCore.xcframework (device + simulator)
(cd ios && xcodegen generate)            # → ios/Latent.xcodeproj (generated, not committed)
xcodebuild -project ios/Latent.xcodeproj -scheme Latent -configuration Debug \
  -destination 'generic/platform=iOS Simulator' -derivedDataPath ios/DerivedData build
```

Run **one** simulator:

```sh
xcrun simctl list devices booted         # reuse or shut down anything already running
xcrun simctl boot "iPhone 17"
xcrun simctl install booted ios/DerivedData/Build/Products/Debug-iphonesimulator/Latent.app
xcrun simctl launch booted app.latent.mobile
# …when finished:
xcrun simctl shutdown all
```

Or open `ios/Latent.xcodeproj` in Xcode and press Run.

## The Mac side

```sh
cargo build --release -p latent-syncd
B=./target/release/latent-syncd
$B import ~/Pictures/SomeShoot           # add originals to the catalog (read-only)
$B share-all                             # build 2048 px smart previews and share them
$B serve                                 # LAN endpoint + Bonjour; Ctrl-C to stop
# Then, in a second terminal:
$B approve 17 476353                     # use the request ID and code shown on the iPhone
$B devices | revoke <id> | edits <asset> | edit <asset> exposure=0.5 | conflicts | render-full <asset> -o out.png
```

The first `serve` may trigger the macOS firewall prompt for incoming connections. Allow it
for local networks.

## Install on a physical iPhone

1. Apple ID. A free Apple ID gives 7-day provisioning, which is fine for testing. A paid
   developer account gives 1-year provisioning and TestFlight.
2. On the iPhone: Settings → Privacy & Security → **Developer Mode** → on, then restart.
   Connect by USB, or pair over Wi-Fi in Xcode's Devices window.
3. `./ios/build-rust.sh && (cd ios && xcodegen generate)`, then open `ios/Latent.xcodeproj`.
4. Target **Latent** → Signing & Capabilities:
   - tick *Automatically manage signing*;
   - choose your **Team**;
   - if Xcode says `app.latent.mobile` is taken, change the bundle identifier to something
     unique, e.g. `com.<you>.latent`. To make it permanent, set `DEVELOPMENT_TEAM` and
     `PRODUCT_BUNDLE_IDENTIFIER` in `ios/project.yml`.
5. Select your iPhone as the run destination and press Run. On first launch with a free
   account, trust the developer: Settings → General → VPN & Device Management.
6. When asked, allow **Local Network** access; Bonjour discovery and sync need it. The Mac
   and the iPhone must be on the same Wi-Fi/LAN. Nothing goes through the internet.

## DEBUG-only automation hooks

These are compiled only in Debug builds and used to drive the simulator from scripts. They
call the same model methods as the UI. They cannot bypass approval: pairing still needs
`latent-syncd approve <request-id> <code>` on the Mac.

| Launch argument | Effect |
|---|---|
| `-LatentPairAddress 127.0.0.1:47811` | opens the pairing sheet and starts pairing with that address |
| `-LatentOpenFirst YES` / `-LatentOpenAsset <id-prefix>` | opens the editor on that asset once its preview is downloaded |
| `-LatentApplyEdit '{"exposure":0.7,…}'` | commits those `latent-edit/v1` params through `AppModel.commit` (persist + outbox + sync) before opening |

## Known limitations (0.1)

- Rendering prefers wgpu/Metal EditKernel+ACES with CPU fallback; on-device timings are still a P3-4 measurement.
- Exports are limited to the smart preview's resolution and labelled as such in the file
  name (`…_latent_preview_2048x1365.jpg`), the embedded description and the UI.
- Sync runs every 20 s in the foreground (and 1.5 s after an edit), plus `BGAppRefreshTask` /
  brief background flush when leaving with a non-empty outbox. The OS controls refresh timing.
- One Mac is active for sync; previously paired Macs stay in a Known Macs list and can be
  reactivated when the outbox is empty (or after discarding unsent edits).
