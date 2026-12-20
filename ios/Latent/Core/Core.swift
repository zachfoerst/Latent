import Foundation
import LatentCore
import CoreGraphics

/// Error surfaced from the Rust core.
struct CoreError: Error, LocalizedError {
    let kind: String
    let message: String
    var errorDescription: String? { message }
}

/// Swift wrapper over the `latent_mobile.h` C ABI. All structured data crosses as JSON.
/// Thread-safe: the Rust handle may be used from several threads (see crates/latent-mobile).
final class Core: @unchecked Sendable {
    private let handle: OpaquePointer

    static var abiMatches: Bool { latent_m_abi_version() == UInt32(LATENT_M_ABI_VERSION) }

    static func generateIdentity() -> String {
        take(latent_m_generate_identity()) ?? ""
    }

    static func kelvinLabel(asShot: Double, temperature: Double) -> Double {
        latent_m_kelvin_label(asShot, temperature)
    }

    init(directory: URL, identityHex: String, deviceName: String) throws {
        var err: UnsafeMutablePointer<CChar>?
        guard let h = latent_m_open(directory.path, identityHex, deviceName, &err) else {
            throw Core.error(err)
        }
        handle = h
    }

    deinit { latent_m_close(handle) }

    // MARK: - helpers

    private static func take(_ p: UnsafeMutablePointer<CChar>?) -> String? {
        guard let p else { return nil }
        defer { latent_m_string_free(p) }
        return String(cString: p)
    }

    private static func error(_ err: UnsafeMutablePointer<CChar>?) -> CoreError {
        let text = take(err) ?? "unknown error"
        // Sync errors are structured JSON {"kind","message"}; others are plain text.
        if let data = text.data(using: .utf8),
           let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
           let kind = obj["kind"] as? String, let message = obj["message"] as? String {
            return CoreError(kind: kind, message: message)
        }
        return CoreError(kind: "error", message: text)
    }

    private func json<T: Decodable>(_ type: T.Type, _ call: (UnsafeMutablePointer<UnsafeMutablePointer<CChar>?>) -> UnsafeMutablePointer<CChar>?) throws -> T {
        var err: UnsafeMutablePointer<CChar>?
        guard let s = Core.take(call(&err)) else { throw Core.error(err) }
        return try JSONDecoder().decode(T.self, from: Data(s.utf8))
    }

    // MARK: - queries

    func status() throws -> CoreStatus { try json(CoreStatus.self) { latent_m_status_json(handle, $0) } }
    func assets() throws -> [Asset] { try json([Asset].self) { latent_m_assets_json(handle, $0) } }
    func conflicts() throws -> [Conflict] { try json([Conflict].self) { latent_m_conflicts_json(handle, $0) } }
    func params(asset: String) throws -> EditParams { try json(EditParams.self) { latent_m_get_params(handle, asset, $0) } }
    func historyState(asset: String) throws -> HistoryState { try json(HistoryState.self) { latent_m_history_json(handle, asset, $0) } }
    func presets() throws -> [EditPresetInfo] {
        try json([EditPresetInfo].self) { latent_m_presets_json($0) }
    }
    func previewMetadata(asset: String) throws -> PreviewMetadata {
        try json(PreviewMetadata.self) { latent_m_preview_metadata(handle, asset, $0) }
    }

    // MARK: - edits, undo/redo & culling

    /// Persist an edit and queue it for sync (one transaction in the core).
    @discardableResult
    func commit(asset: String, params: EditParams) throws -> Int {
        var err: UnsafeMutablePointer<CChar>?
        let n = latent_m_set_params(handle, asset, params.json, &err)
        if n < 0 { throw Core.error(err) }
        return Int(n)
    }

    func applyPreset(asset: String, presetId: String) throws -> EditParams {
        var err: UnsafeMutablePointer<CChar>?
        guard let s = Core.take(latent_m_apply_preset(handle, asset, presetId, &err)) else {
            throw Core.error(err)
        }
        return try JSONDecoder().decode(EditParams.self, from: Data(s.utf8))
    }

    func pasteAdjustments(asset: String, params: EditParams) throws -> EditParams {
        var err: UnsafeMutablePointer<CChar>?
        guard let s = Core.take(latent_m_paste_adjustments(handle, asset, params.json, &err)) else {
            throw Core.error(err)
        }
        return try JSONDecoder().decode(EditParams.self, from: Data(s.utf8))
    }

    /// Step back one edit in the phone's persisted timeline. Returns nil when at baseline.
    func undo(asset: String) throws -> EditParams? {
        var err: UnsafeMutablePointer<CChar>?
        guard let s = Core.take(latent_m_undo(handle, asset, &err)) else { throw Core.error(err) }
        if s.isEmpty { return nil }
        return try JSONDecoder().decode(EditParams.self, from: Data(s.utf8))
    }

    /// Step forward one edit in the phone's persisted timeline. Returns nil when at head.
    func redo(asset: String) throws -> EditParams? {
        var err: UnsafeMutablePointer<CChar>?
        guard let s = Core.take(latent_m_redo(handle, asset, &err)) else { throw Core.error(err) }
        if s.isEmpty { return nil }
        return try JSONDecoder().decode(EditParams.self, from: Data(s.utf8))
    }

