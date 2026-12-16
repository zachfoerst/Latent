# Decision record 0002: the Rust core on iOS (FFI, native libraries, GPU)

Status: **adopted for 0.1 mobile.** Date: 2026-12-11. Spike results were measured on this
machine: Apple M6, macOS 27.2.1, Xcode 27.2 (27B52), iOS 27.2 simulator (iPhone 17),
Rust 1.100.0.

## 1. Toolchain: rustup next to Homebrew rust

Homebrew's `rust` formula ships the macOS standard library only. `rustc --print sysroot`
lists `aarch64-apple-darwin` and nothing else, so it cannot build for iOS. The fix was:

```sh
brew install rustup                      # keg-only: does not shadow Homebrew's cargo
/opt/homebrew/opt/rustup/bin/rustup toolchain install 1.100.0 --profile minimal \
    --target aarch64-apple-ios --target aarch64-apple-ios-sim
```

`ios/build-rust.sh` runs `rustup run 1.100.0 cargo …`, using the same compiler version as
the desktop build. Desktop builds keep using Homebrew's cargo as before.

**Pitfall found and fixed.** The workspace's release profile uses `lto = "thin"`. For a
staticlib that leaves LLVM bitcode in the `.a`. Rust's LLVM (23.1) is newer than the LLVM in
Xcode's linker, so `ld` reports "Not an int attribute" and skips every object, and the link
fails with every `latent_m_*` symbol undefined. The iOS build sets `CARGO_PROFILE_RELEASE_LTO=false`
and `-C embed-bitcode=no` through environment variables, so the shared `Cargo.toml` profile
stays unchanged. The simulator slice is arm64 only (`EXCLUDED_ARCHS[sdk=iphonesimulator*] = x86_64`).

## 2. FFI: a hand-written, versioned C ABI (not UniFFI)

`crates/latent-mobile` exports 19 `extern "C"` functions, mirrored by hand in
`ios/LatentCore/include/latent_mobile.h`, plus `LATENT_M_ABI_VERSION`, which the app checks
at launch.

| Option | Verdict |
|---|---|
| **Hand-written C ABI + JSON for structured values** | **Chosen.** Same pattern as `latent-capi` on the desktop (decision `qt.md`), so there is one style of boundary to audit. The surface is small: opaque handles, C strings, one pixel struct. It needs no code generator and no extra runtime crate, and the licence inventory stays short. Structured data (asset lists, conflicts, reports, `latent-edit/v1` params) crosses the boundary as JSON whose shapes are the Rust `Serialize` types, so adding a field does not change the ABI. |
| UniFFI | Rejected for 0.1. It would generate Swift bindings automatically, but it adds a build-time code generator, a runtime scaffolding crate and a generated Swift file to keep in sync, all to save about 150 lines of Swift for a 19-function surface. Revisit if the surface grows past ~50 entry points or callbacks become necessary. |
| swift-bridge / cxx | Rejected for the same reasons, and they are less mature for Swift. |

Safety rules are the same as on the desktop:
- `catch_unwind` around every entry point.
- Explicit ownership: `latent_m_string_free` and `latent_m_image_free`.
- No Rust type crosses the boundary.
- The handle is thread-safe: one SQLite connection behind a mutex for UI queries and edits. `latent_m_sync` opens its own connection so a long sync never blocks the editor, and renders run outside every lock.

## 3. LibRaw and Little CMS on the device: not needed

- **LibRaw is not linked on iOS.** The phone never decodes a RAW. It edits the
  scene-linear smart preview the Mac produced with the desktop's own decode
  (decision 0003). This removes an LGPL/CDDL C++ library from the iOS app and saves
  the work of cross-compiling it. When phone-side RAW decoding is wanted (backlog
  P6, e.g. RAWs imported on the phone), LibRaw can be added behind the same
  `latent-raw` shim.
- **Little CMS is not linked on iOS.** The phone needs only the working-space matrices, the Bradford CAT and the tone curve, which are pure Rust in `latent-color`. That crate now has a default-on `lcms` cargo feature, and `latent-edit` depends on it with `default-features = false`; this is the only change to a shared crate. Output encoding to sRGB / Display P3 is a matrix plus the sRGB transfer curve. For matrix/TRC profiles this is mathematically the transform Little CMS performs, because Bradford adaptations through the D50 PCS compose exactly. It is **measured**: `crates/latent-syncd/tests/consistency.rs::ios_output_encoding_matches_little_cms_srgb` renders a hue-sweep fixture both ways at three exposures. Worst difference: 1 level of 255. Mean: 0.001–0.003.
- The rendered CGImage is tagged sRGB, and iOS colour-manages it to the panel. Exported JPEGs embed the sRGB profile through ImageIO.

## 4. GPU (wgpu/Metal) with CPU reference fallback (P3-8)

The phone prefers the **same fused EditKernel + ACES WGSL compute pass** as the Mac
(`latent-gpu`, Metal backend via wgpu), after a CPU box-filter resample of the crop.
Display encoding (AP1 → sRGB / Display P3 matrix + OETF) stays on the CPU so it matches
the LCMS-free mobile path. If no adapter is available, or the GPU dispatch fails, the
phone falls back to the full CPU reference (`latent_edit::render`).

`latent_m_status_json` reports `"gpu": true` when the process-wide renderer initialised.
Parity is covered by `gpu_edit_kernel_matches_cpu_within_one_level` (≤1 level of 255).

Earlier CPU-only timings (iOS 27.2 simulator on M6, 2048×1365 preview → ≈1179×786):
- **68 ms** first render including `.lsp` decode; **6–8 ms** later slider re-renders.
On-device GPU timings on a physical iPhone remain a P3-4 measurement.
