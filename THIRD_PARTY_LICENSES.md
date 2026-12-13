# Third-party licences

Every third-party component Latent uses, its version, its licence as published by its
maintainers, and **how it is linked** — because the linking model is what determines the
obligations (spec section 3: "Pin dependencies and maintain a third-party license inventory").

Versions are the ones this milestone was built and tested with. Rust crate versions are pinned
exactly in the root `Cargo.toml` (`=` requirements) and reproduced in `Cargo.lock`; native
library versions come from the Homebrew bottles installed on the build machine and are printed
by `latent version` and `latent diagnostics` at runtime.

Last audited: 2026-12-11, against the crates.io API for crate licence strings and
`brew info --json=v2` for formula licences.

---

## Native libraries (not Rust crates)

| Component | Version | Licence | How linked | Notes |
|---|---|---|---|---|
| **LibRaw** | 0.22.3 | LGPL-2.1-only **OR** CDDL-1.0 (dual) | **Dynamic** (`libraw.25.dylib`) | The RAW decoder. Dual-licensed; Latent relies on the LGPL terms, which dynamic linking satisfies without releasing Latent's source. See `docs/decisions/qt.md` §"LibRaw". |
| **Little CMS 2** | 2.19 (linked; `LCMS_VERSION` 2190) | MIT | **Dynamic** (`liblcms2.2.dylib`) | Colour management. MIT imposes only attribution, satisfied here and in this file. |
| **SQLite** | 3.55.0 | Public domain | **Static** (compiled from source by `libsqlite3-sys` 0.41.0) | Public domain carries no conditions. Bundled so the catalog never depends on a system SQLite version. |
| **Qt 6 (qtbase)** | 6.12.1 | (LGPL-3.0-only OR GPL-2.0-only OR GPL-3.0-only) AND (GPL-3.0-only WITH Qt-GPL-exception-1.0) AND BSD-3-Clause AND GFDL-1.3-no-invariants-only | **Dynamic** (frameworks from Homebrew) | Desktop UI only. The Rust core never links Qt. See `docs/decisions/qt.md`. |
| libomp | 5.0 (Homebrew) | Apache-2.0 WITH LLVM-exception | Dynamic, **transitively via LibRaw** | Not linked by Latent directly. |
| libjpeg-turbo | 8.3.2 (Homebrew) | BSD-3-Clause-style (IJG) | Dynamic, **transitively via LibRaw** | Not linked by Latent directly. |
| zlib | 1.2.12 (macOS system) | Zlib | Dynamic, transitively via LibRaw and via `flate2`'s optional path | macOS system library. |
| Apple frameworks (AppKit, Cocoa, Foundation, CoreGraphics, Security, SystemConfiguration, IOKit, ImageIO, Metal, OpenGL) | macOS SDK | Apple SDK licence | Dynamic (system) | Used only by the desktop shell, mostly via Qt; `DisplayProfile.mm` calls AppKit/CoreGraphics directly to read the panel's ICC profile. |

**Attribution required by the MIT/ISC-family licences above:**
Little CMS 2 — Copyright (c) 1998-2024 Marti Maria Saguer and contributors, MIT licence.
jpeg-encoder — carries code derived from the Independent JPEG Group's library; the IJG licence
requires this acknowledgement, which is recorded here and in the crate manifest.

---

## Rust crates — linked into shipped binaries

