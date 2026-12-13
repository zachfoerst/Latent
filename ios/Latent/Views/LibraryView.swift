import SwiftUI

struct LibraryView: View {
    @EnvironmentObject var model: AppModel
    @State private var showMac = false
    @State private var showFilters = false
    @Binding var openAsset: String?

    enum SortOption: String, CaseIterable, Identifiable {
        case captureNewest = "Capture Date (Newest)"
        case captureOldest = "Capture Date (Oldest)"
        case fileName = "File Name"
        case camera = "Camera"
        case ratingDesc = "Rating (Highest)"
        case colorLabel = "Color Label"
        var id: String { rawValue }
    }

    enum PickFilter: String, CaseIterable, Identifiable {
        case all = "All"
        case hideRejected = "Hide Rejected"
        case pickedOnly = "Picked Only"
        case rejectedOnly = "Rejected Only"
        var id: String { rawValue }
    }

    @State private var searchText = ""
    @State private var sortBy: SortOption = .captureNewest
    @State private var minRating: Int = 0
    @State private var colorFilter: Int? = nil
    @State private var pickFilter: PickFilter = .all
    @State private var editedOnly: Bool = false

    private var hasActiveFilters: Bool {
        minRating > 0 || colorFilter != nil || pickFilter != .all || editedOnly || !searchText.trimmingCharacters(in: .whitespaces).isEmpty
    }

    private var displayedAssets: [Asset] {
        let query = searchText.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let filtered = model.assets.filter { a in
            if minRating > 0 && a.rating < minRating { return false }
            if let cf = colorFilter, a.color_label != cf { return false }
            switch pickFilter {
            case .all: break
            case .hideRejected: if a.pick_flag == -1 { return false }
            case .pickedOnly: if a.pick_flag != 1 { return false }
            case .rejectedOnly: if a.pick_flag != -1 { return false }
            }
            if editedOnly && a.editParams.isNeutralAdjustments { return false }
            if !query.isEmpty {
                let matchName = a.file_name.lowercased().contains(query)
                let matchCam = a.camera.lowercased().contains(query)
                let matchKw = a.keywords.contains { $0.lowercased().contains(query) }
                if !matchName && !matchCam && !matchKw { return false }
            }
            return true
        }
        return filtered.sorted { lhs, rhs in
            switch sortBy {
            case .captureNewest:
                let lt = lhs.capture_time_unix ?? Int64.min
                let rt = rhs.capture_time_unix ?? Int64.min
                return lt != rt ? lt > rt : lhs.file_name < rhs.file_name
            case .captureOldest:
                let lt = lhs.capture_time_unix ?? Int64.max
                let rt = rhs.capture_time_unix ?? Int64.max
                return lt != rt ? lt < rt : lhs.file_name < rhs.file_name
            case .fileName:
                return lhs.file_name.localizedStandardCompare(rhs.file_name) == .orderedAscending
            case .camera:
                return lhs.camera != rhs.camera ? lhs.camera < rhs.camera : lhs.file_name < rhs.file_name
            case .ratingDesc:
                return lhs.rating != rhs.rating ? lhs.rating > rhs.rating : lhs.file_name < rhs.file_name
            case .colorLabel:
                return lhs.color_label != rhs.color_label ? lhs.color_label > rhs.color_label : lhs.file_name < rhs.file_name
            }
        }
    }

