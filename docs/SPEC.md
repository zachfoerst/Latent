# Latent — Development Specification

(Owner's project overview, received 2026-12-10. Verbatim copy.)

**Working product name:** Latent (provisional; applies to the desktop and mobile applications). Final branding and trademark clearance are deferred.

## 1. Product vision
Build a professional, offline-first photo editor combining Capture One's desktop image quality, editing and culling workflow with Lightroom's mobile editing and synchronization convenience. The user owns their original photographs and chooses their storage location. AI is an optional tool, not the product's primary identity. No mandatory accounts, cloud storage, internet connection, subscription or AI credits for core functionality. Accounts and optional cloud services are deferred.

**Instruction to coding agent:** Start implementing version 0.1, not the entire roadmap. Deliver runnable builds incrementally. Inspect the existing repository before choosing scaffolding; if empty, establish the architecture below. Document setup, dependency versions, licenses, limitations and test results. Do not silently substitute fake RAW rendering, simulated synchronization or placeholder controls for functioning features. Keep later features as explicit backlog items. No application code was written during the planning conversation.

## 2. Version 0.1 — first usable milestone

### Desktop (Apple Silicon macOS first)
- Import actual RAW files into a local catalog; leave originals untouched by default.
- Display a thumbnail grid and a selected image with responsive preview, zoom and pan.
- Decode RAW, demosaic and apply a reasonable camera profile and color-managed default rendering.
- Provide exposure, white balance (temperature/tint), contrast, saturation and crop; include reset and undo/redo. Basic highlights/shadows are a desirable follow-up within this milestone if practical.
- Persist edits non-destructively across restarts; support before/after viewing.
- Export a full-resolution JPEG and TIFF locally, with an embedded output profile (sRGB default).
- Basic performance preferences, local cache and useful error reporting.
- All desktop core functionality must work without internet access or an account.

### Basic iPhone application
- Native SwiftUI interface, shared Rust editing core where practical.
- Pair securely with the Mac over the local network, without an account; explicit device authorization, revocation and encrypted communication.
- Browse selected synchronized photos using locally downloaded smart previews; do not require downloading original RAW files.
- Exposure, white balance, contrast, saturation and crop using the same parameter semantics as desktop.
- Edit smart previews offline, persist edits locally, synchronize when reconnected.
- Two-way non-destructive synchronization with the desktop. Export a JPEG from the phone (limited to preview resolution when original is unavailable; clearly label this).
- Remote internet access, live remote rendering and advanced mobile tools are later milestones, not 0.1 blockers.

### Acceptance walkthrough
1. Launch the Mac app without an account and import a real supported RAW from a local folder.
2. View the image, adjust exposure and white balance, crop and export JPEG/TIFF. Verify original bytes are unchanged.
3. Close and reopen the app; verify edits are preserved.
4. Pair iPhone and Mac; sync a preview and edits. Adjust on the phone and verify the Mac receives them.
5. Disconnect phone from network; edit, close/reopen, reconnect and verify changes sync without duplication or silent loss.
6. Compare desktop and mobile rendering under matching output profiles and verify the full-resolution desktop export reflects the synchronized edits.
7. Run on the 16 GB physical Mac and report measured memory and latency. Test on 24 GB and 32 GB Macs subsequently.

## 3. Proposed technology stack
- Rust shared core for editing, catalog and application services. C/C++ FFI for LibRaw and Little CMS where needed.
- Qt desktop UI, with licensing review before choosing distribution model or Rust bindings. Keep platform-specific integration isolated for future Windows support.
- wgpu/WebGPU-style GPU abstraction using Metal on macOS and Direct3D 12 on Windows; WGSL shaders. Validate capabilities on iOS; keep a reference CPU implementation for correctness and fallback.
- SQLite for local catalogs, transactions, migrations and durable edit state. Mobile may use its own local SQLite store with a shared protocol.
- LibRaw for RAW decoding; Little CMS for ICC color management. Choose additional image codecs after checking license and platform compatibility.
- SwiftUI on iOS, Rust library exposed through a narrow, versioned FFI interface.
- Local AI later: Core ML on Apple platforms and ONNX Runtime or equivalent Windows backend, subject to actual model compatibility and benchmarks.
- Shared application API used by desktop UI, mobile sync and optional future MCP server. Do not let integrations write directly to the database.

Suggested repository boundaries (adapt after technical spikes): `core/`, `raw/`, `color/`, `render/`, `catalog/`, `sync/`, `ai/`, `desktop/`, `ios/`, `mcp/`, `tests/`, `docs/`. Keep imaging logic separate from UI and transport. Pin dependencies and maintain a third-party license inventory. These are proposed technologies, not verified build integrations; spike Qt/Rust and iOS GPU/FFI early.

## 4. Camera support and updates
Priority test cameras owned by the user:

| Camera | Expected RAW extension | Priority |
|---|---|---|
| Panasonic Lumix S9 | RW2 | High |
| Panasonic Lumix S1R II | RW2 | High; high-resolution performance benchmark |
| Canon PowerShot V1 | CR3 | High |
| OM System TG-7 | ORF | High |
| Ricoh GR IV | DNG | High |
| Ricoh GR Digital IV | DNG | Low |

Verify exact model support against the selected LibRaw build and actual sample files; an extension is not proof of compatibility. Support other common camera families (CR2/CR3, ARW, NEF, RAF, RW2, ORF, DNG) as supported by the validated decoder. Handle unsupported files clearly; never silently corrupt or misinterpret sensor data. Support JPEG/TIFF/PNG and eventually HEIF.

Design independently versioned camera profiles, lens profiles, decoder and processing engine components. New camera profiles and signed, compatible update packages should be installable from local files without internet. Native binary decoder updates must respect ABI, signing and platform packaging constraints; a signed application update is an acceptable fallback when independent replacement is unsafe. Do not execute unsigned update code. Generic RAW fallback uses trustworthy camera metadata when available and identifies unvalidated color. No guarantee of day-one support for new proprietary formats. Preserve old rendering/profile versions or provide explicit migration and comparison.

## 5. Color science and rendering engine
Use a common scene-linear wide-gamut working space, with ACEScg (AP1, D60) as the proposed initial choice. Validate it through real image tests before locking permanently. Camera-specific input profiles convert camera sensor RGB into working space; account for white balance and chromatic adaptation. For rendered formats honor embedded ICC profiles; define an explicit fallback (e.g. sRGB for untagged JPEG) and allow manual overrides. Render through monitor ICC/display transforms and export to sRGB, Adobe RGB, Display P3 or ProPhoto RGB where supported. ACEScg is not itself a finished photographic look or a display profile.

Use 32-bit floating-point for critical calculations and 16-bit float intermediate GPU buffers where measured accuracy permits. Preserve out-of-range scene-linear values until intentional tone/gamut mapping; avoid premature clipping. Define tool domains explicitly: some operations require perceptual, log or display-referred spaces rather than linear RGB. Handle smooth highlight roll-off, realistic skin tones, saturated colors, shadow detail, gamut mapping and color consistency. Develop calibrated camera profiles and Neutral/Standard/Portrait/Vivid looks over time. Do not claim equivalence to proprietary Capture One or Lightroom processing.

### Processing graph (proposed logical order)
1. RAW decode, black/white levels, sensor corrections and metadata.
2. Optional RAW AI denoise before/during demosaic, depending on model.
3. Demosaic and RAW-domain highlight reconstruction as appropriate.
4. White balance and camera profile transform into working space.
5. Lens and geometry corrections (individual corrections can run earlier if needed).
6. Exposure, dynamic range, tonal controls and highlight/shadow rendering.
7. Color grading, curves, HSL/selective color, levels.
8. Adjustment layers, masks, healing and local tools at appropriate graph stages.
9. Creative LUTs, grain, clarity and sharpening at defined color/processing stages.
10. Crop/resize, tone/gamut mapping, output sharpening, display/export transforms, with exact ordering validated per output path.

Implement a versioned dependency graph rather than a rigid chain. The photographer can edit in ANY order. Adding denoise after finishing a grade must preserve all adjustment parameters and regenerate downstream stages. Changes to exposure must not rerun an upstream denoise unnecessarily. Manual masks retain their intended alignment across crop/geometry; AI masks may need explicit revalidation after major changes. Cache intermediate results by original identity, engine/profile/model versions and relevant parameters. Record deterministic processing versions with edits. Keep originals immutable and do not clip merely to fit a preview.

Evaluate proven, appropriately licensed demosaicing algorithms (Bayer first; other sensor layouts as needed), highlight reconstruction, conventional noise reduction, sharpening and optics algorithms. Start with a proven decoding/rendering reference and progressively optimize; no obligation to implement a novel algorithm from scratch. Test against real RAW files and reference exports, not only synthetic fixtures.

## 6. Performance and resource management
- Tile-based rendering, GPU acceleration, preview pyramids, selective graph invalidation, bounded caches and cancellation of obsolete render jobs. Account for tile borders to prevent seams.
- Use fast lower-resolution interactive renders, then progressively refine when interaction stops; full export uses full-quality path. Embedded previews may be used for initial browsing but must not masquerade as final RAW rendering.
- Active photo and visible thumbnails take priority over background imports, exports, sync and AI jobs. Queue, cancel and report progress; never block UI thread.
- Automatic memory mode and manual preferred budget (GB or percent), live usage display, independent disk cache limit, and background task concurrency limits. Respond to OS memory pressure, shrink caches/tiles and unload models. Manual budget is best effort, not a hard system cap; include GPU/unified memory accounting where possible.
- Develop against a simulated restricted budget on the 32 GB Mac; validate on real 16 GB hardware, then 24/32 GB. 8 GB compatibility is a stretch goal, not a launch guarantee.

Preliminary engineering targets (not measurements): idle <1.5 GB; normal editing <4 GB; heavy layers <6 GB; AI denoise ideally <8 GB total app usage. Cached photo switch <100 ms; interactive slider feedback 16–33 ms where practical; smooth 60 FPS library scrolling. Record device, OS, RAW resolution, cache state, GPU usage and p50/p95 times. Benchmark S1R II RAWs (approximately 44 MP); a single float32 RGB buffer is about 530 MB decimal. Avoid loading unbounded full-size buffers.

## 7. Catalog, importing and library roadmap
Catalog and originals are separate. Use SQLite to store stable photo IDs, file references, metadata, edits, versions, ratings, masks, collections and history. Store large previews/masks in managed cache or asset storage with clear backup semantics. Allow multiple catalogs and eventually Capture One-style sessions.
- Import modes: Add in place, Copy to chosen folder/external drive/NAS, Move, or app-managed organization by date/project/custom folder structure. Default safe add/copy; moving requires explicit consent and verified copy before deleting source.
- Import rename templates and live preview: original name, custom text, capture date/time, client/project/session, camera, customizable sequence. Preserve extensions and sidecar associations; detect duplicates and collisions; never silently overwrite. Batch renaming after import.
- Missing file detection, relinking, external drive/NAS reconnect handling. Smart previews allow browse/cull/edit when originals unavailable; full-resolution export requires original or explicitly documented equivalent.
- Culling: star ratings, color labels, pick/reject, fast keyboard navigation, compare/survey, stacks, flags, filters, sorting, keywords, smart collections, search and duplicate detection. Optional local face grouping later.
- EXIF/IPTC/GPS/copyright and XMP sidecar compatibility; preserve source metadata unless user opts out. Migration from Lightroom catalogs/metadata where possible; proprietary edits may not translate faithfully. Never modify source catalog.
- Automatic consistent catalog backups, transaction-safe operations, integrity checks, crash recovery, schema migrations and restore tests. Back up irreplaceable masks/edits separately from disposable caches. Avoid live SQLite database on unsafe network filesystems; original assets may reside on NAS.

## 8. Professional editing roadmap (Capture One-style parity goal)
- Exposure, brightness, contrast, saturation, highlights/shadows, whites/blacks, white balance/tint, HDR controls, histograms and clipping warnings.
- RGB and channel curves, luminance curve, levels, HSL, selective/advanced color editor, skin tone uniformity, three-way color wheels, camera profiles.
- Clarity, structure, dehaze, sharpening, conventional luminance/chroma noise reduction, AI RAW denoise, lens profiles/distortion/vignetting/chromatic aberration, crop/rotate/straighten/keystone/perspective.
- Healing, cloning, dust removal, retouching, skin and stray-hair tools; film grain, vignette, monochrome conversion, negative film conversion.
- Local adjustment layers with independent supported controls, opacity, rename/duplicate/reorder/group/disable and reusable masks. Combine brush, linear/radial gradients, color and luminosity ranges, AI masks; add/subtract/intersect/invert, feather/expand/contract. Define Normal compositing and mask-coordinate semantics; source operations like RAW decode are not arbitrary layer tools.
- **Version 2.0:** Photoshop-style blend modes (Color, Luminosity, Soft Light, Multiply, Screen, etc.). Architect for extension but do not block initial release on blend modes or Photoshop-style pixel compositing.
- Virtual copies, snapshots, persistent edit history, copy/paste adjustments, batch processing, soft proofing, calibrated wide-gamut displays, HDR editing and output.
- Presets: create/save/import/export, select included adjustments, adjustable intensity where semantics permit, folders/collections, mobile sync. Keep presets distinct from LUTs; version and validate formats. Compatibility with third-party proprietary preset formats is a separate investigation.
- LUTs: import `.cube` and `.3dl`, 1D/3D variants where supported by format; validate sizes/domains and input/output color spaces/transfer functions; interpolate correctly, intensity 0–100%, organize and synchronize. Support explicit scene/log/display-referred transforms and avoid assuming every LUT is sRGB. Reject malformed or unsupported files clearly.
- HDR bracket merging, panorama stitching, tethered capture (per-camera compatibility), auto-apply adjustments, customizable workspaces/panels/shortcuts, multiple monitors, fullscreen, external editor round-trip and plugin architecture.
- Export recipes: JPEG/TIFF/PNG, output profile, bit depth where supported, resize, sharpening, watermark, naming, metadata options, batch queue and conflict policy.

## 9. Local AI modules (post-0.1)
Specialized pretrained models, not LLMs. Evaluate licensed RAW denoise research models (e.g. RawNIND-related work) and segmentation models (e.g. Segment Anything variants and specialized person/sky models). These are candidates only; verify actual weights, code licenses, commercial redistribution rights, architecture, sensor support and offline inference before adoption. Do not claim Lightroom quality until benchmarked.
- RAW denoise: camera/ISO-aware where possible, adjustable strength, batch jobs, before/after, non-destructive cached output; model-specific stage placement. Test texture, skin, fine detail, color and tile seams.
- Masking: subject, people/individuals, face, skin, hair, eyes, clothing, sky, background and prompted object selections. Refine manually and reuse masks; sync mask data so mobile need not rerun models.
- On-demand load, limited concurrency, warm cache with eviction/unload, disk cache keyed by source/model/settings, cancel/progress. Core ML may use CPU/GPU/Neural Engine depending on compatibility; measure actual backend and memory.
- Bundle or allow local installation of required weights; no network calls needed for inference. Provide normal manual tools without AI.

## 10. Synchronization architecture
Mac owns original files and authoritative catalog initially. Sync selected assets, versioned edit parameters, metadata, presets/LUTs/masks as supported. Smart previews must retain enough dynamic range and color information for meaningful offline edits; ordinary baked JPEGs alone are insufficient for RAW-like exposure/white balance. Prototype a downsampled scene-linear or equivalent RAW-like proxy plus metadata; document precision/resolution and limitations. Use the same graph and parameter definitions on both platforms. Match output appearance under matched profiles, not necessarily pixel-identical physical displays.

Use stable asset IDs, revision numbers, unique operation IDs, durable local outbox, idempotent retries and transactional application. Handle device edits made offline and reconnects; merge independent parameter changes only when safe. Preserve conflicting same-field edits as explicit conflicts or recoverable versions rather than silently discarding them. Test interrupted transfers, duplicate messages, app termination, clock skew and reconnects. Version protocol and capability negotiation. Pair over LAN with explicit approval and authenticated encryption; no anonymous access or automatic public port forwarding.

Later: remote connection outside home, secure direct/VPN or optional relay transport, live desktop-rendered previews/full-image viewing with progressive resolution and latency-aware interaction. Desktop must be reachable and running for live rendering; offline mobile smart previews remain usable. Originals never need mandatory cloud storage. Remote full-resolution exports may be queued on desktop. Optional accounts/cloud services are separate future decisions.

## 11. MCP and extensibility
Optional backend integration, disabled by default; no AI-first UI. Expose a versioned application API and later MCP server for catalog search, metadata/preview access, culling, adjustment/preset/LUT application, masks, batch edits and exports. Use local transport by default, explicit permissions (read vs write/export), scope to selected catalogs/assets, authorization for destructive or sensitive operations, logs and undoable transactions. Never allow arbitrary filesystem access or bypass catalog safety. Agent changes appear in regular editing history. No bundled LLM required. Consider third-party plugins later with isolated permissions and documented extension API.

## 12. Testing and iterative development
User is photographer and creative reviewer; coding agent handles engineering. Give runnable increments early, not a giant untested release. User imports real photos, edits normally, compares with Lightroom/Capture One and reports visual or responsiveness issues. Agent reproduces, fixes and adds regression tests.
- Build a reference RAW set from priority cameras: daylight, mixed light, portraits/skin, color checker under controlled light, saturated colors, high contrast/clipped highlights, deep shadows, high ISO, fine detail and lens edges. User supplies photos; none are included in this spec.
- Maintain controlled reference renders and known edit parameters. Compare baseline rendering, skin, highlight roll-off, shadow detail, demosaic artifacts, noise, sharpening, preview/export agreement and mobile/desktop consistency. Establish numeric tolerances from measured baseline; don't invent pass thresholds without data. Include visual review as well as objective metrics.
- Unit tests for color transforms, graph invalidation, edits, import naming and catalog migration; integration tests for RAW decode/export, original hashes, backup restore, memory pressure, missing drives and offline sync/conflicts. Use synthetic fixtures plus legally usable real samples.
- Local opt-in diagnostics report: camera/format, engine/profile versions, edit parameters, timings, memory and errors. Avoid including originals, sensitive metadata or paths by default; preview before sharing. Add side-by-side reference comparison tool when practical.
- Test licenses, signed updates, malformed files, resource exhaustion and security boundaries. No telemetry or upload required for normal editing.

## 13. Implementation order and deliverables
1. **Foundation:** repository, build instructions, dependency/license checks, Rust core, Qt macOS shell, SQLite schema, real RAW decode/color rendering and basic tests. Deliver runnable import/view milestone.
2. **0.1 desktop:** basic editing, responsive previews, persistence, JPEG/TIFF export, resource settings and diagnostics. Deliver runnable Mac build; user tests priority RAWs.
3. **0.1 mobile:** SwiftUI build, shared engine/FFI, smart preview format, secure LAN pairing, offline edit queue and two-way sync. Deliver iPhone build and full acceptance walkthrough. Document Xcode/signing/device installation requirements.
4. **Quality and workflow:** improve demosaic/color profiles, tone and detail, culling/catalog/import management, presets/LUTs, advanced controls and export recipes.
5. **Professional/local AI:** layers/masks, denoise, retouch, tethering and other parity tools; independently versioned profile/model updates; optional MCP and extensions.
6. **Expanded platforms and connectivity:** secure remote sync/live rendering, Windows desktop, expanded mobile tools, optional accounts only after separate product decision.
7. **2.0 roadmap:** advanced layer blend modes and other deferred compositing capabilities.

Sequence within post-0.1 milestones may be adjusted based on user testing. Do not let later roadmap items delay the first working editor. Provide build/run/test commands, a concise changelog, known limitations, and next actionable tasks at each checkpoint. If a dependency or camera is unsupported, report the blocker and implement the safest working subset rather than fabricating support.

## 14. Open technical decisions
Exact demosaicing algorithm, camera profile calibration datasets, final working-space validation, smart preview encoding, Qt/Rust binding choice, GPU backend behavior on iOS, AI models/weights, export codec versions, and exact performance thresholds need implementation spikes and tests. No current compatibility or licensing audit has been performed for this planning document. Product name, distribution/licensing model, account features and remote relay provider remain undecided. Use a neutral temporary project name and avoid copying Adobe or Capture One branding/assets/code.
