//! Latent LAN synchronisation between the Mac (authoritative catalog, originals) and paired
//! iPhones (smart previews, offline edits). See docs/decisions/0004-sync-and-pairing.md.
//!
//! * [`protocol`] — versioned wire messages and capability negotiation.
//! * [`channel`] — Noise XX authenticated encryption over TCP, identities, pairing codes.
//! * [`server_store`] / [`server`] — the Mac side: devices, approval, revocation, merge
//!   rules, conflict preservation, revision history.
//! * [`client`] — the device side: durable outbox, idempotent retries, resumable previews.

#![deny(missing_docs)]
#![warn(clippy::all)]

pub mod channel;
pub mod client;
mod private;
pub use private::create_state_dir;
pub mod protocol;
pub mod server;
pub mod server_store;

#[cfg(target_os = "macos")]
mod mac_identity;

pub use channel::{Channel, Identity};
pub use client::{sync, ClientStore, KnownServer, PairingSession, ServerInfo, SyncError, SyncReport};
pub use server::{serve, Faults, ServerConfig};
pub use server_store::ServerStore;
