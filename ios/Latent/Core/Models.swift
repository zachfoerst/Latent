import Foundation
import SwiftUI
import CoreGraphics
import UIKit

/// Output colour space passed to `latent_m_render`.
enum OutputColorSpace: Int32, CaseIterable, Identifiable, Sendable {
    case srgb = 0
    case displayP3 = 1

    var id: Int32 { rawValue }

    var label: String {
        switch self {
        case .srgb: return "sRGB"
        case .displayP3: return "Display P3"
        }
    }

    var cgColorSpace: CGColorSpace {
        switch self {
        case .srgb:
            return CGColorSpace(name: CGColorSpace.sRGB) ?? CGColorSpaceCreateDeviceRGB()
        case .displayP3:
            return CGColorSpace(name: CGColorSpace.displayP3)
                ?? CGColorSpace(name: CGColorSpace.sRGB)
                ?? CGColorSpaceCreateDeviceRGB()
        }
    }

    /// Best colour space for the current device display (Display P3 on wide-gamut iPhones).
    static var preferredDisplay: OutputColorSpace {
        UITraitCollection.current.displayGamut == .P3 ? .displayP3 : .srgb
    }
}

/// Catalog color labels (matches desktop schema migration v4).
enum ColorLabel: Int, CaseIterable, Identifiable, Sendable {
    case none = 0
    case red = 1
    case orange = 2
    case yellow = 3
    case green = 4
    case blue = 5

    var id: Int { rawValue }

    var name: String {
        switch self {
        case .none: return "None"
        case .red: return "Red"
        case .orange: return "Orange"
        case .yellow: return "Yellow"
        case .green: return "Green"
        case .blue: return "Blue"
        }
    }

    var swiftUIColor: Color {
        switch self {
        case .none: return .clear
        case .red: return .red
        case .orange: return .orange
        case .yellow: return .yellow
        case .green: return .green
        case .blue: return .blue
        }
    }
}

/// Catalog pick/reject flag (matches desktop schema migration v4).
enum PickFlag: Int, CaseIterable, Identifiable, Sendable {
    case rejected = -1
    case unflagged = 0
    case picked = 1

    var id: Int { rawValue }

    var label: String {
        switch self {
        case .rejected: return "Rejected"
        case .unflagged: return "Unflagged"
        case .picked: return "Picked"
        }
    }

    var systemImage: String {
        switch self {
        case .rejected: return "xmark.circle.fill"
        case .unflagged: return "circle"
        case .picked: return "checkmark.circle.fill"
        }
    }
}

/// Built-in photographic look (`latent-edit/v2`, matches `latent_edit::Look`).
enum EditLook: String, Codable, CaseIterable, Identifiable, Sendable {
    case neutral
    case standard
    case portrait
    case vivid

    var id: String { rawValue }

    var label: String {
        switch self {
        case .neutral: return "Neutral"
        case .standard: return "Standard"
        case .portrait: return "Portrait"
        case .vivid: return "Vivid"
        }
    }
}