| Crate | Version | Licence | Used by | How |
|---|---|---|---|---|
| `blake3` | 1.8.9 | CC0-1.0 OR Apache-2.0 OR Apache-2.0 WITH LLVM-exception | latent-core, latent-catalog, latent-meta | static (rlib) |
| `thiserror` | 2.0.21 | MIT OR Apache-2.0 | latent-core | static |
| `rusqlite` | 0.44.0 | MIT | latent-catalog | static |
| `libsqlite3-sys` | 0.41.0 | MIT (bundles SQLite, public domain) | latent-catalog | static; compiles SQLite from source |
| `png` | 0.18.1 | MIT OR Apache-2.0 | latent-cli | static; PNG *writing* only |
| `jpeg-encoder` | 0.7.1 | (MIT OR Apache-2.0) AND IJG | latent-render | static; JPEG *writing* only (export and rendered thumbnails) |
| `flate2` | 1.1.11 | MIT OR Apache-2.0 | latent-cli (via `png`) | static; pure-Rust backend (`miniz_oxide`), no system zlib |
| `miniz_oxide` | 0.8.9 / 0.9.1 | MIT OR Zlib OR Apache-2.0 | latent-cli (via `flate2`) | static |
| `fdeflate` | 0.3.7 | MIT OR Apache-2.0 | latent-cli (via `png`) | static |
| `crc32fast` | 1.5.6 | MIT OR Apache-2.0 | latent-cli (via `flate2`) | static |
| `adler2` | 2.0.1 | 0BSD OR MIT OR Apache-2.0 | latent-cli (via `miniz_oxide`) | static |
| `simd-adler32` | 0.3.10 | MIT | latent-cli (via `miniz_oxide`/`fdeflate`) | static |
| `cfg-if` | 1.0.5 | MIT OR Apache-2.0 | several | static |
| `bitflags` | 2.13.2 | MIT OR Apache-2.0 | latent-cli (via `png`) | static |
| `smallvec` | 1.16.6 | MIT OR Apache-2.0 | latent-catalog (via `rusqlite`) | static |
| `fallible-iterator` | 0.3.0 | MIT OR Apache-2.0 | latent-catalog (via `rusqlite`) | static |
| `fallible-streaming-iterator` | 0.1.9 | MIT OR Apache-2.0 | latent-catalog (via `rusqlite`) | static |
| `arrayvec` | 0.7.9 | MIT OR Apache-2.0 | latent-core (via `blake3`) | static |
| `constant_time_eq` | 0.6.2 | CC0-1.0 OR MIT-0 OR Apache-2.0 | latent-core (via `blake3`) | static |

## Rust crates — dev-dependencies, never linked into a shipped binary

| Crate | Version | Licence | Purpose |
|---|---|---|---|
| `jpeg-decoder` | 0.3.2 | MIT OR Apache-2.0 | latent-app tests: decodes exported JPEGs with an independent decoder so export tests verify pixels rather than trusting the encoder that wrote them |

### Added in phase 3 (mobile + sync; all pure Rust, linked statically into `latent-mobile` for iOS and into `latent-syncd`)

| Crate | Version | Licence | Used by | How |
|---|---|---|---|---|
| `snow` | 0.10.3 | Apache-2.0 OR MIT | latent-sync | static; Noise protocol (features: curve25519, chacha20poly1305, blake2, getrandom) |
| `curve25519-dalek` | 5.1.0 | BSD-3-Clause | latent-sync (via `snow`) | static; **BSD-3: reproduce copyright notice in shipped app** |
| `subtle` | 2.6.1 | BSD-3-Clause | latent-sync (via crypto crates) | static; **BSD-3: reproduce copyright notice** |
| `chacha20poly1305` / `chacha20` / `poly1305` | 0.11.0 / 0.10.2 / 0.9.1 | Apache-2.0 OR MIT | latent-sync (via `snow`) | static |
| `blake2` | 0.11.0 | MIT OR Apache-2.0 | latent-sync (via `snow`) | static |
| `aead`, `cipher`, `digest`, `crypto-common`, `universal-hash`, `inout`, `block-buffer`, `hybrid-array`, `ctutils`, `cmov`, `typenum` | see Cargo.lock | MIT OR Apache-2.0 | latent-sync (RustCrypto support crates) | static |
| `getrandom` | 0.4.4 | MIT OR Apache-2.0 | latent-sync | static; OS CSPRNG (SecRandomCopyBytes on Apple) |
| `serde` / `serde_derive` / `serde_core` | 1.0.230 | MIT OR Apache-2.0 | latent-edit, latent-sync, latent-smartpreview | static (derive is a build-time proc macro) |
| `serde_json` | 1.0.157 | MIT OR Apache-2.0 | latent-edit, latent-sync, latent-smartpreview | static |
| `itoa`, `memchr`, `zmij` | see Cargo.lock | MIT OR Apache-2.0 / MIT | via `serde_json` | static |
| `miniz_oxide` | 0.9.1 | MIT OR Zlib OR Apache-2.0 | latent-smartpreview | static; smart-preview payload DEFLATE |

