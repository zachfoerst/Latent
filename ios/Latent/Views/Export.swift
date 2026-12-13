import SwiftUI
import ImageIO
import Photos
import UniformTypeIdentifiers

struct ExportedFile: Equatable {
    let url: URL
    let width: Int
    let height: Int
    let byteCount: Int
    let colorSpace: OutputColorSpace
}

/// JPEG export from the phone. The original RAW is not on the device, so the export is
/// limited to the smart preview's resolution — and says so in the file name, in the
/// embedded description and in the UI (spec §2).
enum Exporter {
    static func exportJPEG(
        core: Core,
        asset: Asset,
        params: EditParams,
        colorSpace: OutputColorSpace = .srgb,
        quality: Double = 0.92
    ) throws -> ExportedFile {
        let meta = try core.previewMetadata(asset: asset.asset_id)
        let image = try core.render(
            asset: asset.asset_id,
            params: params,
            maxWidth: meta.width,
            maxHeight: meta.height,
            colorSpace: colorSpace
        )
        let stem = (asset.file_name as NSString).deletingPathExtension
        let spaceTag = colorSpace == .displayP3 ? "_p3" : ""
        let name = "\(stem)_latent_preview_\(image.width)x\(image.height)\(spaceTag).jpg"
        let url = FileManager.default.temporaryDirectory.appendingPathComponent(name)
        try? FileManager.default.removeItem(at: url)
        guard let dest = CGImageDestinationCreateWithURL(url as CFURL, UTType.jpeg.identifier as CFString, 1, nil) else {
            throw CoreError(kind: "export", message: "could not create the JPEG file")
        }
        let note = "Latent preview-resolution export \(image.width)x\(image.height) (\(colorSpace.label)) from smart preview; original \(meta.source_width)x\(meta.source_height) is on the Mac. Edits: \(params.json)"
        let props: [CFString: Any] = [
            kCGImageDestinationLossyCompressionQuality: quality,
            kCGImagePropertyTIFFDictionary: [
                kCGImagePropertyTIFFImageDescription: note,
                kCGImagePropertyTIFFSoftware: "Latent 0.1 (iPhone)",
            ] as CFDictionary,
        ]
        // The CGImage is tagged with `colorSpace`, so ImageIO embeds the matching ICC profile.
        CGImageDestinationAddImage(dest, image, props as CFDictionary)
        guard CGImageDestinationFinalize(dest) else { throw CoreError(kind: "export", message: "JPEG encoding failed") }
        let attrs = try? FileManager.default.attributesOfItem(atPath: url.path)
        let bytes = (attrs?[.size] as? Int) ?? 0
        return ExportedFile(url: url, width: image.width, height: image.height, byteCount: bytes, colorSpace: colorSpace)
    }
}

struct ExportSheet: View {
    let core: Core
    let asset: Asset
    let params: EditParams
    let meta: PreviewMetadata?

    @State private var colorSpace: OutputColorSpace = .srgb
    @State private var quality: Double = 0.92
    @State private var exported: ExportedFile?
    @State private var rendering = false
    @State private var error: String?
    @State private var saveMessage: String?
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    Label("Preview resolution", systemImage: "info.circle").font(.headline)
                    Text("Rendered from the smart preview on this iPhone. The original RAW (\(meta.map { "\($0.source_width) × \($0.source_height)" } ?? "full size")) stays on your Mac; export full resolution there.")
                        .font(.subheadline).foregroundStyle(.secondary)
                }

                Section("Options") {
                    Picker("Color Profile", selection: $colorSpace) {
                        ForEach(OutputColorSpace.allCases) { cs in
                            Text(cs.label).tag(cs)
                        }
                    }
                    .pickerStyle(.segmented)

                    Picker("JPEG Quality", selection: $quality) {
                        Text("Standard (82%)").tag(0.82)
                        Text("High (92%)").tag(0.92)
                        Text("Maximum (98%)").tag(0.98)
                    }
                }

                Section("Output") {
                    if rendering {
                        HStack(spacing: 10) {
                            ProgressView()
                            Text("Rendering JPEG…").foregroundStyle(.secondary)
                        }
                    } else if let error {
                        Label(error, systemImage: "exclamationmark.triangle").foregroundStyle(.orange)
                    } else if let file = exported {
                        LabeledContent("Dimensions", value: "\(file.width) × \(file.height)")
                        LabeledContent("Profile", value: "\(file.colorSpace.label) (ICC embedded)")
                        LabeledContent("Size", value: ByteCountFormatter.string(fromByteCount: Int64(file.byteCount), countStyle: .file))
                        Text(file.url.lastPathComponent).font(.caption.monospaced()).foregroundStyle(.secondary)
                    }
                }

                if let file = exported, !rendering {
                    Section {
                        ShareLink(item: file.url) {
                            Label("Share JPEG", systemImage: "square.and.arrow.up")
                        }
                        Button {
                            Task { await saveToPhotos(file.url) }
                        } label: {
                            Label("Save to Photos", systemImage: "photo.badge.arrow.down")
                        }
                        if let saveMessage {
                            Text(saveMessage).font(.footnote).foregroundStyle(.secondary)
                        }
                    }
                }
            }
            .navigationTitle("Export")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } } }
            .task(id: "\(colorSpace.rawValue)-\(quality)") {
                await renderExport()
            }
        }
        .presentationDetents([.medium, .large])
    }

    private func renderExport() async {
        rendering = true
        error = nil
        saveMessage = nil
        let cs = colorSpace
        let q = quality
        let a = asset
        let p = params
        do {
            let file = try await Task.detached(priority: .userInitiated) { [core] in
                try Exporter.exportJPEG(core: core, asset: a, params: p, colorSpace: cs, quality: q)
            }.value
            exported = file
        } catch let e {
            error = e.localizedDescription
            exported = nil
        }
        rendering = false
    }

    private func saveToPhotos(_ url: URL) async {
        let status = await PHPhotoLibrary.requestAuthorization(for: .addOnly)
        guard status == .authorized || status == .limited else {
            saveMessage = "Photos access was denied. Enable Add Photos in Settings."
            return
        }
        do {
            try await PHPhotoLibrary.shared().performChanges {
                PHAssetChangeRequest.creationRequestForAssetFromImage(atFileURL: url)
            }
            saveMessage = "Saved to Photos."
        } catch let e {
            saveMessage = "Could not save: \(e.localizedDescription)"
        }
    }
}
