import SwiftUI

struct LibraryView: View {
    @EnvironmentObject var model: AppModel
    @State private var showMac = false
    @Binding var openAsset: String?

    var body: some View {
        NavigationStack {
            Group {
                if let err = model.startupError {
                    ContentUnavailableView("Latent can't start", systemImage: "exclamationmark.triangle", description: Text(err))
                } else if !model.isPaired && model.assets.isEmpty {
                    ContentUnavailableView {
                        Label("No Mac paired", systemImage: "desktopcomputer")
                    } description: {
                        Text("Pair with Latent on your Mac to browse and edit the photos you share from it. Pairing works on your local network only, with no account.")
                    } actions: {
                        Button("Pair with a Mac") { showMac = true }.buttonStyle(.borderedProminent)
                    }
                } else if model.assets.isEmpty {
                    ContentUnavailableView("Nothing shared yet", systemImage: "photo.on.rectangle",
                                           description: Text("On the Mac, run `latent-syncd share <photo>` to send smart previews to this iPhone."))
                } else {
                    SessionsListView(sessions: Self.groupSessions(model.assets))
                }
            }
            .navigationTitle("Library")
            .navigationDestination(for: String.self) { id in
                if let a = model.assets.first(where: { $0.asset_id == id }), let core = model.core {
                    EditorView(asset: a, core: core)
                }
            }
            .navigationDestination(isPresented: Binding(get: { openAsset != nil }, set: { if !$0 { openAsset = nil } })) {
                if let id = openAsset, let a = model.assets.first(where: { $0.asset_id == id }), let core = model.core {
                    EditorView(asset: a, core: core)
                }
            }
            .toolbar {
                ToolbarItem(placement: .topBarTrailing) {
                    Button { showMac = true } label: { Image(systemName: "desktopcomputer") }
                        .accessibilityLabel("Mac and sync")
                }
            }
            .safeAreaInset(edge: .bottom) { SyncBar() }
            .sheet(isPresented: $showMac) { MacView() }
            .task {
                #if DEBUG
                if !model.isPaired, UserDefaults.standard.string(forKey: "LatentPairAddress") != nil { showMac = true }
                #endif
            }
        }
    }

    /// Group flat assets into Session → folder → photos (mirrors the Mac Session tree).
    static func groupSessions(_ assets: [Asset]) -> [SessionGroup] {
        var bySession: [String: (name: String, folders: [String: [Asset]])] = [:]
        for a in assets {
            let sid = a.session_id.isEmpty ? "_library" : a.session_id
            let sname = a.sessionDisplayName
            var entry = bySession[sid] ?? (name: sname, folders: [:])
            entry.name = sname
            let folderKey = a.folder.isEmpty ? "photos" : a.folder.lowercased()
            entry.folders[folderKey, default: []].append(a)
            bySession[sid] = entry
        }
        let folderOrder = ["capture", "selects", "output", "trash", "photos"]
        return bySession.keys.sorted { a, b in
            bySession[a]!.name.localizedCaseInsensitiveCompare(bySession[b]!.name) == .orderedAscending
        }.map { sid in
            let entry = bySession[sid]!
            let folders = folderOrder.compactMap { key -> FolderGroup? in
                guard let list = entry.folders[key], !list.isEmpty else { return nil }
                let sample = list[0]
                return FolderGroup(
                    id: "\(sid)/\(key)",
                    name: sample.folderDisplayName,
                    wireName: key,
                    assets: list
                )
            } + entry.folders.keys.filter { !folderOrder.contains($0) }.sorted().compactMap { key in
                guard let list = entry.folders[key], !list.isEmpty else { return nil }
                return FolderGroup(id: "\(sid)/\(key)", name: list[0].folderDisplayName, wireName: key, assets: list)
            }
            return SessionGroup(id: sid, name: entry.name, folders: folders)
        }
    }
}

private struct SessionsListView: View {
    let sessions: [SessionGroup]

    var body: some View {
        List {
            ForEach(sessions) { session in
                NavigationLink(value: session) {
                    Label(session.name, systemImage: "folder")
                }
            }
        }
        .navigationDestination(for: SessionGroup.self) { session in
            SessionFoldersView(session: session)
        }
    }
}

