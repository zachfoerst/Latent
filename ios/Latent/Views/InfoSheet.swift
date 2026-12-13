import SwiftUI

/// EXIF, smart-preview provenance, colour pipeline, and sync details for one photo.
struct PhotoInfoSheet: View {
    let asset: Asset
    let meta: PreviewMetadata?
    let displayColorSpace: OutputColorSpace
    @Environment(\.dismiss) private var dismiss

    private var captureDateText: String {
        guard let ts = meta?.capture_time_unix ?? asset.capture_time_unix else { return "—" }
        return Date(timeIntervalSince1970: TimeInterval(ts)).formatted(date: .abbreviated, time: .shortened)
    }

    private var shutterText: String {
        guard let s = meta?.shutter_seconds, s > 0 else { return "—" }
        if s >= 1.0 {
            return String(format: "%.1f s", s)
        }
        let denom = Int((1.0 / s).rounded())
        return "1/\(max(1, denom)) s"
    }

    private var megapixelsText: String {
        let mp = Double(asset.source_width * asset.source_height) / 1_000_000.0
        return String(format: "%.1f MP", mp)
    }

    var body: some View {
        NavigationStack {
            Form {
                Section("Photo") {
                    LabeledContent("File", value: asset.file_name)
                    LabeledContent("Captured", value: captureDateText)
                    LabeledContent("Camera", value: meta?.camera.isEmpty == false ? meta!.camera : asset.camera)
                    if let lens = meta?.lens, !lens.isEmpty {
                        LabeledContent("Lens", value: lens)
                    }
                }

                if let m = meta {
                    Section("Exposure") {
                        if m.focal_length_mm > 0 {
                            LabeledContent("Focal length", value: String(format: "%.0f mm", m.focal_length_mm))
                        }
                        if m.aperture > 0 {
                            LabeledContent("Aperture", value: String(format: "f/%.1f", m.aperture))
                        }
                        if m.shutter_seconds > 0 {
                            LabeledContent("Shutter", value: shutterText)
                        }
                        if m.iso > 0 {
                            LabeledContent("ISO", value: String(format: "%.0f", m.iso))
                        }
                        if let k = m.as_shot_kelvin, k > 0 {
                            LabeledContent("As-shot WB", value: "≈ \(Int((k / 10.0).rounded()) * 10) K")
                        } else {
                            LabeledContent("As-shot WB", value: "Not recorded (mireds)")
                        }
                    }

                    Section("Image & Pipeline") {
                        LabeledContent("Original RAW", value: "\(m.source_width) × \(m.source_height) (\(megapixelsText))")
                        LabeledContent("Smart preview", value: "\(m.width) × \(m.height) (\(m.mantissa_bits)-bit f16)")
                        LabeledContent("Working space", value: m.working_space)
                        LabeledContent("Display transform", value: "ACES 1.3.1 RRT/ODT")
                        LabeledContent("Display output", value: displayColorSpace.label)
                        LabeledContent("Reference white", value: String(format: "%.4f", m.reference_white))
                    }
                }

                Section("Organization & Sync") {
                    LabeledContent("Rating", value: asset.rating > 0 ? String(repeating: "★", count: asset.rating) : "Unrated")
                    LabeledContent("Flag", value: asset.pickFlagEnum.label)
                    LabeledContent("Color label", value: asset.colorLabelEnum.name)
                    if !asset.keywords.isEmpty {
                        LabeledContent("Keywords", value: asset.keywords.joined(separator: ", "))
                    }
                    LabeledContent("Sync revision", value: "\(asset.server_revision)")
                    LabeledContent("Pending changes", value: "\(asset.pending_ops)")
                }
            }
            .navigationTitle("Info")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } } }
        }
        .presentationDetents([.medium, .large])
    }
}