/// `latent-edit/v2`. Field meanings, ranges and units are defined once, in
/// crates/latent-edit/src/params.rs; the core clamps and quantises whatever we send.
struct EditParams: Codable, Equatable, Sendable {
    struct Crop: Codable, Equatable, Sendable {
        var x: Double = 0, y: Double = 0, w: Double = 1, h: Double = 1
        var isFull: Bool { x == 0 && y == 0 && w == 1 && h == 1 }
    }
    struct Levels: Codable, Equatable, Sendable {
        var black: Double = 0
        var gamma: Double = 1
        var white: Double = 1
    }
    struct ToneCurve: Codable, Equatable, Sendable {
        static let linear: [[Double]] = [[0, 0], [1, 1]]
        var luma: [[Double]] = linear
        var red: [[Double]] = linear
        var green: [[Double]] = linear
        var blue: [[Double]] = linear
    }
    struct HslBand: Codable, Equatable, Sendable {
        var hue: Double = 0
        var saturation: Double = 0
        var luminance: Double = 0
    }
    struct HslAdjustments: Codable, Equatable, Sendable {
        var red = HslBand()
        var orange = HslBand()
        var yellow = HslBand()
        var green = HslBand()
        var aqua = HslBand()
        var blue = HslBand()
        var purple = HslBand()
        var magenta = HslBand()
    }
    struct Optics: Codable, Equatable, Sendable {
        var distortion: Double = 0
        var distortion_k2: Double = 0
        var vignette: Double = 0
        var vignette_midpoint: Double = 50
        var ca_red: Double = 0
        var ca_blue: Double = 0
        var defringe_purple: Double = 0
        var defringe_green: Double = 0
        var auto_scale: Bool = true
    }
    var schema = "latent-edit/v2"
    var look: EditLook = .neutral
    var exposure: Double = 0
    var temperature: Double = 0
    var tint: Double = 0
    var contrast: Double = 0
    var highlights: Double = 0
    var shadows: Double = 0
    var whites: Double = 0
    var blacks: Double = 0
    var levels = Levels()
    var curves = ToneCurve()
    var hsl = HslAdjustments()
    var saturation: Double = 0
    var clarity: Double = 0
    var sharpen_amount: Double = 0
    var sharpen_radius: Double = 1
    var sharpen_threshold: Double = 0
    var luma_nr: Double = 0
    var chroma_nr: Double = 0
    var optics = Optics()
    var crop = Crop()

    static let neutral = EditParams()

    init() {}

    /// Missing keys take their neutral defaults (v1 and early v2 documents decode cleanly).
    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        schema = try c.decodeIfPresent(String.self, forKey: .schema) ?? "latent-edit/v2"
        look = try c.decodeIfPresent(EditLook.self, forKey: .look) ?? .neutral
        exposure = try c.decodeIfPresent(Double.self, forKey: .exposure) ?? 0
        temperature = try c.decodeIfPresent(Double.self, forKey: .temperature) ?? 0
        tint = try c.decodeIfPresent(Double.self, forKey: .tint) ?? 0
        contrast = try c.decodeIfPresent(Double.self, forKey: .contrast) ?? 0
        highlights = try c.decodeIfPresent(Double.self, forKey: .highlights) ?? 0
        shadows = try c.decodeIfPresent(Double.self, forKey: .shadows) ?? 0
        whites = try c.decodeIfPresent(Double.self, forKey: .whites) ?? 0
        blacks = try c.decodeIfPresent(Double.self, forKey: .blacks) ?? 0
        levels = try c.decodeIfPresent(Levels.self, forKey: .levels) ?? Levels()
        curves = try c.decodeIfPresent(ToneCurve.self, forKey: .curves) ?? ToneCurve()
        hsl = try c.decodeIfPresent(HslAdjustments.self, forKey: .hsl) ?? HslAdjustments()
        saturation = try c.decodeIfPresent(Double.self, forKey: .saturation) ?? 0
        clarity = try c.decodeIfPresent(Double.self, forKey: .clarity) ?? 0
        sharpen_amount = try c.decodeIfPresent(Double.self, forKey: .sharpen_amount) ?? 0
        sharpen_radius = try c.decodeIfPresent(Double.self, forKey: .sharpen_radius) ?? 1
        sharpen_threshold = try c.decodeIfPresent(Double.self, forKey: .sharpen_threshold) ?? 0
        luma_nr = try c.decodeIfPresent(Double.self, forKey: .luma_nr) ?? 0
        chroma_nr = try c.decodeIfPresent(Double.self, forKey: .chroma_nr) ?? 0
        optics = try c.decodeIfPresent(Optics.self, forKey: .optics) ?? Optics()
        crop = try c.decodeIfPresent(Crop.self, forKey: .crop) ?? Crop()
    }

    var json: String {
        String(data: (try? JSONEncoder().encode(self)) ?? Data("{}".utf8), encoding: .utf8) ?? "{}"
    }

    /// Same parameters with the crop removed (for the crop tool's full-frame view).
    var uncropped: EditParams { var p = self; p.crop = Crop(); return p }
    /// Neutral adjustments but the same crop (the "before" view keeps the framing).
    var before: EditParams { var p = EditParams(); p.crop = crop; return p }
}