### Added in phase 2 metadata depth (P2-10; pure Rust, linked statically)

| Crate | Version | Licence | Used by | How |
|---|---|---|---|---|
| `quick-xml` | 0.40.1 | MIT | latent-meta | static; XMP packet/sidecar read and rewrite |
| `memchr` | 2.8.4 | MIT OR Apache-2.0 | latent-meta (via `quick-xml`; also via `serde_json`) | static |

The iOS app additionally links only Apple system frameworks (SwiftUI, Network, ImageIO,
Security). Bonjour on the Mac uses `dns_sd.h` from libSystem. No LibRaw, Little CMS or Qt
code is linked into the iOS build (`latent-color` is built with `default-features = false`).

## Rust crates — build-time only, never linked into a shipped binary

| Crate | Version | Licence | Purpose |
|---|---|---|---|
| `cc` | 1.13.0 | MIT OR Apache-2.0 | Compiles the LibRaw C++ shim and the lcms2 C shim |
| `pkg-config` | 0.3.34 | MIT OR Apache-2.0 | Locates LibRaw and Little CMS at build time |
| `proc-macro2` | 1.0.107 | MIT OR Apache-2.0 | Macro expansion for `thiserror-impl` |
| `quote` | 1.0.47 | MIT OR Apache-2.0 | Macro expansion for `thiserror-impl` |
| `syn` | 3.0.10 | MIT OR Apache-2.0 | Macro expansion for `thiserror-impl` |
| `thiserror-impl` | 2.0.21 | MIT OR Apache-2.0 | Derives `Error` impls at compile time |
| `unicode-ident` | 1.0.27 | (MIT OR Apache-2.0) AND Unicode-3.0 | Identifier checks inside `syn` |
| `rustversion` | 1.0.23 | MIT OR Apache-2.0 | Feature detection inside `thiserror-impl` |
| `shlex` | 2.0.1 | MIT OR Apache-2.0 | Argument splitting inside `cc` |
| `find-msvc-tools` | 0.1.17 | MIT OR Apache-2.0 | Toolchain discovery inside `cc` (unused on macOS) |
| `vcpkg` | 0.2.15 | MIT OR Apache-2.0 | Windows discovery inside `libsqlite3-sys` (unused on macOS) |

## Deliberately absent

- **No generated bindings crate** (no `bindgen`, no `cxx`, no `cxx-qt`, no `qmetaobject`).
  The two native shims (`crates/latent-raw/cpp/latent_raw_shim.cpp`,
  `crates/latent-color/cpp/latent_cms_shim.c`) are hand-written C/C++ owned by Latent, and
  `desktop/include/latent.h` is a hand-maintained mirror of `latent-capi`'s `#[repr(C)]`
  types, checked at startup by `latent_abi_version()`. This keeps the licence surface small
  and the FFI auditable; see `docs/decisions/qt.md`.
- **No date/time crate.** The catalog stores Unix seconds; the CLI formats them with a
  self-contained civil-date conversion.
- **No RNG / UUID crate.** Photo IDs are deterministic BLAKE3 derivations
  (`crates/latent-core/src/id.rs`), which also makes import idempotent.
- **No image-decoding crate in shipped binaries.** Embedded previews are handed to Qt as JPEG
  bytes; Latent never decodes them itself. The one decoder in the tree (`jpeg-decoder`) is a
  dev-dependency used only by tests.

## Obligations summary

- **LGPL (LibRaw, Qt):** satisfied by dynamic linking plus this inventory. Users can replace
  the dylib/framework with a modified one of the same ABI. If Latent is ever distributed as a
  signed macOS app, the Qt LGPL additionally requires that the user be able to relink against a
  modified Qt; that is a distribution-model decision recorded in `docs/decisions/qt.md` and is
  not triggered by local, unshipped builds.
- **MIT / Apache-2.0 / BSD / 0BSD / CC0 family:** attribution preserved in this file and in the
  crate manifests; licence texts ship with the crates in `~/.cargo/registry`.
- **Public domain (SQLite):** no conditions.
- **Nothing here is legal advice.** This inventory is an engineering record; a distribution
  decision should be reviewed against the actual licence texts.
