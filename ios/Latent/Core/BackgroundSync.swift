import BackgroundTasks
import UIKit

/// Background sync for the active Mac (P3-11).
///
/// Uses a short `beginBackgroundTask` flush when leaving the foreground, plus a
/// best-effort `BGAppRefreshTask` while suspended. LAN sync often fails when the
/// phone is locked; failures are soft — foreground auto-sync retries.
enum BackgroundSync {
    static let taskId = "app.latent.mobile.sync"

    static func register() {
        BGTaskScheduler.shared.register(forTaskWithIdentifier: taskId, using: nil) { task in
            guard let task = task as? BGAppRefreshTask else {
                task.setTaskCompleted(success: false)
                return
            }
            handle(task)
        }
    }

    static func schedule() {
        let req = BGAppRefreshTaskRequest(identifier: taskId)
        req.earliestBeginDate = Date(timeIntervalSinceNow: 15 * 60)
        try? BGTaskScheduler.shared.submit(req)
    }

    /// Request a few seconds of execution to push/pull once when backgrounding.
    @MainActor
    static func flushOnBackground(model: AppModel) {
        guard model.isPaired, let core = model.core else {
            schedule()
            return
        }
        var bgTask = UIBackgroundTaskIdentifier.invalid
        bgTask = UIApplication.shared.beginBackgroundTask(withName: "LatentSync") {
            if bgTask != .invalid {
                UIApplication.shared.endBackgroundTask(bgTask)
                bgTask = .invalid
            }
        }
        guard bgTask != .invalid else {
            schedule()
            return
        }
        Task.detached(priority: .utility) {
            _ = try? core.sync(address: nil)
            await MainActor.run {
                schedule()
                if bgTask != .invalid {
                    UIApplication.shared.endBackgroundTask(bgTask)
                    bgTask = .invalid
                }
            }
        }
    }

    private static func handle(_ task: BGAppRefreshTask) {
        schedule()
        let work = Task.detached(priority: .utility) {
            // Open a short-lived core using the same Application Support path and Keychain
            // identity the foreground app uses.
            do {
                let dir = try FileManager.default.url(
                    for: .applicationSupportDirectory,
                    in: .userDomainMask,
                    appropriateFor: nil,
                    create: true
                ).appendingPathComponent("Latent", isDirectory: true)
                let core = try Core(
                    directory: dir,
                    identityHex: Keychain.loadOrCreateIdentity(),
                    deviceName: UIDevice.current.name
                )
                _ = try core.sync(address: nil)
                task.setTaskCompleted(success: true)
            } catch {
                task.setTaskCompleted(success: false)
            }
        }
        task.expirationHandler = { work.cancel() }
    }
}
