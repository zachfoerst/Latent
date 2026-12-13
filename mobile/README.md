# Latent Mobile (Cross-Platform Flutter + Rust Core)

Custom matte darkroom UI built directly on Flutter's rendering engine (Impeller/Metal on iOS, Vulkan on Android) with **zero OS Liquid Glass, zero SwiftUI, and zero Material chrome**, talking directly to the shared Rust core (`crates/latent-mobile`, ABI v2) via `dart:ffi`.

## Architecture

- **Shared Rust core (`crates/latent-mobile`)**: `latent-edit` (ACES 1.3.1 RRT/ODT), `latent-smartpreview` (`.lsp` v1 with `as_shot_kelvin`), `latent-sync` (Noise XX LAN sync, two-way culling metadata, durable outbox, persisted phone undo/redo).
- **Dart FFI (`lib/core/rust_ffi.dart`)**: calls `latent_m_*` C ABI symbols directly (`DynamicLibrary.process()` on iOS, `DynamicLibrary.open('liblatent_mobile.so')` on Android) with renders and sync running in background Dart isolates.
- **Thin OS platform channel (`latent/platform`)**:
  - iOS ([AppDelegate.swift](ios/Runner/AppDelegate.swift)): Keychain identity, `NWBrowser` Bonjour, `ImageIO` ICC-tagged JPEG export (sRGB / Display P3), Share sheet, Save to Photos.
  - Android ([MainActivity.kt](android/app/src/main/kotlin/app/latent/latent_mobile/MainActivity.kt)): SharedPreferences/Keystore identity, `NsdManager` mDNS, `Bitmap` ICC JPEG export (sRGB / Display P3), `Intent.ACTION_SEND`, `MediaStore`.
- **Custom Darkroom UI (`lib/ui/`)**: pure `WidgetsApp` with bespoke matte surfaces (`#08090B` / `#111317` / `#181B21`), 1px hairlines, tungsten-amber accents (`#E5A93B`), custom-painted `PrecisionRulerSlider` with haptic zero-detent, L-bracket `CropOverlayWidget`, draggable `SplitCompareOverlay`, and matte bottom drawers.

## Build & Run (iOS)

```sh
./ios/build-rust.sh                      # builds Rust core and syncs static libs to mobile/ios/LatentCore/
cd mobile
flutter pub get
flutter build ios --simulator --debug    # or: flutter run
```

## Build (Android)

Install `cargo-ndk` and the Android NDK targets (`aarch64-linux-android`), then build `liblatent_mobile.so` into `mobile/android/app/src/main/jniLibs/arm64-v8a/liblatent_mobile.so`:

```sh
cargo ndk -t arm64-v8a -o mobile/android/app/src/main/jniLibs build -p latent-mobile --release
cd mobile
flutter build apk --debug
```
