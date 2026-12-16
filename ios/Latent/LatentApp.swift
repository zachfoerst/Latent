import SwiftUI

@main
struct LatentApp: App {
    @StateObject private var model = AppModel()
    @Environment(\.scenePhase) private var phase
    @State private var openAsset: String?

    init() {
        BackgroundSync.register()
    }

    var body: some Scene {
        WindowGroup {
            LibraryView(openAsset: $openAsset)
                .environmentObject(model)
                .preferredColorScheme(.dark)
                .onChange(of: phase) { _, p in
                    switch p {
                    case .active:
                        model.reload()
                        model.startAutoSync()
                    case .inactive, .background:
                        model.stopAutoSync()
                        BackgroundSync.flushOnBackground(model: model)
                    @unknown default:
                        model.stopAutoSync()
                    }
                }
                .task { await debugAutomation() }
        }
    }

    /// Raw value following `-name` on the command line (UserDefaults would parse `{...}` as a plist).
    static func launchArgument(_ name: String) -> String? {
        let a = ProcessInfo.processInfo.arguments
        guard let i = a.firstIndex(of: "-" + name), i + 1 < a.count else { return nil }
        return a[i + 1]
    }

    /// DEBUG-only launch-argument hooks used to drive the simulator from scripts
    /// (documented in ios/README.md). They call the same model methods as the UI.
    private func debugAutomation() async {
        #if DEBUG
        let d = UserDefaults.standard
        if d.bool(forKey: "LatentOpenFirst") || d.string(forKey: "LatentOpenAsset") != nil {
            for _ in 0..<60 {
                let wanted = d.string(forKey: "LatentOpenAsset")
                if let a = model.assets.first(where: { asset in asset.isReady && (wanted.map { asset.asset_id.hasPrefix($0) } ?? true) }) {
                    if let json = LatentApp.launchArgument("LatentApplyEdit"),
                       var p = try? JSONDecoder().decode(EditParams.self, from: Data(json.utf8)) {
                        p.schema = "latent-edit/v1"
                        model.commit(asset: a.asset_id, params: p)
                    }
                    openAsset = a.asset_id
                    return
                }
                try? await Task.sleep(nanoseconds: 500_000_000)
                model.reload()
            }
        }
        #endif
    }
}
