import Foundation

/// `latent-edit/v1`. Field meanings, ranges and units are defined once, in
/// crates/latent-edit/src/params.rs; the core clamps and quantises whatever we send.
struct EditParams: Codable, Equatable, Sendable {
    struct Crop: Codable, Equatable, Sendable {
        var x: Double = 0, y: Double = 0, w: Double = 1, h: Double = 1
        var isFull: Bool { x == 0 && y == 0 && w == 1 && h == 1 }
    }
    var schema = "latent-edit/v1"
    var exposure: Double = 0
    var temperature: Double = 0
    var tint: Double = 0
    var contrast: Double = 0
    var saturation: Double = 0
    var crop = Crop()

    static let neutral = EditParams()

    init() {}

    /// Missing keys take their neutral defaults (the core does the same in Rust).
    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        schema = try c.decodeIfPresent(String.self, forKey: .schema) ?? "latent-edit/v1"
        exposure = try c.decodeIfPresent(Double.self, forKey: .exposure) ?? 0
        temperature = try c.decodeIfPresent(Double.self, forKey: .temperature) ?? 0
        tint = try c.decodeIfPresent(Double.self, forKey: .tint) ?? 0
        contrast = try c.decodeIfPresent(Double.self, forKey: .contrast) ?? 0
        saturation = try c.decodeIfPresent(Double.self, forKey: .saturation) ?? 0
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
    }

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
    let device_value: JSONValue
    let mac_origin: String
    let state: String
    var id: Int64 { conflict_id }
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
    let reference_white: Double
    let camera: String
    let lens: String
    let iso: Double
    let shutter_seconds: Double
    let aperture: Double
    let focal_length_mm: Double
    let mantissa_bits: Int
    let source_file_name: String
}
