import SwiftUI

struct EditorView: View {
    @EnvironmentObject var model: AppModel
    let asset: Asset
    let core: Core

    enum Tool: String, CaseIterable, Identifiable {
        case light = "Light", color = "Color", detail = "Detail", optics = "Optics", crop = "Crop", cull = "Cull"
        var id: String { rawValue }
    }

    enum HslBandPicker: String, CaseIterable, Identifiable {
        case red = "Red", orange = "Orange", yellow = "Yellow", green = "Green"
        case aqua = "Aqua", blue = "Blue", purple = "Purple", magenta = "Magenta"
        var id: String { rawValue }
    }

    @StateObject private var renderer: LiveRenderer
    @State private var params: EditParams
    @State private var committed: EditParams
    @State private var history: HistoryState = .empty
    @State private var tool: Tool = .light
    @State private var hslBand: HslBandPicker = .red
    @State private var showBefore = false
    @State private var splitView = false
    @State private var splitRatio: CGFloat = 0.5
    @State private var canvas: CGSize = .zero
    @State private var showExport = false
    @State private var showInfo = false
    @State private var showPresets = false
    @State private var meta: PreviewMetadata?

    // Zoom & pan state (active when not cropping or split-viewing).
    @State private var zoomScale: CGFloat = 1.0
    @State private var steadyZoom: CGFloat = 1.0
    @State private var panOffset: CGSize = .zero
    @State private var steadyPan: CGSize = .zero

    init(asset: Asset, core: Core) {
        self.asset = asset
        self.core = core
        _renderer = StateObject(wrappedValue: LiveRenderer(core: core, asset: asset.asset_id))
        let p = (try? core.params(asset: asset.asset_id)) ?? asset.editParams
        _params = State(initialValue: p)
        _committed = State(initialValue: p)
    }

    /// Always read live asset state from `AppModel` so culling & sync updates reflect immediately.
    private var liveAsset: Asset {
        model.assets.first(where: { $0.asset_id == asset.asset_id }) ?? asset
    }

    private var conflicts: [Conflict] { model.conflicts.filter { $0.asset_id == asset.asset_id } }

    var body: some View {
        VStack(spacing: 0) {
            ForEach(conflicts) { c in ConflictBanner(conflict: c) }
            canvasView
            controls
        }
        .background(Color.black)
        .navigationTitle(liveAsset.file_name)
        .navigationBarTitleDisplayMode(.inline)
        .toolbarBackground(.visible, for: .navigationBar)
        .toolbar {
            ToolbarItemGroup(placement: .topBarTrailing) {
                Button { performUndo() } label: { Image(systemName: "arrow.uturn.backward") }
                    .disabled(!history.can_undo)
                    .accessibilityLabel("Undo")

                Button { performRedo() } label: { Image(systemName: "arrow.uturn.forward") }
                    .disabled(!history.can_redo)
                    .accessibilityLabel("Redo")

                Button { showInfo = true } label: { Image(systemName: "info.circle") }
                    .accessibilityLabel("Photo info")

                Menu {
                    Button { showExport = true } label: {
                        Label("Export JPEG (preview resolution)", systemImage: "square.and.arrow.up")
                    }
                    Button { showPresets = true } label: {
                        Label("Apply Preset", systemImage: "slider.horizontal.3")
                    }
                    Button {
                        model.copiedAdjustments = params
                    } label: {
                        Label("Copy Adjustments", systemImage: "doc.on.doc")
                    }
                    Button {
                        pasteAdjustments()
                    } label: {
                        Label("Paste Adjustments", systemImage: "doc.on.clipboard")
                    }
                    .disabled(model.copiedAdjustments == nil)
                    Divider()
                    Button("Reset all adjustments", role: .destructive) { params = .neutral; commit() }
                } label: { Image(systemName: "ellipsis.circle") }
            }
        }
        .sheet(isPresented: $showExport) {
            ExportSheet(core: core, asset: liveAsset, params: params, meta: meta)
        }
        .sheet(isPresented: $showInfo) {
            PhotoInfoSheet(asset: liveAsset, meta: meta, displayColorSpace: model.displayColorSpace)
        }
        .sheet(isPresented: $showPresets) {
            PresetPickerSheet(presets: model.presets()) { preset in
                applyPreset(preset.id)
            }
        }
        .onAppear {
            meta = try? core.previewMetadata(asset: asset.asset_id)
            refreshHistory()
        }
        .onChange(of: liveAsset.params) { _, _ in
            // A sync brought new server values for fields we are not editing.
            if let fresh = try? core.params(asset: asset.asset_id), fresh != committed {
                committed = fresh
                params = fresh
                refreshHistory()
                requestRender()
            }
        }
    }

