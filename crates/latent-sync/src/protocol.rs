//! Wire protocol, version 2 (session membership on assets; v1 peers still accepted).
//!
//! Every message travels inside the Noise channel ([`crate::channel`]) as one JSON
//! document; preview bytes follow a [`Response::PreviewChunk`] header as one raw message.
//! Wall-clock times appear only as informational fields and are never used for ordering:
//! ordering comes from server revisions and the device's FIFO outbox (spec §10, clock skew).

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// Protocol version spoken by this build.
pub const PROTOCOL_VERSION: u32 = 2;
/// Oldest protocol version this build accepts.
pub const MIN_PROTOCOL_VERSION: u32 = 1;
/// Capabilities advertised by this build. A peer must not use a capability the other side
/// did not advertise.
pub const CAPABILITIES: &[&str] = &[
    "edit/latent-edit/v1",
    "edit/latent-edit/v2",
    "preview/lsp1",
    "conflicts/v1",
    "preview-resume/v1",
    "sessions/v1",
    "culling/v1",
];


/// Version one always exchanges edit documents, conflicts and chunked previews.
/// Reject incomplete peers before any of these messages are exchanged.
pub(crate) fn missing_capability(peer: &[String]) -> Option<&'static str> {
    CAPABILITIES.iter().copied().find(|required| !peer.iter().any(|s| s == required))
}

/// Bonjour service type.
pub const BONJOUR_SERVICE: &str = "_latent-sync._tcp";
/// Default TCP port (any free port works; Bonjour advertises the real one).
pub const DEFAULT_PORT: u16 = 47_811;
/// Largest preview chunk a client may request.
pub const MAX_CHUNK: u32 = 1 << 20;

/// One edit operation from a device. `op_id` is unique per operation and makes retries
/// idempotent: the server records the outcome of every op id and replays it on a repeat.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Op {
    /// 128-bit random hex id generated on the device.
    pub op_id: String,
    /// Stable asset id.
    pub asset_id: String,
    /// The server revision of this asset the device had seen when it made the edit.
    pub base_revision: i64,
    /// Field name → new value (`latent-edit/v1` wire names). May be empty when the op only
    /// resolves conflicts.
    pub changes: BTreeMap<String, Value>,
    /// Conflict ids this op resolves (see [`ConflictInfo`]).
    #[serde(default)]
    pub resolves: Vec<i64>,
    /// Device wall clock when the edit was made. Informational only.
    pub device_time_unix: i64,
}

/// Culling fields synchronised alongside `latent-edit/v1` pixel edits (kept separate from
/// `latent-edit/v1` so pixel rendering never depends on library metadata; decision 0005).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CullingField {
    /// Star rating: 0 (unrated) ..= 5.
    Rating,
    /// Color label: 0 (none), 1=Red, 2=Orange, 3=Yellow, 4=Green, 5=Blue.
    ColorLabel,
    /// Pick flag: -1 (reject), 0 (unflagged), 1 (pick).
    PickFlag,
}

impl CullingField {
    /// All synchronised culling fields.
    pub const ALL: [CullingField; 3] = [CullingField::Rating, CullingField::ColorLabel, CullingField::PickFlag];

    /// Wire name used in [`Op::changes`], `field_versions` and `conflicts`.
    pub fn name(self) -> &'static str {
        match self {
            CullingField::Rating => "culling.rating",
            CullingField::ColorLabel => "culling.color_label",
            CullingField::PickFlag => "culling.pick_flag",
        }
    }

    /// Parse a wire name.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "culling.rating" => Some(CullingField::Rating),
            "culling.color_label" => Some(CullingField::ColorLabel),
            "culling.pick_flag" => Some(CullingField::PickFlag),
            _ => None,
        }
    }
}

/// Culling metadata for one asset (matches desktop catalog migration v4).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CullingState {
    /// Star rating: 0..=5.
    #[serde(default)]
    pub rating: u8,
    /// Color label: 0..=5 (0 none, 1 Red, 2 Orange, 3 Yellow, 4 Green, 5 Blue).
    #[serde(default)]
    pub color_label: u8,
    /// Pick flag: -1 reject, 0 unflagged, 1 pick.
    #[serde(default)]
    pub pick_flag: i8,
}