private struct SessionFoldersView: View {
    let session: SessionGroup

    var body: some View {
        List {
            ForEach(session.folders) { folder in
                NavigationLink(value: folder) {
                    HStack {
                        Label(folder.name, systemImage: "photo.on.rectangle")
                        Spacer()
                        Text("\(folder.assets.count)")
                            .foregroundStyle(.secondary)
                            .monospacedDigit()
                    }
                }
            }
        }
        .navigationTitle(session.name)
        .navigationDestination(for: FolderGroup.self) { folder in
            FolderGridView(folder: folder)
        }
    }
}

private struct FolderGridView: View {
    @EnvironmentObject var model: AppModel
    let folder: FolderGroup
    private let columns = [GridItem(.adaptive(minimum: 108), spacing: 2)]

    var body: some View {
        ScrollView {
            LazyVGrid(columns: columns, spacing: 2) {
                ForEach(folder.assets) { a in
                    NavigationLink(value: a.asset_id) { Tile(asset: a) }
                        .disabled(!a.isReady)
                }
            }
        }
        .navigationTitle(folder.name)
        .refreshable { model.syncNow() }
    }
}

private struct Tile: View {
    @EnvironmentObject var model: AppModel
    let asset: Asset
    @State private var image: CGImage?

    var body: some View {
        Color(white: 0.12)
            .aspectRatio(1, contentMode: .fit)
            .overlay {
                if let image {
                    Image(decorative: image, scale: 1).resizable().scaledToFill()
                } else if !asset.isReady {
                    VStack(spacing: 6) {
                        ProgressView()
                        Text(asset.preview_state == "partial" ? "Downloading" : "Waiting").font(.caption2).foregroundStyle(.secondary)
                    }
                }
            }
            .overlay(alignment: .bottomLeading) {
                HStack(spacing: 4) {
                    if !asset.editParams.isNeutralAdjustments { Image(systemName: "slider.horizontal.3") }
                    if asset.pending_ops > 0 { Image(systemName: "arrow.up.circle") }
                    if asset.open_conflicts > 0 { Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(.yellow) }
                }
                .font(.caption2).foregroundStyle(.white).padding(4).shadow(radius: 2)
            }
            .clipped()
            .contentShape(Rectangle())
        .onAppear(perform: load)
        .onChange(of: asset) { _, _ in load() }
    }

    private func load() {
        guard asset.isReady, let core = model.core else { return }
        ThumbnailCache.shared.image(core: core, asset: asset, size: 360) { image = $0 }
    }
}

extension EditParams {
    var isNeutralAdjustments: Bool { self == .neutral }
}

/// One line of sync status, always visible at the bottom of the library.
struct SyncBar: View {
    @EnvironmentObject var model: AppModel

    var body: some View {
        HStack(spacing: 8) {
            icon
            Text(text).font(.footnote).lineLimit(1)
            Spacer()
            if model.pendingEdits > 0 {
                Text("\(model.pendingEdits) to send").font(.footnote.monospacedDigit()).foregroundStyle(.secondary)
            }
        }
        .padding(.horizontal, 16).padding(.vertical, 10)
        .background(.bar)
    }

    @ViewBuilder private var icon: some View {
        switch model.syncState {
        case .syncing: ProgressView().controlSize(.small)
        case .idle: Image(systemName: "checkmark.circle").foregroundStyle(.green)
        case .offline: Image(systemName: "wifi.slash").foregroundStyle(.secondary)
        case .failed: Image(systemName: "exclamationmark.triangle").foregroundStyle(.orange)
        case .notPaired: Image(systemName: "link").foregroundStyle(.secondary)
        }
    }

    private var text: String {
        let mac = model.status?.server?.server_name ?? "Mac"
        switch model.syncState {
        case .notPaired: return "Not paired"
        case .syncing: return "Syncing with \(mac)…"
        case .idle(let last):
            guard let last else { return "Paired with \(mac)" }
            return "Synced with \(mac) at \(last.formatted(date: .omitted, time: .shortened))"
        case .offline: return "\(mac) not reachable — edits are kept and sent later"
        case .failed(let kind, let message):
            return kind == "revoked" ? "Access revoked on the Mac — pair again" : message
        }
    }
}