    // MARK: canvas

    private var displayParams: EditParams {
        let base = showBefore ? params.before : params
        return tool == .crop ? base.uncropped : base
    }

    private var splitBeforeParams: EditParams? {
        guard splitView && tool != .crop && !showBefore else { return nil }
        return params.before
    }

    private var statusBadgeText: String {
        if showBefore { return "Before" }
        if splitView && tool != .crop { return "Before / After" }
        let dims = meta.map { "\($0.width)×\($0.height)" } ?? ""
        return "Preview \(dims) · \(model.displayColorSpace.label)"
    }

    private var canvasView: some View {
        GeometryReader { geo in
            ZStack {
                if let img = renderer.image {
                    imageLayer(img)
                        .scaleEffect(canZoom ? zoomScale : 1.0)
                        .offset(canZoom ? panOffset : .zero)
                        .gesture(canZoom ? zoomGesture : nil)
                        .simultaneousGesture(canZoom && zoomScale > 1.01 ? panGesture : nil)
                        .onTapGesture(count: 2) {
                            guard canZoom else { return }
                            withAnimation(.easeInOut(duration: 0.2)) {
                                if zoomScale > 1.05 {
                                    resetZoom()
                                } else {
                                    zoomScale = 2.5
                                    steadyZoom = 2.5
                                }
                            }
                        }
                } else if let e = renderer.error {
                    Text(e).foregroundStyle(.secondary).padding()
                } else {
                    ProgressView()
                }
                VStack {
                    Spacer()
                    HStack(spacing: 8) {
                        Text(statusBadgeText)
                            .font(.caption2.weight(.medium))
                            .padding(.horizontal, 8).padding(.vertical, 4)
                            .background(.black.opacity(0.55), in: Capsule())
                            .foregroundStyle(.white)
                        if zoomScale > 1.05 && canZoom {
                            Button {
                                withAnimation(.easeInOut(duration: 0.2)) { resetZoom() }
                            } label: {
                                Text(String(format: "%.1f×", zoomScale))
                                    .font(.caption2.weight(.medium).monospacedDigit())
                                    .padding(.horizontal, 8).padding(.vertical, 4)
                                    .background(.black.opacity(0.55), in: Capsule())
                                    .foregroundStyle(.white)
                            }
                        }
                        Spacer()
                        if tool != .crop {
                            Button {
                                splitView.toggle()
                                if splitView { resetZoom() }
                                requestRender()
                            } label: {
                                Image(systemName: "square.split.2x1")
                                    .padding(8)
                                    .background(splitView ? Color.accentColor : Color.black.opacity(0.55), in: Circle())
                                    .foregroundStyle(.white)
                            }
                            .accessibilityLabel("Toggle before and after split view")
                        }
                        Button {} label: {
                            Image(systemName: "rectangle.lefthalf.inset.filled")
                                .padding(8)
                                .background(showBefore ? Color.accentColor : Color.black.opacity(0.55), in: Circle())
                                .foregroundStyle(.white)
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
            .clipped()
            .onAppear { canvas = geo.size; requestRender() }
            .onChange(of: geo.size) { _, s in canvas = s; requestRender() }
        }
        .padding(.vertical, 8)
    }

    @ViewBuilder
    private func imageLayer(_ img: CGImage) -> some View {
        Image(decorative: img, scale: UIScreen.main.scale)
            .resizable()
            .scaledToFit()
            .overlay {
                if tool == .crop {
                    GeometryReader { g in
                        CropOverlay(crop: $params.crop, aspect: nil, onCommit: commit)
                            .frame(width: g.size.width, height: g.size.height)
                    }
                } else if splitView, !showBefore, let beforeImg = renderer.beforeImage {
                    GeometryReader { g in
                        SplitCompareOverlay(beforeImage: beforeImg, ratio: $splitRatio)
                            .frame(width: g.size.width, height: g.size.height)
                    }
                }
            }
    }

    private var canZoom: Bool { tool != .crop && !splitView }

    private var zoomGesture: some Gesture {
        MagnificationGesture()
            .onChanged { v in
                zoomScale = min(max(1.0, steadyZoom * v), 5.0)
                if zoomScale <= 1.01 {
                    panOffset = .zero
                    steadyPan = .zero
                }
            }
            .onEnded { _ in
                steadyZoom = zoomScale
                if zoomScale <= 1.05 { resetZoom() }
            }
    }

    private var panGesture: some Gesture {
        DragGesture()
            .onChanged { v in
                panOffset = CGSize(width: steadyPan.width + v.translation.width, height: steadyPan.height + v.translation.height)
            }
            .onEnded { _ in
                steadyPan = panOffset
            }
    }

    private func resetZoom() {
        zoomScale = 1.0
        steadyZoom = 1.0
        panOffset = .zero
        steadyPan = .zero
    }

    private func requestRender() {
        let scale = UIScreen.main.scale
        let w = Int(max(canvas.width, 100) * scale)
        let h = Int(max(canvas.height, 100) * scale)
        renderer.request(
            displayParams,
            beforeParams: splitBeforeParams,
            maxWidth: w,
            maxHeight: h,
            colorSpace: model.displayColorSpace
        )
    }

    // MARK: controls

    private var temperatureFormattedValue: String {
        if let asShot = meta?.as_shot_kelvin, asShot > 0 {
            let k = Core.kelvinLabel(asShot: asShot, temperature: params.temperature)
            if k > 0 {
                let rounded = Int((k / 10.0).rounded()) * 10
                return "\(rounded) K"
            }
        }
        return String(format: "%+.0f mired", params.temperature)
    }

    private var controls: some View {
        VStack(spacing: 10) {
            Picker("Tool", selection: $tool) {
                ForEach(Tool.allCases) { Text($0.rawValue).tag($0) }
            }
            .pickerStyle(.segmented)
            .onChange(of: tool) { _, newTool in
                if newTool == .crop { resetZoom() }
                requestRender()
            }

            switch tool {
            case .light:
                ScrollView {
                    VStack(spacing: 8) {
                        ParamSlider(label: "Exposure", value: $params.exposure, range: -5...5, valueText: String(format: "%+.2f EV", params.exposure), step: 0.01,
                                    onChange: requestRender, onCommit: commit)
                        ParamSlider(label: "Contrast", value: $params.contrast, range: -100...100, valueText: String(format: "%+.0f", params.contrast), step: 1,
                                    onChange: requestRender, onCommit: commit)
                        ParamSlider(label: "Highlights", value: $params.highlights, range: -100...100, valueText: String(format: "%+.0f", params.highlights), step: 1,
                                    onChange: requestRender, onCommit: commit)
                        ParamSlider(label: "Shadows", value: $params.shadows, range: -100...100, valueText: String(format: "%+.0f", params.shadows), step: 1,
                                    onChange: requestRender, onCommit: commit)
                        ParamSlider(label: "Whites", value: $params.whites, range: -100...100, valueText: String(format: "%+.0f", params.whites), step: 1,
                                    onChange: requestRender, onCommit: commit)
                        ParamSlider(label: "Blacks", value: $params.blacks, range: -100...100, valueText: String(format: "%+.0f", params.blacks), step: 1,
                                    onChange: requestRender, onCommit: commit)
                        Divider()
                        ParamSlider(label: "Levels Black", value: $params.levels.black, range: 0...0.95, valueText: String(format: "%.0f%%", params.levels.black * 100), step: 0.01,
                                    onChange: requestRender, onCommit: commit)
                        ParamSlider(label: "Levels Gamma", value: $params.levels.gamma, range: 0.2...3.0, valueText: String(format: "%.2f", params.levels.gamma), step: 0.01,
                                    onChange: requestRender, onCommit: commit)
                        ParamSlider(label: "Levels White", value: $params.levels.white, range: 0.05...1.0, valueText: String(format: "%.0f%%", params.levels.white * 100), step: 0.01,
                                    onChange: requestRender, onCommit: commit)
                    }
                }
                .frame(maxHeight: 210)
            case .color:
                ScrollView {
                    VStack(spacing: 8) {
                        HStack {
                            Text("Look").font(.subheadline)
                            Spacer()
                            Picker("Look", selection: $params.look) {
                                ForEach(EditLook.allCases) { Text($0.label).tag($0) }
                            }
                            .pickerStyle(.segmented)
                            .frame(maxWidth: 260)
                            .onChange(of: params.look) { _, _ in commit() }
                        }
                        ParamSlider(label: "Temperature", value: $params.temperature, range: -100...100, valueText: temperatureFormattedValue, step: 1,
                                    onChange: requestRender, onCommit: commit)
                        if let asShot = meta?.as_shot_kelvin, asShot > 0 {
                            HStack {
                                Text("As shot ≈ \(Int((asShot / 10.0).rounded()) * 10) K · stored as relative mireds")
                                    .font(.caption2).foregroundStyle(.secondary)
                                Spacer()
                            }
                        }
                        ParamSlider(label: "Tint", value: $params.tint, range: -100...100, valueText: String(format: "%+.0f", params.tint), step: 1,
                                    onChange: requestRender, onCommit: commit)
                        ParamSlider(label: "Saturation", value: $params.saturation, range: -100...100, valueText: String(format: "%+.0f", params.saturation), step: 1,
                                    onChange: requestRender, onCommit: commit)
                        Divider()
                        HStack {
                            Text("HSL Band").font(.subheadline)
                            Spacer()
                            Picker("HSL Band", selection: $hslBand) {
                                ForEach(HslBandPicker.allCases) { Text($0.rawValue).tag($0) }
                            }
                            .pickerStyle(.menu)
                        }
                        ParamSlider(label: "Hue", value: hslBinding(\.hue), range: -100...100, valueText: String(format: "%+.0f", currentHslBand.hue), step: 1,
                                    onChange: requestRender, onCommit: commit)
                        ParamSlider(label: "Band Sat", value: hslBinding(\.saturation), range: -100...100, valueText: String(format: "%+.0f", currentHslBand.saturation), step: 1,
                                    onChange: requestRender, onCommit: commit)
                        ParamSlider(label: "Band Lum", value: hslBinding(\.luminance), range: -100...100, valueText: String(format: "%+.0f", currentHslBand.luminance), step: 1,
                                    onChange: requestRender, onCommit: commit)
                    }
                }
                .frame(maxHeight: 210)
            case .detail:
                ScrollView {
                    VStack(spacing: 8) {
                        ParamSlider(label: "Clarity", value: $params.clarity, range: -100...100, valueText: String(format: "%+.0f", params.clarity), step: 1,
                                    onChange: requestRender, onCommit: commit)
                        ParamSlider(label: "Sharpen", value: $params.sharpen_amount, range: 0...150, valueText: String(format: "%.0f", params.sharpen_amount), step: 1,
                                    onChange: requestRender, onCommit: commit)
                        ParamSlider(label: "Radius", value: $params.sharpen_radius, range: 0.5...3.0, valueText: String(format: "%.1f px", params.sharpen_radius), step: 0.1,
                                    onChange: requestRender, onCommit: commit)
                        ParamSlider(label: "Threshold", value: $params.sharpen_threshold, range: 0...50, valueText: String(format: "%.0f", params.sharpen_threshold), step: 1,
                                    onChange: requestRender, onCommit: commit)
                        ParamSlider(label: "Luma NR", value: $params.luma_nr, range: 0...100, valueText: String(format: "%.0f", params.luma_nr), step: 1,
                                    onChange: requestRender, onCommit: commit)
                        ParamSlider(label: "Chroma NR", value: $params.chroma_nr, range: 0...100, valueText: String(format: "%.0f", params.chroma_nr), step: 1,
                                    onChange: requestRender, onCommit: commit)
                    }
                }
                .frame(maxHeight: 210)
            case .optics:
                ScrollView {
                    VStack(spacing: 8) {
                        ParamSlider(label: "Distortion", value: $params.optics.distortion, range: -100...100, valueText: String(format: "%+.0f", params.optics.distortion), step: 1,
                                    onChange: requestRender, onCommit: commit)
                        ParamSlider(label: "Vignette", value: $params.optics.vignette, range: -100...100, valueText: String(format: "%+.0f", params.optics.vignette), step: 1,
                                    onChange: requestRender, onCommit: commit)
                        ParamSlider(label: "Midpoint", value: $params.optics.vignette_midpoint, range: 0...100, valueText: String(format: "%.0f", params.optics.vignette_midpoint), step: 1,
                                    onChange: requestRender, onCommit: commit)
                        ParamSlider(label: "Red/Cyan CA", value: $params.optics.ca_red, range: -100...100, valueText: String(format: "%+.0f", params.optics.ca_red), step: 1,
                                    onChange: requestRender, onCommit: commit)
                        ParamSlider(label: "Blue/Yel CA", value: $params.optics.ca_blue, range: -100...100, valueText: String(format: "%+.0f", params.optics.ca_blue), step: 1,
                                    onChange: requestRender, onCommit: commit)
                        ParamSlider(label: "Defringe Prp", value: $params.optics.defringe_purple, range: 0...100, valueText: String(format: "%.0f", params.optics.defringe_purple), step: 1,
                                    onChange: requestRender, onCommit: commit)
                        ParamSlider(label: "Defringe Grn", value: $params.optics.defringe_green, range: 0...100, valueText: String(format: "%.0f", params.optics.defringe_green), step: 1,
                                    onChange: requestRender, onCommit: commit)
                        Toggle("Auto-crop distortion corners", isOn: $params.optics.auto_scale)
                            .font(.subheadline)
                            .onChange(of: params.optics.auto_scale) { _, _ in commit() }
                    }
                }
                .frame(maxHeight: 210)
            case .crop:
                CropControls(crop: $params.crop, sourceAspect: Double(liveAsset.source_width) / Double(max(liveAsset.source_height, 1)),
                             onCommit: commit)
            case .cull:
                CullControls(asset: liveAsset)
            }
            HStack {
                Text(params == committed ? "Saved on this iPhone · Rev \(liveAsset.server_revision)" : "Editing…")
                Spacer()
                Text(String(format: "%.0f ms", renderer.lastMillis)).monospacedDigit()
            }
            .font(.caption2).foregroundStyle(.secondary)
        }
        .padding(.horizontal, 16).padding(.bottom, 12).padding(.top, 4)
        .background(Color(white: 0.08))
        .environment(\.colorScheme, .dark)
    }

    private var currentHslBand: EditParams.HslBand {
        switch hslBand {
        case .red: return params.hsl.red
        case .orange: return params.hsl.orange
        case .yellow: return params.hsl.yellow
        case .green: return params.hsl.green
        case .aqua: return params.hsl.aqua
        case .blue: return params.hsl.blue
        case .purple: return params.hsl.purple
        case .magenta: return params.hsl.magenta
        }
    }

    private func hslBinding(_ kp: WritableKeyPath<EditParams.HslBand, Double>) -> Binding<Double> {
        Binding(
            get: { currentHslBand[keyPath: kp] },
            set: { newValue in
                switch hslBand {
                case .red: params.hsl.red[keyPath: kp] = newValue
                case .orange: params.hsl.orange[keyPath: kp] = newValue
                case .yellow: params.hsl.yellow[keyPath: kp] = newValue
                case .green: params.hsl.green[keyPath: kp] = newValue
                case .aqua: params.hsl.aqua[keyPath: kp] = newValue
                case .blue: params.hsl.blue[keyPath: kp] = newValue
                case .purple: params.hsl.purple[keyPath: kp] = newValue
                case .magenta: params.hsl.magenta[keyPath: kp] = newValue
                }
            }
        )
    }

    private func refreshHistory() {
        history = model.historyState(asset: asset.asset_id)
    }

    private func commit() {
        requestRender()
        guard params != committed else { return }
        committed = params
        model.commit(asset: asset.asset_id, params: params)
        refreshHistory()
    }

    private func performUndo() {
        if let next = model.undo(asset: asset.asset_id) {
            committed = next
            params = next
            refreshHistory()
            requestRender()
        }
    }

    private func performRedo() {
        if let next = model.redo(asset: asset.asset_id) {
            committed = next
            params = next
            refreshHistory()
            requestRender()
        }
    }

    private func applyPreset(_ presetId: String) {
        if let next = model.applyPreset(asset: asset.asset_id, presetId: presetId) {
            committed = next
            params = next
            refreshHistory()
            requestRender()
        }
    }

    private func pasteAdjustments() {
        guard let copied = model.copiedAdjustments else { return }
        if let next = model.pasteAdjustments(asset: asset.asset_id, params: copied) {
            committed = next
            params = next
            refreshHistory()
            requestRender()
        }
    }
}

private struct PresetPickerSheet: View {
    let presets: [EditPresetInfo]
    let onPick: (EditPresetInfo) -> Void
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            List(presets) { preset in
                Button {
                    onPick(preset)
                    dismiss()
                } label: {
                    VStack(alignment: .leading, spacing: 4) {
                        Text(preset.name).font(.headline)
                        if !preset.description.isEmpty {
                            Text(preset.description)
                                .font(.footnote)
                                .foregroundStyle(.secondary)
                        }
                    }
                }
            }
            .navigationTitle("Presets")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { dismiss() }
                }
            }
        }
    }
}

