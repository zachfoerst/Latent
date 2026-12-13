# Decision record — Qt / Rust desktop shell

Status: **spike complete, approach chosen, working build shipped in phase 1.**
Date: 2026-12-11. Qt 6.12.1 (Homebrew `qtbase`), Apple clang 21, CMake 4.5.1, Ninja 1.13.2.

There was **no blocker**. Qt installed from Homebrew, the shell compiled first try after two
API corrections, and the running app is captured in `docs/screenshots/`. This record exists
because the specification asked for the spike to be *documented*, including the licensing
consequences, and because the binding choice is one of the open decisions in spec §14.

---

## What was evaluated

| Approach | Verdict | Why |
|---|---|---|
| **cxx-qt** (KDAB) | Rejected for phase 1 | Requires CMake + Qt + a code-generation build step, and pulls the Rust side into QObject subclassing. Strong for QML-heavy apps; our UI is Widgets-shaped and the generated-bridge build adds a second build system on top of the one we already have. Revisit if the UI moves to QML. |
| **qmetaobject-rs** | Rejected | Stagnant maintenance and Qt6 support that is not clearly current. Not a foundation to build a product's UI on. |
| **Qt C++ shell calling a Rust C ABI** | **Chosen** | The specification already mandates a "narrow, versioned FFI interface" for sharing the Rust core with iOS (spec §3). Using the same interface for the desktop means one boundary to audit, one set of semantics across platforms, and no Qt types inside the imaging core — which is exactly the "keep imaging logic separate from UI and transport" rule in spec §3. |

The chosen split is:

```
Qt Widgets (C++)  ──latent.h──▶  latent-capi (Rust staticlib, C ABI)  ─▶  latent-app  ─▶  render/catalog/colour/decoder
        ▲
        └── DisplayProfile.mm (Objective-C++, AppKit) reads the panel's ICC profile
```

`desktop/include/latent.h` is a hand-maintained mirror of `latent-capi`'s `#[repr(C)]` types.
That duplication is deliberate (no `cbindgen`/`bindgen` in the dependency tree, see
`THIRD_PARTY_LICENSES.md` §"Deliberately absent") and is guarded at startup: the shell compares
`latent_abi_version()` against the `LATENT_ABI_VERSION` it was compiled with and refuses to run
on a mismatch. Struct layouts are additionally pinned by
`crates/latent-raw/src/ffi.rs::layout_sanity`.

## Why the C ABI is safe here

- Every entry point runs inside `catch_unwind`; a Rust panic becomes `LATENT_PANIC` plus a
  message rather than undefined behaviour unwinding into C++.
- No Rust type crosses the boundary: opaque handles, plain scalars, fixed char arrays.
- Ownership is explicit and documented per function; borrowed pixel pointers stay valid until
  the owning handle is freed, and the shell deep-copies into `QImage` immediately.
- Rendering runs on a background thread through `QtConcurrent`, and the worker opens **its own**
  `Library` handle, because a handle owns a SQLite connection and an lcms transform, neither of
  which may be shared across threads. The UI thread never blocks on a decode (spec §6).

## Qt licence implications (the part the specification asked for)

Qt is available under a commercial licence or under the LGPL v3 / GPL v2 / GPL v3 (with the Qt
GPL exception for some components). What Latent does, and what that obliges:

1. **Dynamic linking only.** The shell links Qt frameworks dynamically from Homebrew
   (`otool -L` shows `QtWidgets`, `QtGui`, `QtCore`, `QtConcurrent` as dylibs). No Qt code is
   statically linked into Latent, and no Qt headers are included by any Rust crate. Under LGPL v3
   this preserves the user's ability to swap in a modified Qt of the same ABI.
2. **Qt is confined to `desktop/`.** The Rust core (`latent-capi` and below) contains no Qt
   symbols and does not link Qt. The core is therefore usable by a differently-licensed or
   closed consumer (the iOS app, a future MCP server) without dragging Qt's terms along.
3. **Not combined with Qt's own code.** Latent's UI is original C++; we do not modify Qt, do not
   link Qt private headers, and do not use QML files derived from Qt examples.
4. **Distribution is the decision point, not development.** Local, unshipped builds trigger no
   LGPL obligations beyond keeping this record. If Latent is ever *distributed* (including as a
   signed, notarised macOS app), LGPL v3 additionally requires:
   - the ability for the recipient to relink against a modified Qt (for an app bundle this means
     shipping the Qt frameworks as separate, replaceable dylibs rather than merging them, and not
     code-signing in a way that prevents replacement),
   - providing the object files or source needed to relink the Latent side,
   - conveying the LGPL text and this notice.
   Those are packaging decisions for the distribution milestone; they are recorded here so they
   are not discovered late. A commercial Qt licence removes them and is a business decision the
   owner has not made (spec §14 lists the distribution/licensing model as undecided).
5. **GFDL-1.3 and BSD-3-Clause components inside Qt** apply to Qt's own documentation and a few
   modules; Latent uses only Widgets/Gui/Core/Concurrent and ships no Qt documentation.

**Bottom line:** the current configuration (dynamic linking, Qt confined to the shell, original
UI code) is compatible with shipping under Qt's LGPL without purchasing a commercial licence,
*provided* the distribution packaging keeps Qt replaceable. Nothing in phase 1 forecloses buying a
commercial Qt licence later.

## The same analysis for LibRaw, which is also LGPL

LibRaw 0.22.3 is dual-licensed **LGPL-2.1-only OR CDDL-1.0**. Latent links it **dynamically**
(`libraw.25.dylib`) and includes only its public headers inside the `latent-raw` shim. The same
replaceability reasoning as Qt applies; LGPL 2.1's relinking requirement is satisfied by dynamic
linking plus shipping this inventory. The CDDL option is available as a fallback if a future
distribution model makes LGPL 2.1 awkward.

## What the spike proved about Qt itself on this platform

- Qt 6.12.1 from Homebrew works on macOS 27.x / Apple Silicon with Apple clang 21.
- Only `qtbase` is needed (Widgets, Gui, Core, Concurrent). The umbrella `qt` formula pulls 38
  additional modules including QtWebEngine; we deliberately depend on `qtbase` alone, which keeps
  the install and the licence surface small.
- `QImage::Format_RGB888` accepts the core's tightly packed RGB888 buffers directly, so there is
  no per-pixel marshalling on the UI side.
- The one platform-specific call (reading the panel's ICC profile) is isolated in
  `desktop/src/DisplayProfile.mm`, keeping the rest of the shell free of AppKit so a future
  Windows port has a single file to replace (spec §3).

## Revisit triggers

- If the UI moves to QML or needs Qt Quick controls, re-evaluate **cxx-qt** — its QObject-from-Rust
  model pays off there and not in Widgets.
- If a distribution model makes LGPL relinking impractical, evaluate a commercial Qt licence
  before changing any code; the architecture does not need to change either way.
