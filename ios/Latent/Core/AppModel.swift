import Foundation
import SwiftUI
import UIKit

/// App state. All core calls that can block (sync, pairing, rendering) run off the main
/// actor; results are published back on it.
@MainActor
final class AppModel: ObservableObject {
    enum SyncState: Equatable {
        case notPaired
        case idle(last: Date?)
        case syncing
        case offline(String)
        case failed(kind: String, message: String)
    }

    let core: Core?
    let startupError: String?
    let displayColorSpace: OutputColorSpace = .preferredDisplay
    @Published var assets: [Asset] = []
    @Published var conflicts: [Conflict] = []
    @Published var knownServers: [KnownServer] = []
    @Published var status: CoreStatus?
    @Published var syncState: SyncState = .notPaired
    @Published var lastReport: SyncReport?
    @Published var copiedAdjustments: EditParams?

    let discovery = Discovery()

    private var syncTask: Task<Void, Never>?
    private var timer: Timer?
    private var pendingSync: Task<Void, Never>?

    init() {
        guard Core.abiMatches else {
            core = nil
            startupError = "This build's Rust core has a different ABI version than the app expects. Rebuild with ios/build-rust.sh."
            return
        }
        do {
            let dir = try FileManager.default.url(for: .applicationSupportDirectory, in: .userDomainMask, appropriateFor: nil, create: true)
                .appendingPathComponent("Latent", isDirectory: true)
            core = try Core(directory: dir, identityHex: Keychain.loadOrCreateIdentity(), deviceName: UIDevice.current.name)
            startupError = nil
        } catch {
            core = nil
            startupError = error.localizedDescription
        }
        BackgroundSync.performSync = { [weak self] in
            await self?.syncNowAwaiting()
        }
        reload()
    }

    var isPaired: Bool { status?.server != nil }
    var pendingEdits: Int { status?.outbox ?? 0 }

    func reload() {
        guard let core else { return }
        do {
            status = try core.status()
            assets = try core.assets()
            conflicts = try core.conflicts().filter { $0.state == "open" }
            knownServers = (try? core.knownServers()) ?? []
            if status?.server == nil { syncState = .notPaired }
            else if case .notPaired = syncState { syncState = .idle(last: nil) }
        } catch {
            syncState = .failed(kind: "store", message: error.localizedDescription)
        }
    }

    // MARK: sync

    /// Periodic sync while the app is active and paired.
    func startAutoSync() {
        discovery.start()
        timer?.invalidate()
        timer = Timer.scheduledTimer(withTimeInterval: 20, repeats: true) { [weak self] _ in
            Task { @MainActor in self?.syncNow() }
        }
        syncNow()
    }

    func stopAutoSync() {
        timer?.invalidate()
        timer = nil
        discovery.stop()
    }

    /// Sync soon after an edit (debounced), so the Mac sees phone edits quickly.
    func scheduleSync() {
        pendingSync?.cancel()
        pendingSync = Task { @MainActor in
            try? await Task.sleep(nanoseconds: 1_500_000_000)
            if !Task.isCancelled { syncNow() }
        }
    }

    func syncNow(address overrideAddress: String? = nil) {
        Task { await syncNowAwaiting(address: overrideAddress) }
    }

    /// Awaitable sync used by the UI and background refresh.
    func syncNowAwaiting(address overrideAddress: String? = nil) async {
        guard let core, isPaired, syncTask == nil else { return }
        let serverName = status?.server?.server_name
        let candidateMac = serverName.flatMap { name in discovery.macs.first { $0.name == name } }
        syncState = .syncing
        let task = Task.detached(priority: .utility) { [core] in
            var result = Result { try core.sync(address: overrideAddress) }
            // If the saved LAN IP went stale (e.g. DHCP changed), resolve the paired Mac via
            // Bonjour and retry once; the Rust core still enforces the pinned Noise key.
            if overrideAddress == nil,
               case .failure(let err as CoreError) = result,
               err.kind == "network",
               let mac = candidateMac,
               let freshAddr = try? await Discovery.resolve(mac.endpoint) {
                result = Result { try core.sync(address: freshAddr) }
            }
            return result
        }
        syncTask = Task { _ = await task.value }
        let finalResult = await task.value
        syncTask = nil
        switch finalResult {
        case .success(let r):
            lastReport = r
            syncState = .idle(last: Date())
        case .failure(let e as CoreError) where e.kind == "network":
            syncState = .offline(e.message)
        case .failure(let e as CoreError):
            syncState = .failed(kind: e.kind, message: e.message)
        case .failure(let e):
            syncState = .failed(kind: "error", message: e.localizedDescription)
        }
        reload()
    }