impl CullingState {
    /// Clamp values into their valid catalog ranges.
    pub fn sanitised(self) -> Self {
        CullingState {
            rating: self.rating.min(5),
            color_label: self.color_label.min(5),
            pick_flag: self.pick_flag.clamp(-1, 1),
        }
    }

    /// Read a field as a JSON value.
    pub fn get_field(self, f: CullingField) -> Value {
        let s = self.sanitised();
        match f {
            CullingField::Rating => Value::from(s.rating),
            CullingField::ColorLabel => Value::from(s.color_label),
            CullingField::PickFlag => Value::from(s.pick_flag),
        }
    }

    /// Update one field from a JSON value, clamping to range; returns the normalised value.
    pub fn set_field(&mut self, f: CullingField, v: &Value) -> Result<Value, String> {
        let n = v.as_i64().ok_or_else(|| format!("{} expects an integer", f.name()))?;
        match f {
            CullingField::Rating => self.rating = n.clamp(0, 5) as u8,
            CullingField::ColorLabel => self.color_label = n.clamp(0, 5) as u8,
            CullingField::PickFlag => self.pick_flag = n.clamp(-1, 1) as i8,
        }
        Ok(self.get_field(f))
    }

    /// Fields whose sanitised value differs between `self` and `other`.
    pub fn diff(self, other: Self) -> Vec<CullingField> {
        let (a, b) = (self.sanitised(), other.sanitised());
        CullingField::ALL.into_iter().filter(|&f| a.get_field(f) != b.get_field(f)).collect()
    }
}

/// Outcome of one op.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OpResult {
    /// The op this answers.
    pub op_id: String,
    /// "applied", "partial" (some fields conflicted), "conflict" (all conflicted), "noop".
    pub status: String,
    /// True when the server had already processed this op id (a retry).
    pub duplicate: bool,
    /// Asset revision after the op.
    pub revision: i64,
    /// Full parameter document after the op (`latent-edit/v1` JSON).
    pub params: String,
    /// Conflicts this op created.
    pub conflicts: Vec<ConflictInfo>,
    /// Human-readable error for a rejected op (unknown asset, bad field). Rejected ops are
    /// also recorded so a retry gets the same answer.
    #[serde(default)]
    pub error: Option<String>,
    /// Culling state after the op (present for servers with `culling/v1`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub culling: Option<CullingState>,
}

/// A preserved same-field conflict. Neither value is discarded: the server keeps its own
/// value current and stores the incoming one here until someone chooses.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConflictInfo {
    /// Server-assigned id.
    pub conflict_id: i64,
    /// Asset.
    pub asset_id: String,
    /// Field wire name.
    pub field: String,
    /// The value the server kept (current).
    pub server_value: Value,
    /// Field revision on the Mac. Zero for legacy stored acknowledgements.
    #[serde(default)]
    pub server_revision: i64,
    /// Who last set the server value ("desktop" or a device id).
    pub server_origin: String,
    /// The value that arrived and was not applied.
    pub incoming_value: Value,
    /// Op that carried the incoming value.
    pub op_id: String,
    /// "open" or "resolved".
    pub state: String,
}