/// Built-in preset row from `latent_m_presets_json`.
struct EditPresetInfo: Codable, Identifiable, Equatable, Sendable {
    let id: String
    let name: String
    let category: String
    let description: String
}

struct HistoryState: Codable, Equatable, Sendable {
    let can_undo: Bool
    let can_redo: Bool
    let cursor: Int
    let len: Int

    static let empty = HistoryState(can_undo: false, can_redo: false, cursor: 0, len: 0)
}

struct Asset: Codable, Identifiable, Equatable, Hashable, Sendable {
    let asset_id: String
    let file_name: String
    let camera: String
    let capture_time_unix: Int64?
    let preview_state: String
    let preview_width: Int
    let preview_height: Int
    let source_width: Int
    let source_height: Int
    let params: String
    let server_revision: Int64
    let pending_ops: Int64
    let open_conflicts: Int64
    let session_id: String
    let session_name: String
    let folder: String
    let rating: Int
    let color_label: Int
    let pick_flag: Int
    let keywords: [String]

    var id: String { asset_id }
    var isReady: Bool { preview_state == "ready" }
    var editParams: EditParams {
        (try? JSONDecoder().decode(EditParams.self, from: Data(params.utf8))) ?? .neutral
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        asset_id = try c.decode(String.self, forKey: .asset_id)
        file_name = try c.decode(String.self, forKey: .file_name)
        camera = try c.decode(String.self, forKey: .camera)
        capture_time_unix = try c.decodeIfPresent(Int64.self, forKey: .capture_time_unix)
        preview_state = try c.decode(String.self, forKey: .preview_state)
        preview_width = try c.decode(Int.self, forKey: .preview_width)
        preview_height = try c.decode(Int.self, forKey: .preview_height)
        source_width = try c.decode(Int.self, forKey: .source_width)
        source_height = try c.decode(Int.self, forKey: .source_height)
        params = try c.decode(String.self, forKey: .params)
        server_revision = try c.decode(Int64.self, forKey: .server_revision)
        pending_ops = try c.decode(Int64.self, forKey: .pending_ops)
        open_conflicts = try c.decode(Int64.self, forKey: .open_conflicts)
        session_id = try c.decodeIfPresent(String.self, forKey: .session_id) ?? ""
        session_name = try c.decodeIfPresent(String.self, forKey: .session_name) ?? ""
        folder = try c.decodeIfPresent(String.self, forKey: .folder) ?? ""
        rating = try c.decodeIfPresent(Int.self, forKey: .rating) ?? 0
        color_label = try c.decodeIfPresent(Int.self, forKey: .color_label) ?? 0
        pick_flag = try c.decodeIfPresent(Int.self, forKey: .pick_flag) ?? 0
        keywords = try c.decodeIfPresent([String].self, forKey: .keywords) ?? []
    }

    var colorLabelEnum: ColorLabel { ColorLabel(rawValue: color_label) ?? .none }
    var pickFlagEnum: PickFlag { PickFlag(rawValue: pick_flag) ?? .unflagged }

    /// Display name for the session this asset belongs to (or "Library" when unscoped).
    var sessionDisplayName: String {
        session_name.isEmpty ? (session_id.isEmpty ? "Library" : session_id) : session_name
    }

    /// Capture One–style folder title.
    var folderDisplayName: String {
        switch folder.lowercased() {
        case "capture": return "Capture"
        case "selects": return "Selects"
        case "output": return "Output"
        case "trash": return "Trash"
        case "": return "Photos"
        default: return folder.capitalized
        }
    }
}

