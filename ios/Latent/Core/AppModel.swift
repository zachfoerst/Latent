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
    @Published var assets: [Asset] = []
    @Published var conflicts: [Conflict] = []
    @Published var status: CoreStatus?
    @Published var syncState: SyncState = .notPaired
    @Published var lastReport: SyncReport?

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
            let identity = try Keychain.loadOrCreateIdentity()
            core = try Core(directory: dir, identityHex: identity, deviceName: UIDevice.current.name)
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
        timer?.invalidate()
        timer = Timer.scheduledTimer(withTimeInterval: 20, repeats: true) { [weak self] _ in
            Task { @MainActor in self?.syncNow() }
        }
        syncNow()
    }

    func stopAutoSync() {
        timer?.invalidate()
        timer = nil
    }

    /// Sync soon after an edit (debounced), so the Mac sees phone edits quickly.
    func scheduleSync() {
        pendingSync?.cancel()
        pendingSync = Task { @MainActor in
            try? await Task.sleep(nanoseconds: 1_500_000_000)
            if !Task.isCancelled { syncNow() }
        }
    }

    func syncNow() {
        guard let core, isPaired, syncTask == nil else { return }
        syncState = .syncing
        syncTask = Task.detached(priority: .utility) { [core] in
            let result = Result { try core.sync(address: nil) }
            await MainActor.run {
                self.syncTask = nil
                switch result {
                case .success(let r):
                    self.lastReport = r
                    if r.rejected.isEmpty {
                        self.syncState = .idle(last: Date())
                    } else {
                        self.syncState = .failed(kind: "rejected", message: r.rejected.joined(separator: "\n"))
                    }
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

    // MARK: edits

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