/// An asset as the server describes it in a pull.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AssetRecord {
    /// Stable id.
    pub asset_id: String,
    /// False when the Mac stopped sharing it.
    pub shared: bool,
    /// Original file name.
    pub file_name: String,
    /// Camera string.
    pub camera: String,
    /// Capture time.
    pub capture_time_unix: Option<i64>,
    /// BLAKE3 hex of the `.lsp` file; changes when the preview is regenerated.
    pub preview_hash: String,
    /// `.lsp` size in bytes.
    pub preview_size: u64,
    /// Preview pixel size.
    pub preview_width: u32,
    /// Preview pixel size.
    pub preview_height: u32,
    /// Original pixel size.
    pub source_width: u32,
    /// Original pixel size.
    pub source_height: u32,
    /// Edit revision.
    pub revision: i64,
    /// Edit document (`latent-edit/v1` JSON).
    pub params: String,
    /// Server change sequence of this record (pull cursor).
    pub change_seq: i64,
    /// Session catalog key when shared from a Session; empty for free-catalog shares.
    #[serde(default)]
    pub session_id: String,
    /// Session display name; empty when not in a Session.
    #[serde(default)]
    pub session_name: String,
    /// Session folder wire name: `capture` / `selects` / `output` / `trash`, or empty.
    #[serde(default)]
    pub folder: String,
    /// Star rating (0..=5).
    #[serde(default)]
    pub rating: u8,
    /// Color label (0..=5: none/red/orange/yellow/green/blue).
    #[serde(default)]
    pub color_label: u8,
    /// Pick flag (-1 reject, 0 unflagged, 1 pick).
    #[serde(default)]
    pub pick_flag: i8,
    /// Keywords attached to this photo in the catalog.
    #[serde(default)]
    pub keywords: Vec<String>,
}

/// Client → server.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    /// First message on every connection.
    Hello {
        /// Highest version the client speaks.
        protocol_version: u32,
        /// Lowest version the client accepts.
        min_protocol_version: u32,
        /// Display name, e.g. "Zach's iPhone".
        device_name: String,
        /// Client capabilities.
        capabilities: Vec<String>,
    },
    /// Ask to be authorised. Also used for explicit re-pairing after Welcome.
    PairRequest {
        /// Display name.
        device_name: String,
    },
    /// Push outbox ops, in order.
    Push {
        /// Ops.
        ops: Vec<Op>,
    },
    /// Fetch changes with `change_seq > since`.
    Pull {
        /// Cursor.
        since: i64,
    },
    /// Fetch part of a preview. Resumable: `offset` is where the client's partial file ends.
    GetPreview {
        /// Asset.
        asset_id: String,
        /// The preview version the client is assembling; refused if it changed.
        preview_hash: String,
        /// Byte offset.
        offset: u64,
        /// Maximum bytes.
        max_len: u32,
    },
    /// Polite close.
    Bye,
}

/// Server → client.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Response {
    /// The device is authorised; carry on.
    Welcome {
        /// Negotiated version.
        protocol_version: u32,
        /// Stable server id.
        server_id: String,
        /// Mac display name.
        server_name: String,
        /// Server capabilities.
        capabilities: Vec<String>,
    },
    /// The device's key is not authorised (never paired, or revoked).
    NeedsPairing {
        /// True when this key was authorised before and has been revoked.
        revoked: bool,
    },
    /// Pairing request recorded; waiting for the owner to approve on the Mac by typing the
    /// code shown on the device.
    PairPending {
        /// Owner must supply this id alongside the code.
        request_id: i64,
        /// Six-digit short authentication string (derived from the Noise handshake hash).
        sas: String,
    },
    /// Final answer to a pairing request.
    PairResult {
        /// Approved?
        approved: bool,
        /// Server id.
        server_id: String,
        /// Mac display name.
        server_name: String,
        /// Why not, when refused.
        reason: String,
    },
    /// Results, one per op, in order.
    PushResult {
        /// Results.
        results: Vec<OpResult>,
    },
    /// Changes since the cursor.
    PullResult {
        /// Changed assets.
        assets: Vec<AssetRecord>,
        /// All conflicts raised by this device that are open, plus those resolved since.
        conflicts: Vec<ConflictInfo>,
        /// New cursor.
        cursor: i64,
    },
    /// Header for preview bytes; a raw message with `len` bytes follows.
    PreviewChunk {
        /// Offset of the bytes.
        offset: u64,
        /// Total file size.
        total: u64,
        /// Length of the raw message that follows.
        len: u32,
    },
    /// Request refused.
    Error {
        /// Machine-readable code.
        code: String,
        /// Human-readable message.
        message: String,
    },
}

/// Encode a message.
pub fn to_bytes<T: Serialize>(m: &T) -> Vec<u8> {
    serde_json::to_vec(m).expect("protocol messages serialise")
}