struct SessionGroup: Identifiable, Hashable {
    let id: String
    let name: String
    let folders: [FolderGroup]
}

struct FolderGroup: Identifiable, Hashable {
    let id: String
    let name: String
    let wireName: String
    let assets: [Asset]
}

struct Conflict: Codable, Identifiable, Equatable, Sendable {
    let conflict_id: Int64
    let asset_id: String
    let field: String
    let mac_value: JSONValue
    let mac_revision: Int64
    let device_value: JSONValue
    let mac_origin: String
    let state: String
    var id: Int64 { conflict_id }

    var displayField: String {
        switch field {
        case "culling.rating": return "Rating"
        case "culling.color_label": return "Color label"
        case "culling.pick_flag": return "Pick flag"
        default: return field.capitalized
        }
    }

    func formatValue(_ v: JSONValue) -> String {
        if case .number(let d) = v {
            let n = Int(d.rounded())
            switch field {
            case "culling.rating":
                return n > 0 ? String(repeating: "★", count: min(5, max(0, n))) : "Unrated"
            case "culling.color_label":
                return (ColorLabel(rawValue: n) ?? .none).name
            case "culling.pick_flag":
                return (PickFlag(rawValue: n) ?? .unflagged).label
            default:
                break
            }
        }
        return v.description
    }
}

/// Minimal JSON value for displaying conflict values.
enum JSONValue: Codable, Equatable, Sendable, CustomStringConvertible {
    case number(Double), string(String), object([String: Double]), other

    init(from decoder: Decoder) throws {
        let c = try decoder.singleValueContainer()
        if let d = try? c.decode(Double.self) { self = .number(d) }
        else if let s = try? c.decode(String.self) { self = .string(s) }
        else if let o = try? c.decode([String: Double].self) { self = .object(o) }
        else { self = .other }
    }
    func encode(to encoder: Encoder) throws {
        var c = encoder.singleValueContainer()
        switch self {
        case .number(let d): try c.encode(d)
        case .string(let s): try c.encode(s)
        case .object(let o): try c.encode(o)
        case .other: try c.encodeNil()
        }
    }
    var description: String {
        switch self {
        case .number(let d): return String(format: "%+.2f", d)
        case .string(let s): return s
        case .object(let o):
            return String(format: "x %.2f y %.2f w %.2f h %.2f", o["x"] ?? 0, o["y"] ?? 0, o["w"] ?? 1, o["h"] ?? 1)
        case .other: return "—"
        }
    }
}

struct ServerInfo: Codable, Equatable, Sendable {
    let server_id: String
    let server_name: String
    let public_key: String
    let fingerprint: String
    let address: String
}

struct KnownServer: Codable, Equatable, Sendable, Identifiable {
    let info: ServerInfo
    let last_paired: Int64
    let active: Bool
    var id: String { info.public_key }
}

struct CoreStatus: Codable, Equatable, Sendable {
    let device_id: String
    let fingerprint: String
    let device_name: String
    let server: ServerInfo?
    let outbox: Int
    let open_conflicts: Int
    let abi: Int
    let renderer: String
    let edit_schema: String
    let gpu: Bool?
}

struct SyncReport: Codable, Equatable, Sendable {
    let pushed: Int
    let duplicates: Int
    let new_conflicts: Int
    let rejected: [String]
    let pulled: Int
    let previews_completed: Int
    let preview_bytes: Int64
    let server_name: String
}

struct PreviewMetadata: Codable, Equatable, Sendable {
    let width: Int
    let height: Int
    let source_width: Int
    let source_height: Int
    let working_space: String
    let working_space_version: String?
    let reference_white: Double
    let camera: String
    let lens: String
    let iso: Double
    let shutter_seconds: Double
    let aperture: Double
    let focal_length_mm: Double
    let capture_time_unix: Int64?
    let mantissa_bits: Int
    let as_shot_kelvin: Double?
    let produced_by: String?
    let source_file_name: String
}