    func activateKnownMac(_ server: KnownServer) {
        guard let core else { return }
        do {
            try core.activateServer(publicKey: server.info.public_key)
            paired()
        } catch {
            syncState = .failed(kind: "store", message: error.localizedDescription)
        }
    }

    func removeKnownMac(_ server: KnownServer) {
        guard let core else { return }
        do {
            try core.removeKnownServer(publicKey: server.info.public_key)
            reload()
        } catch {
            syncState = .failed(kind: "store", message: error.localizedDescription)
        }
    }

    func discardPendingEdits() {
        guard let core else { return }
        do {
            _ = try core.discardOutbox()
            reload()
        } catch {
            syncState = .failed(kind: "store", message: error.localizedDescription)
        }
    }

    /// Schedule BGAppRefresh and optionally flush the outbox before suspension.
    func prepareForBackground() {
        stopAutoSync()
        BackgroundSync.schedule()
        BackgroundSync.runBriefSyncIfNeeded(pendingEdits: pendingEdits) { [weak self] in
            await self?.syncNowAwaiting()
        }
    }

    // MARK: edits, undo/redo & culling

    func presets() -> [EditPresetInfo] {
        (try? core?.presets()) ?? []
    }

    func applyPreset(asset: String, presetId: String) -> EditParams? {
        guard let core else { return nil }
        do {
            let next = try core.applyPreset(asset: asset, presetId: presetId)
            reload()
            scheduleSync()
            return next
        } catch {
            syncState = .failed(kind: "store", message: error.localizedDescription)
            return nil
        }
    }

    func pasteAdjustments(asset: String, params: EditParams) -> EditParams? {
        guard let core else { return nil }
        do {
            let next = try core.pasteAdjustments(asset: asset, params: params)
            reload()
            scheduleSync()
            return next
        } catch {
            syncState = .failed(kind: "store", message: error.localizedDescription)
            return nil
        }
    }

    func commit(asset: String, params: EditParams) {
        guard let core else { return }
        do {
            if try core.commit(asset: asset, params: params) > 0 {
                reload()
                scheduleSync()
            }
        } catch {
            syncState = .failed(kind: "store", message: error.localizedDescription)
        }
    }

    func undo(asset: String) -> EditParams? {
        guard let core else { return nil }
        do {
            if let next = try core.undo(asset: asset) {
                reload()
                scheduleSync()
                return next
            }
        } catch {
            syncState = .failed(kind: "store", message: error.localizedDescription)
        }
        return nil
    }

    func redo(asset: String) -> EditParams? {
        guard let core else { return nil }
        do {
            if let next = try core.redo(asset: asset) {
                reload()
                scheduleSync()
                return next
            }
        } catch {
            syncState = .failed(kind: "store", message: error.localizedDescription)
        }
        return nil
    }

    func historyState(asset: String) -> HistoryState {
        guard let core else { return .empty }
        return (try? core.historyState(asset: asset)) ?? .empty
    }

    func setCulling(asset: String, rating: Int? = nil, colorLabel: Int? = nil, pickFlag: Int? = nil) {
        guard let core else { return }
        do {
            if try core.setCulling(asset: asset, rating: rating, colorLabel: colorLabel, pickFlag: pickFlag) > 0 {
                reload()
                scheduleSync()
            }
        } catch {
            syncState = .failed(kind: "store", message: error.localizedDescription)
        }
    }

    func resolve(_ c: Conflict, keepDevice: Bool) {
        guard let core else { return }
        do {
            try core.resolveConflict(id: c.conflict_id, keepDevice: keepDevice)
            reload()
            scheduleSync()
        } catch {
            syncState = .failed(kind: "store", message: error.localizedDescription)
        }
    }

    func forgetMac() {
        try? core?.forgetServer()
        stopAutoSync()
        reload()
    }

    func paired() {
        reload()
        startAutoSync()
    }
}
