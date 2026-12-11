import SwiftUI
import ImageIO
import UniformTypeIdentifiers

/// JPEG export from the phone. The original RAW is not on the device, so the export is
/// limited to the smart preview's resolution — and says so in the file name, in the
/// embedded description and in the UI (spec §2).
enum Exporter {
    static func exportJPEG(core: Core, asset: Asset, params: EditParams) throws -> URL {
        let meta = try core.previewMetadata(asset: asset.asset_id)
        let image = try core.render(asset: asset.asset_id, params: params, maxWidth: meta.width, maxHeight: meta.height)
        let stem = (asset.file_name as NSString).deletingPathExtension
        let name = "\(stem)_latent_preview_\(image.width)x\(image.height).jpg"
        let url = FileManager.default.temporaryDirectory.appendingPathComponent(name)
        try? FileManager.default.removeItem(at: url)
        guard let dest = CGImageDestinationCreateWithURL(url as CFURL, UTType.jpeg.identifier as CFString, 1, nil) else {
            throw CoreError(kind: "export", message: "could not create the JPEG file")
        }
        let note = "Latent preview-resolution export \(image.width)x\(image.height) from smart preview; original \(meta.source_width)x\(meta.source_height) is on the Mac. Edits: \(params.json)"
        let props: [CFString: Any] = [
            kCGImageDestinationLossyCompressionQuality: 0.92,
            kCGImagePropertyTIFFDictionary: [
                kCGImagePropertyTIFFImageDescription: note,
                kCGImagePropertyTIFFSoftware: "Latent 0.1 (iPhone)",
            ] as CFDictionary,
        ]
        // The CGImage is tagged sRGB, so ImageIO embeds the sRGB ICC profile.
        CGImageDestinationAddImage(dest, image, props as CFDictionary)
        guard CGImageDestinationFinalize(dest) else { throw CoreError(kind: "export", message: "JPEG encoding failed") }
        return url
    }
}

struct ExportSheet: View {
    let url: URL
    let meta: PreviewMetadata?
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            VStack(alignment: .leading, spacing: 16) {
                Label("Preview resolution", systemImage: "info.circle").font(.headline)
                Text("This JPEG is \(meta.map { "\($0.width) × \($0.height)" } ?? "preview-sized"), rendered from the smart preview on this iPhone. The original RAW (\(meta.map { "\($0.source_width) × \($0.source_height)" } ?? "full size")) stays on your Mac; export full resolution there.")
                    .font(.subheadline).foregroundStyle(.secondary)
                Text(url.lastPathComponent).font(.footnote.monospaced())
                ShareLink(item: url) { Label("Share or save JPEG", systemImage: "square.and.arrow.up") }
                    .buttonStyle(.borderedProminent)
                Spacer()
            }
            .padding(20)
            .navigationTitle("Export")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } } }
        }
        .presentationDetents([.medium])
    }
}
