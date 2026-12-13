import SwiftUI

struct EditorView: View {
    @EnvironmentObject var model: AppModel
    let asset: Asset
    let core: Core

    enum Tool: String, CaseIterable, Identifiable {
        case light = "Light", color = "Color", crop = "Crop"
        var id: String { rawValue }
    }

    @StateObject private var renderer: LiveRenderer
    @State private var params: EditParams
    @State private var committed: EditParams
    @State private var tool: Tool = .light
    @State private var showBefore = false
    @State private var canvas: CGSize = .zero
    @State private var exportURL: URL?
    @State private var exportError: String?
    @State private var exporting = false
    @State private var meta: PreviewMetadata?

    init(asset: Asset, core: Core) {
        self.asset = asset
        self.core = core
        _renderer = StateObject(wrappedValue: LiveRenderer(core: core, asset: asset.asset_id))
        let p = (try? core.params(asset: asset.asset_id)) ?? asset.editParams
        _params = State(initialValue: p)
        _committed = State(initialValue: p)
    }

    private var conflicts: [Conflict] { model.conflicts.filter { $0.asset_id == asset.asset_id } }

    var body: some View {
        VStack(spacing: 0) {
            ForEach(conflicts) { c in ConflictBanner(conflict: c) }
            canvasView
            controls
        }
        .background(Color.black)
        .navigationTitle(asset.file_name)
        .navigationBarTitleDisplayMode(.inline)
        .toolbarBackground(.visible, for: .navigationBar)
        .toolbar {
            ToolbarItemGroup(placement: .topBarTrailing) {
                Menu {
                    Button("Reset all adjustments", role: .destructive) { params = .neutral; commit() }
                    Divider()
                    Button { Task { await export() } } label: {
                        Label("Export JPEG (preview resolution)", systemImage: "square.and.arrow.up")
                    }
                } label: { Image(systemName: "ellipsis.circle") }
            }
        }
        .sheet(item: Binding(get: { exportURL.map(ExportItem.init) }, set: { if $0 == nil { exportURL = nil } })) { item in
            ExportSheet(url: item.url, meta: meta)
        }
        .alert("Export failed", isPresented: Binding(get: { exportError != nil }, set: { if !$0 { exportError = nil } })) {
            Button("OK") { exportError = nil }
        } message: { Text(exportError ?? "") }
        .onAppear { meta = try? core.previewMetadata(asset: asset.asset_id) }
        .onChange(of: asset.params) { _, _ in
            // A sync brought new server values for fields we are not editing.
            if let fresh = try? core.params(asset: asset.asset_id), fresh != committed {
                committed = fresh
                params = fresh
                requestRender()
            }
        }
    }

    // MARK: canvas

    private var displayParams: EditParams {
        let base = showBefore ? params.before : params
        return tool == .crop ? base.uncropped : base
    }

