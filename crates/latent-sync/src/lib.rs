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
#[cfg(target_os = "macos")]
pub mod mac_keychain;
mod private;
pub use private::create_state_dir;
pub mod protocol;
pub mod server;
pub mod server_store;

pub use channel::{Channel, Identity};
pub use client::{sync, ClientStore, PairingSession, SyncError, SyncReport};
pub use server::{serve, Faults, ServerConfig};
pub use server_store::ServerStore;

/// Load (or create) this Mac's Noise identity, preferring the Keychain on macOS (P3-9).
///
/// On macOS the private key lives in the Keychain (`app.latent.desktop.sync-identity`).
/// An existing `sync.sqlite` `identity` meta value is migrated once so already-paired
/// phones keep working. Non-macOS platforms keep the SQLite path for tests/CI.
fn prefer_sqlite_identity() -> bool {
    // Cargo integration-test binaries live under target/.../build|deps; avoid Keychain there
    // so OpenMP/LibRaw tests never sit behind an auth UI.
    std::env::var_os("LATENT_SYNC_SQLITE_IDENTITY").is_some()
        || std::env::current_exe()
            .ok()
            .map(|p| {
                let s = p.to_string_lossy();
                s.contains("/target/") && (s.contains("/deps/") || s.contains("/build/"))
            })
            .unwrap_or(false)
}

/// Load (or create) this Mac's Noise identity, preferring the Keychain on macOS (P3-9).
///
/// On macOS the private key lives in the Keychain (`app.latent.desktop.sync-identity`).
/// An existing `sync.sqlite` `identity` meta value is migrated once so already-paired
/// phones keep working. Non-macOS platforms and cargo tests keep the SQLite path.
pub fn load_server_identity(store: &ServerStore) -> Result<Identity, String> {
    #[cfg(target_os = "macos")]
    {
        if !prefer_sqlite_identity() {
            // Prefer Keychain. If unavailable (denied access), keep the sqlite path.
            let had_sqlite = store.meta_identity().map_err(|e| e.to_string())?.is_some();
            let fallback = store.meta_identity().map_err(|e| e.to_string())?;
            match mac_keychain::load_or_migrate(fallback.clone(), || Identity::generate().to_hex()) {
                Ok(hex) => {
                    if had_sqlite {
                        let _ = store.clear_meta_identity();
                    }
                    return Identity::from_hex(&hex).ok_or_else(|| "stored identity is malformed".into());
                }
                Err(e) => {
                    eprintln!("latent-sync: Keychain unavailable ({e}); using sync.sqlite identity");
                    if let Some(hex) = fallback {
                        return Identity::from_hex(&hex)
                            .ok_or_else(|| "stored identity is malformed".into());
                    }
                }
            }
        }
    }
    let hex = store
        .identity_hex(|| Identity::generate().to_hex())
        .map_err(|e| e.to_string())?;
    Identity::from_hex(&hex).ok_or_else(|| "stored identity is malformed".into())
}