/// Interactive draggable vertical Before/After divider rendered directly over the After image.
private struct SplitCompareOverlay: View {
    let beforeImage: CGImage
    @Binding var ratio: CGFloat

    var body: some View {
        GeometryReader { g in
            let w = g.size.width
            let h = g.size.height
            let splitX = min(max(0.05, ratio), 0.95) * w

            ZStack(alignment: .topLeading) {
                Image(decorative: beforeImage, scale: UIScreen.main.scale)
                    .resizable()
                    .scaledToFit()
                    .frame(width: w, height: h)
                    .mask(alignment: .leading) {
                        Rectangle().frame(width: splitX, height: h)
                    }
                    .allowsHitTesting(false)

                HStack {
                    Text("Before")
                        .font(.caption2.weight(.semibold))
                        .padding(.horizontal, 7).padding(.vertical, 3)
                        .background(.black.opacity(0.6), in: Capsule())
                        .foregroundStyle(.white)
                    Spacer()
                    Text("After")
                        .font(.caption2.weight(.semibold))
                        .padding(.horizontal, 7).padding(.vertical, 3)
                        .background(.black.opacity(0.6), in: Capsule())
                        .foregroundStyle(.white)
                }
                .padding(8)
                .allowsHitTesting(false)

                Rectangle()
                    .fill(Color.white.opacity(0.9))
                    .frame(width: 2, height: h)
                    .position(x: splitX, y: h / 2)
                    .shadow(radius: 2)
                    .allowsHitTesting(false)

                Circle()
                    .fill(Color.white)
                    .frame(width: 30, height: 30)
                    .overlay {
                        Image(systemName: "arrow.left.and.right")
                            .font(.caption2.weight(.bold))
                            .foregroundStyle(.black)
                    }
                    .shadow(radius: 3)
                    .frame(width: 56, height: 56)
                    .contentShape(Rectangle())
                    .position(x: splitX, y: h / 2)
                    .gesture(
                        DragGesture(minimumDistance: 0)
                            .onChanged { v in
                                guard w > 0 else { return }
                                ratio = min(max(0.05, v.location.x / w), 0.95)
                            }
                    )
            }
        }
    }
}

