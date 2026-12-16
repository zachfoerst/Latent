import BackgroundTasks
import Foundation
import UIKit

/// iOS background app-refresh sync (P3-11). Registers `app.latent.mobile.refresh`,
/// reschedules on each run, and performs one `syncNow` while the OS grants time.
enum BackgroundSync {
    static let taskId = "app.latent.mobile.refresh"

    /// Invoked from the background task (and optional expiration UIApplication task).
    static var performSync: (@MainActor () async -> Void)?

    static func register() {
        BGTaskScheduler.shared.register(forTaskWithIdentifier: taskId, using: nil) { task in
            guard let refresh = task as? BGAppRefreshTask else {
                task.setTaskCompleted(success: false)
                return
            }
            handle(refresh)
        }
    }

    static func schedule() {
        let request = BGAppRefreshTaskRequest(identifier: taskId)
        // Ask for another attempt within ~15 minutes; the OS decides the real window.
        request.earliestBeginDate = Date(timeIntervalSinceNow: 15 * 60)
        do {
            try BGTaskScheduler.shared.submit(request)
        } catch {
            // Scheduling is best-effort; foreground sync still runs.
        }
    }

    private static func handle(_ task: BGAppRefreshTask) {
        schedule()
        let work = Task { @MainActor in
            await performSync?()
        }
        task.expirationHandler = { work.cancel() }
        Task {
            _ = await work.result
            task.setTaskCompleted(success: !work.isCancelled)
        }
    }

    /// Short UIApplication background task so pending edits flush when the user leaves.
    static func runBriefSyncIfNeeded(pendingEdits: Int, sync: @escaping @MainActor () async -> Void) {
        guard pendingEdits > 0 else { return }
        var bgTask = UIBackgroundTaskIdentifier.invalid
        bgTask = UIApplication.shared.beginBackgroundTask(withName: "LatentSync") {
            if bgTask != .invalid {
                UIApplication.shared.endBackgroundTask(bgTask)
                bgTask = .invalid
            }
        }
        Task { @MainActor in
            await sync()
            if bgTask != .invalid {
                UIApplication.shared.endBackgroundTask(bgTask)
                bgTask = .invalid
            }
        }
    }
}
