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
    @Published var status: CoreStatus?
    @Published var syncState: SyncState = .notPaired
    @Published var lastReport: SyncReport?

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
        guard let core, isPaired, syncTask == nil else { return }
        let serverName = status?.server?.server_name
        let candidateMac = serverName.flatMap { name in discovery.macs.first { $0.name == name } }
        syncState = .syncing
        syncTask = Task.detached(priority: .utility) { [core] in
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
            let finalResult = result
            await MainActor.run {
                self.syncTask = nil
                switch finalResult {
                case .success(let r):
                    self.lastReport = r
                    self.syncState = .idle(last: Date())
                case .failure(let e as CoreError) where e.kind == "network":
                    self.syncState = .offline(e.message)
                case .failure(let e as CoreError):
                    self.syncState = .failed(kind: e.kind, message: e.message)
                case .failure(let e):
                    self.syncState = .failed(kind: "error", message: e.localizedDescription)
                }
                self.reload()
            }
        }
    }

    // MARK: edits, undo/redo & culling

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

    func forgetMac(id: String? = nil) {
        do {
            try core?.forgetServer(id: id)
            if !isPaired { stopAutoSync() }
            reload()
            if isPaired { startAutoSync() }
        } catch {
            syncState = .failed(kind: "store", message: error.localizedDescription)
        }
    }

    func switchMac(id: String) {
        do {
            try core?.setActiveServer(id: id)
            reload()
            startAutoSync()
            syncNow()
        } catch {
            syncState = .failed(kind: "store", message: error.localizedDescription)
        }
    }

    func paired() {
        reload()
        startAutoSync()
    }

}