    private func clearFilters() {
        minRating = 0
        colorFilter = nil
        pickFilter = .all
        editedOnly = false
        searchText = ""
    }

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
                    VStack(spacing: 0) {
                        if hasActiveFilters {
                            activeFilterBar
                        }
                        if displayedAssets.isEmpty {
                            ContentUnavailableView {
                                Label("No matching photos", systemImage: "line.3.horizontal.decrease.circle")
                            } description: {
                                Text("Adjust or clear your active filters to see all \(model.assets.count) shared photos.")
                            } actions: {
                                Button("Clear Filters") { clearFilters() }.buttonStyle(.bordered)
                            }
                        } else {
                            SessionsListView(sessions: Self.groupSessions(displayedAssets))
                                .refreshable { model.syncNow() }
                        }
                    }
                }
            }
            .navigationTitle("Library")
            .searchable(text: $searchText, placement: .navigationBarDrawer(displayMode: .automatic), prompt: "Filename, camera, keyword")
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
                if !model.assets.isEmpty {
                    ToolbarItemGroup(placement: .topBarLeading) {
                        Button { showFilters = true } label: {
                            Image(systemName: hasActiveFilters ? "line.3.horizontal.decrease.circle.fill" : "line.3.horizontal.decrease.circle")
                        }
                        .accessibilityLabel("Filter photos")

                        Menu {
                            Picker("Sort by", selection: $sortBy) {
                                ForEach(SortOption.allCases) { opt in
                                    Text(opt.rawValue).tag(opt)
                                }
                            }
                        } label: {
                            Image(systemName: "arrow.up.arrow.down")
                        }
                        .accessibilityLabel("Sort photos")
                    }
                }
                ToolbarItem(placement: .topBarTrailing) {
                    Button { showMac = true } label: { Image(systemName: "desktopcomputer") }
                        .accessibilityLabel("Mac and sync")
                }
            }
            .safeAreaInset(edge: .bottom) { SyncBar() }
            .sheet(isPresented: $showMac) { MacView() }
            .sheet(isPresented: $showFilters) {
                FilterSheet(
                    minRating: $minRating,
                    colorFilter: $colorFilter,
                    pickFilter: $pickFilter,
                    editedOnly: $editedOnly,
                    onClear: clearFilters
                )
            }
            .task {
                #if DEBUG
                if !model.isPaired, UserDefaults.standard.string(forKey: "LatentPairAddress") != nil { showMac = true }
                #endif
            }
        }
    }

    private var activeFilterBar: some View {
        HStack(spacing: 8) {
            Text("\(displayedAssets.count) of \(model.assets.count)")
                .font(.caption.weight(.medium).monospacedDigit())
            if minRating > 0 {
                Text("≥\(minRating)★").font(.caption2).padding(.horizontal, 6).padding(.vertical, 2)
                    .background(Color.yellow.opacity(0.22), in: Capsule())
            }
            if pickFilter != .all {
                Text(pickFilter.rawValue).font(.caption2).padding(.horizontal, 6).padding(.vertical, 2)
                    .background(Color.white.opacity(0.14), in: Capsule())
            }
            if let cf = colorFilter, let cl = ColorLabel(rawValue: cf), cl != .none {
                HStack(spacing: 4) {
                    Circle().fill(cl.swiftUIColor).frame(width: 7, height: 7)
                    Text(cl.name)
                }
                .font(.caption2).padding(.horizontal, 6).padding(.vertical, 2)
                .background(Color.white.opacity(0.14), in: Capsule())
            }
            if editedOnly {
                Text("Edited").font(.caption2).padding(.horizontal, 6).padding(.vertical, 2)
                    .background(Color.white.opacity(0.14), in: Capsule())
            }
            Spacer()
            Button("Clear") { clearFilters() }.font(.caption)
        }
        .padding(.horizontal, 14).padding(.vertical, 6)
        .background(Color(white: 0.11))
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

private struct FilterSheet: View {
    @Binding var minRating: Int
    @Binding var colorFilter: Int?
    @Binding var pickFilter: LibraryView.PickFilter
    @Binding var editedOnly: Bool
    let onClear: () -> Void
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            Form {
                Section("Minimum Rating") {
                    Picker("Rating", selection: $minRating) {
                        Text("Any").tag(0)
                        ForEach(1...5, id: \.self) { n in
                            Text("\(n)★").tag(n)
                        }
                    }
                    .pickerStyle(.segmented)
                }

                Section("Pick Status") {
                    Picker("Flag", selection: $pickFilter) {
                        ForEach(LibraryView.PickFilter.allCases) { f in
                            Text(f.rawValue).tag(f)
                        }
                    }
                    .pickerStyle(.inline)
                    .labelsHidden()
                }

                Section("Color Label") {
                    HStack(spacing: 12) {
                        Button {
                            colorFilter = nil
                        } label: {
                            Text("All")
                                .font(.caption.weight(.medium))
                                .padding(.horizontal, 10).padding(.vertical, 6)
                                .background(colorFilter == nil ? Color.accentColor : Color.white.opacity(0.12), in: Capsule())
                                .foregroundStyle(.white)
                        }
                        .buttonStyle(.plain)

                        ForEach(ColorLabel.allCases.filter { $0 != .none }) { cl in
                            Button {
                                colorFilter = (colorFilter == cl.rawValue) ? nil : cl.rawValue
                            } label: {
                                Circle()
                                    .fill(cl.swiftUIColor)
                                    .frame(width: 26, height: 26)
                                    .overlay {
                                        if colorFilter == cl.rawValue {
                                            Circle().strokeBorder(.white, lineWidth: 2.5)
                                        }
                                    }
                            }
                            .buttonStyle(.plain)
                            .accessibilityLabel(cl.name)
                        }
                    }
                    .padding(.vertical, 4)
                }

                Section {
                    Toggle("Edited photos only", isOn: $editedOnly)
                }

                Section {
                    Button("Clear all filters", role: .destructive) {
                        onClear()
                        dismiss()
                    }
                }
            }
            .navigationTitle("Filter")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button("Done") { dismiss() }
                }
            }
        }
        .presentationDetents([.medium, .large])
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
                    Image(decorative: image, scale: 1)
                        .resizable()
                        .scaledToFill()
                        .opacity(asset.pick_flag == -1 ? 0.45 : 1.0)
                } else if !asset.isReady {
                    VStack(spacing: 6) {
                        ProgressView()
                        Text(asset.preview_state == "partial" ? "Downloading" : "Waiting").font(.caption2).foregroundStyle(.secondary)
                    }
                }
            }
            .overlay(alignment: .topLeading) {
                HStack(spacing: 4) {
                    if asset.colorLabelEnum != .none {
                        Circle()
                            .fill(asset.colorLabelEnum.swiftUIColor)
                            .frame(width: 9, height: 9)
                            .overlay(Circle().stroke(.black.opacity(0.6), lineWidth: 1))
                    }
                    if asset.pick_flag == 1 {
                        Image(systemName: "checkmark.circle.fill")
                            .font(.caption2)
                            .foregroundStyle(.green)
                    } else if asset.pick_flag == -1 {
                        Image(systemName: "xmark.circle.fill")
                            .font(.caption2)
                            .foregroundStyle(.red)
                    }
                }
                .padding(5)
                .shadow(radius: 2)
            }
            .overlay(alignment: .bottomLeading) {
                HStack(spacing: 4) {
                    if !asset.editParams.isNeutralAdjustments { Image(systemName: "slider.horizontal.3") }
                    if asset.pending_ops > 0 { Image(systemName: "arrow.up.circle") }
                    if asset.open_conflicts > 0 { Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(.yellow) }
                }
                .font(.caption2).foregroundStyle(.white).padding(4).shadow(radius: 2)
            }
            .overlay(alignment: .bottomTrailing) {
                if asset.rating > 0 {
                    Text(String(repeating: "★", count: asset.rating))
                        .font(.system(size: 9, weight: .bold))
                        .foregroundStyle(.yellow)
                        .padding(.horizontal, 4).padding(.vertical, 2)
                        .background(.black.opacity(0.5), in: Capsule())
                        .padding(4)
                }
            }
            .clipped()
            .contentShape(Rectangle())
            .contextMenu {
                Section("Flag") {
                    Button { model.setCulling(asset: asset.asset_id, pickFlag: 1) } label: {
                        Label("Pick", systemImage: "checkmark.circle")
                    }
                    Button { model.setCulling(asset: asset.asset_id, pickFlag: -1) } label: {
                        Label("Reject", systemImage: "xmark.circle")
                    }
                    if asset.pick_flag != 0 {
                        Button { model.setCulling(asset: asset.asset_id, pickFlag: 0) } label: {
                            Label("Unflag", systemImage: "circle")
                        }
                    }
                }
                Menu("Rate") {
                    Button("Unrated") { model.setCulling(asset: asset.asset_id, rating: 0) }
                    ForEach(1...5, id: \.self) { n in
                        Button(String(repeating: "★", count: n)) {
                            model.setCulling(asset: asset.asset_id, rating: n)
                        }
                    }
                }
                Menu("Color Label") {
                    ForEach(ColorLabel.allCases) { cl in
                        Button(cl.name) {
                            model.setCulling(asset: asset.asset_id, colorLabel: cl.rawValue)
                        }
                    }
                }
            }
            .onAppear(perform: load)
            .onChange(of: asset) { _, _ in load() }
    }

    private func load() {
        guard asset.isReady, let core = model.core else { return }
        ThumbnailCache.shared.image(core: core, asset: asset, size: 360, colorSpace: model.displayColorSpace) { image = $0 }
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