    /// Persist culling metadata changes and queue them for sync.
    @discardableResult
    func setCulling(asset: String, rating: Int? = nil, colorLabel: Int? = nil, pickFlag: Int? = nil) throws -> Int {
        var dict: [String: Int] = [:]
        if let rating { dict["rating"] = rating }
        if let colorLabel { dict["color_label"] = colorLabel }
        if let pickFlag { dict["pick_flag"] = pickFlag }
        guard !dict.isEmpty else { return 0 }
        let data = try JSONSerialization.data(withJSONObject: dict)
        let payload = String(data: data, encoding: .utf8) ?? "{}"
        var err: UnsafeMutablePointer<CChar>?
        let n = latent_m_set_culling(handle, asset, payload, &err)
        if n < 0 { throw Core.error(err) }
        return Int(n)
    }

    func resolveConflict(id: Int64, keepDevice: Bool) throws {
        var err: UnsafeMutablePointer<CChar>?
        if latent_m_resolve_conflict(handle, id, keepDevice ? 1 : 0, &err) != 0 { throw Core.error(err) }
    }

    func forgetServer() throws {
        var err: UnsafeMutablePointer<CChar>?
        if latent_m_forget_server(handle, &err) != 0 { throw Core.error(err) }
    }

    func knownServers() throws -> [KnownServer] {
        try json([KnownServer].self) { latent_m_known_servers_json(handle, $0) }
    }

    func activateServer(publicKey: String) throws {
        var err: UnsafeMutablePointer<CChar>?
        if latent_m_activate_server(handle, publicKey, &err) != 0 { throw Core.error(err) }
    }

    func removeKnownServer(publicKey: String) throws {
        var err: UnsafeMutablePointer<CChar>?
        if latent_m_remove_known_server(handle, publicKey, &err) != 0 { throw Core.error(err) }
    }

    @discardableResult
    func discardOutbox() throws -> Int {
        var err: UnsafeMutablePointer<CChar>?
        let n = latent_m_discard_outbox(handle, &err)
        if n < 0 { throw Core.error(err) }
        return Int(n)
    }

    // MARK: - rendering

    /// Render the smart preview with `params`, fitted in `maxWidth x maxHeight` pixels,
    /// tagged with `colorSpace` (defaults to Display P3 on wide-gamut iPhones).
    func render(
        asset: String,
        params: EditParams,
        maxWidth: Int,
        maxHeight: Int,
        colorSpace: OutputColorSpace = .preferredDisplay
    ) throws -> CGImage {
        var img = LatentMImage(width: 0, height: 0, rgba: nil, len: 0)
        var err: UnsafeMutablePointer<CChar>?
        let rc = latent_m_render(
            handle,
            asset,
            params.json,
            UInt32(max(1, maxWidth)),
            UInt32(max(1, maxHeight)),
            colorSpace.rawValue,
            &img,
            &err
        )
        if rc != 0 { throw Core.error(err) }
        defer { latent_m_image_free(&img) }
        let data = Data(bytes: img.rgba, count: img.len) // copy, then Rust frees its buffer
        guard let provider = CGDataProvider(data: data as CFData),
              let cg = CGImage(
                width: Int(img.width),
                height: Int(img.height),
                bitsPerComponent: 8,
                bitsPerPixel: 32,
                bytesPerRow: Int(img.width) * 4,
                space: colorSpace.cgColorSpace,
                bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.noneSkipLast.rawValue),
                provider: provider,
                decode: nil,
                shouldInterpolate: true,
                intent: .defaultIntent
              )
        else { throw CoreError(kind: "render", message: "could not wrap the rendered pixels") }
        return cg
    }

    // MARK: - pairing and sync (blocking; call off the main thread)

    final class Pairing: @unchecked Sendable {
        fileprivate var ptr: OpaquePointer?
        let code: String
        fileprivate init(ptr: OpaquePointer, code: String) { self.ptr = ptr; self.code = code }
        deinit { if let ptr { latent_m_pair_cancel(ptr) } }
    }

    func beginPairing(address: String) throws -> Pairing {
        var code: UnsafeMutablePointer<CChar>?
        var err: UnsafeMutablePointer<CChar>?
        guard let p = latent_m_pair_begin(handle, address, &code, &err) else { throw Core.error(err) }
        return Pairing(ptr: p, code: Core.take(code) ?? "")
    }

    func waitPairing(_ p: Pairing) throws -> ServerInfo {
        guard let ptr = p.ptr else { throw CoreError(kind: "error", message: "pairing already finished") }
        p.ptr = nil // consumed by the core whatever the outcome
        return try json(ServerInfo.self) { latent_m_pair_wait(handle, ptr, $0) }
    }

    func sync(address: String?) throws -> SyncReport {
        try json(SyncReport.self) { err in
            if let address { return latent_m_sync(handle, address, err) }
            return latent_m_sync(handle, nil, err)
        }
    }
}