/// Rating, Pick/Reject flag, Color Label, and Keywords controls inside the editor.
private struct CullControls: View {
    @EnvironmentObject var model: AppModel
    let asset: Asset

    var body: some View {
        VStack(spacing: 12) {
            HStack {
                Text("Rating").font(.subheadline)
                Spacer()
                HStack(spacing: 6) {
                    ForEach(1...5, id: \.self) { star in
                        Button {
                            let next = (asset.rating == star) ? 0 : star
                            model.setCulling(asset: asset.asset_id, rating: next)
                        } label: {
                            Image(systemName: star <= asset.rating ? "star.fill" : "star")
                                .font(.title3)
                                .foregroundStyle(star <= asset.rating ? .yellow : .secondary)
                        }
                        .buttonStyle(.plain)
                        .accessibilityLabel("\(star) stars")
                    }
                }
            }

            HStack {
                Text("Flag").font(.subheadline)
                Spacer()
                Picker("Flag", selection: Binding(
                    get: { asset.pick_flag },
                    set: { model.setCulling(asset: asset.asset_id, pickFlag: $0) }
                )) {
                    Text("Reject").tag(-1)
                    Text("None").tag(0)
                    Text("Pick").tag(1)
                }
                .pickerStyle(.segmented)
                .frame(maxWidth: 220)
            }

            HStack {
                Text("Label").font(.subheadline)
                Spacer()
                HStack(spacing: 10) {
                    ForEach(ColorLabel.allCases) { cl in
                        Button {
                            model.setCulling(asset: asset.asset_id, colorLabel: cl.rawValue)
                        } label: {
                            if cl == .none {
                                Image(systemName: "slash.circle")
                                    .font(.title3)
                                    .foregroundStyle(asset.color_label == 0 ? .white : .secondary)
                            } else {
                                Circle()
                                    .fill(cl.swiftUIColor)
                                    .frame(width: 22, height: 22)
                                    .overlay {
                                        if asset.color_label == cl.rawValue {
                                            Circle().strokeBorder(.white, lineWidth: 2.5)
                                        }
                                    }
                            }
                        }
                        .buttonStyle(.plain)
                        .accessibilityLabel(cl.name)
                    }
                }
            }

            if !asset.keywords.isEmpty {
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 6) {
                        ForEach(asset.keywords, id: \.self) { kw in
                            Text(kw)
                                .font(.caption2)
                                .padding(.horizontal, 8).padding(.vertical, 3)
                                .background(Color.white.opacity(0.12), in: Capsule())
                        }
                    }
                }
            }
        }
        .padding(.vertical, 2)
    }
}

/// A labelled slider. Live changes re-render; releasing commits (persist + queue sync).
struct ParamSlider: View {
    let label: String
    @Binding var value: Double
    let range: ClosedRange<Double>
    let valueText: String
    let step: Double
    let onChange: () -> Void
    let onCommit: () -> Void

    var body: some View {
        VStack(spacing: 2) {
            HStack {
                Text(label).font(.subheadline)
                Spacer()
                Text(valueText).font(.subheadline.monospacedDigit()).foregroundStyle(.secondary)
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
            Label("\(conflict.displayField) was changed on the Mac and on this iPhone", systemImage: "exclamationmark.triangle.fill")
                .font(.footnote.weight(.semibold))
            Text("Mac: \(conflict.formatValue(conflict.mac_value)) (rev \(conflict.mac_revision))   iPhone: \(conflict.formatValue(conflict.device_value))")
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