    private var canvasView: some View {
        GeometryReader { geo in
            ZStack {
                if let img = renderer.image {
                    Image(decorative: img, scale: UIScreen.main.scale)
                        .resizable()
                        .scaledToFit()
                        .overlay {
                            if tool == .crop {
                                GeometryReader { g in CropOverlay(crop: $params.crop, aspect: nil, onCommit: commit).frame(width: g.size.width, height: g.size.height) }
                            }
                        }
                } else if let e = renderer.error {
                    Text(e).foregroundStyle(.secondary).padding()
                } else {
                    ProgressView()
                }
                VStack {
                    Spacer()
                    HStack {
                        Text(showBefore ? "Before" : "Preview \(meta.map { "\($0.width)×\($0.height)" } ?? "")")
                            .font(.caption2.weight(.medium))
                            .padding(.horizontal, 8).padding(.vertical, 4)
                            .background(.black.opacity(0.55), in: Capsule())
                            .foregroundStyle(.white)
                        Spacer()
                        Button {} label: {
                            Image(systemName: "rectangle.lefthalf.inset.filled")
                                .padding(8).background(.black.opacity(0.55), in: Circle()).foregroundStyle(.white)
                        }
                        .accessibilityLabel("Hold to show before")
                        .simultaneousGesture(DragGesture(minimumDistance: 0)
                            .onChanged { _ in if !showBefore { showBefore = true; requestRender() } }
                            .onEnded { _ in showBefore = false; requestRender() })
                    }
                    .padding(10)
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .onAppear { canvas = geo.size; requestRender() }
            .onChange(of: geo.size) { _, s in canvas = s; requestRender() }
        }
        .padding(.vertical, 8)
    }

    private func requestRender() {
        let scale = UIScreen.main.scale
        let w = Int(max(canvas.width, 100) * scale)
        let h = Int(max(canvas.height, 100) * scale)
        renderer.request(displayParams, maxWidth: w, maxHeight: h)
    }

    // MARK: controls

    private var controls: some View {
        VStack(spacing: 10) {
            Picker("Tool", selection: $tool) {
                ForEach(Tool.allCases) { Text($0.rawValue).tag($0) }
            }
            .pickerStyle(.segmented)
            .onChange(of: tool) { _, _ in requestRender() }

            switch tool {
            case .light:
                ParamSlider(label: "Exposure", value: $params.exposure, range: -5...5, format: "%+.2f EV", step: 0.01,
                            onChange: requestRender, onCommit: commit)
                ParamSlider(label: "Contrast", value: $params.contrast, range: -100...100, format: "%+.0f", step: 1,
                            onChange: requestRender, onCommit: commit)
            case .color:
                ParamSlider(label: "Temperature", value: $params.temperature, range: -100...100, format: "%+.0f", step: 1,
                            onChange: requestRender, onCommit: commit)
                ParamSlider(label: "Tint", value: $params.tint, range: -100...100, format: "%+.0f", step: 1,
                            onChange: requestRender, onCommit: commit)
                ParamSlider(label: "Saturation", value: $params.saturation, range: -100...100, format: "%+.0f", step: 1,
                            onChange: requestRender, onCommit: commit)
            case .crop:
                CropControls(crop: $params.crop, sourceAspect: Double(asset.source_width) / Double(max(asset.source_height, 1)),
                             onCommit: commit)
            }
            HStack {
                Text(params == committed ? "Saved on this iPhone" : "Editing…")
                Spacer()
                Text(String(format: "%.0f ms", renderer.lastMillis)).monospacedDigit()
            }
            .font(.caption2).foregroundStyle(.secondary)
        }
        .padding(.horizontal, 16).padding(.bottom, 12).padding(.top, 4)
        .background(Color(white: 0.08))
        .environment(\.colorScheme, .dark)
    }

    private func commit() {
        requestRender()
        guard params != committed else { return }
        committed = params
        model.commit(asset: asset.asset_id, params: params)
    }

    // MARK: export

    private func export() async {
        guard !exporting else { return }
        exporting = true
        defer { exporting = false }
        let p = params
        let a = asset
        do {
            let url = try await Task.detached(priority: .userInitiated) { [core] in
                try Exporter.exportJPEG(core: core, asset: a, params: p)
            }.value
            exportURL = url
        } catch {
            exportError = error.localizedDescription
        }
    }
}

private struct ExportItem: Identifiable {
    let url: URL
    var id: String { url.path }
}

/// A labelled slider. Live changes re-render; releasing commits (persist + queue sync).
struct ParamSlider: View {
    let label: String
    @Binding var value: Double
    let range: ClosedRange<Double>
    let format: String
    let step: Double
    let onChange: () -> Void
    let onCommit: () -> Void

    var body: some View {
        VStack(spacing: 2) {
            HStack {
                Text(label).font(.subheadline)
                Spacer()
                Text(String(format: format, value)).font(.subheadline.monospacedDigit()).foregroundStyle(.secondary)
            }
            .contentShape(Rectangle())
            .onTapGesture(count: 2) { value = 0; onCommit() }
            Slider(value: $value, in: range, step: step) { editing in
                if !editing { onCommit() }
            }
            .onChange(of: value) { _, _ in onChange() }
            .accessibilityLabel(label)
        }
    }
}

struct ConflictBanner: View {
    @EnvironmentObject var model: AppModel
    let conflict: Conflict

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Label("\(conflict.field.capitalized) was changed on the Mac and on this iPhone", systemImage: "exclamationmark.triangle.fill")
                .font(.footnote.weight(.semibold))
            Text("Mac: \(conflict.mac_value.description) (rev \(conflict.mac_revision))   iPhone: \(conflict.device_value.description)")
                .font(.footnote.monospacedDigit())
            HStack {
                Button("Keep Mac") { model.resolve(conflict, keepDevice: false) }
                Button("Keep iPhone") { model.resolve(conflict, keepDevice: true) }
            }
            .buttonStyle(.bordered).controlSize(.small)
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color.yellow.opacity(0.18))
        .foregroundStyle(.white)
    }
}
