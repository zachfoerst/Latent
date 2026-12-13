//! Mac-side connection handling.
//!
//! One thread per connection, each with its own [`ServerStore`] connection (SQLite
//! connections are not shared across threads). Every request after `Hello` re-checks the
//! device's authorisation, so a revocation takes effect on the very next request, not
//! the next connection.

use crate::channel::{device_id, hex, Channel, ChannelError, Identity};
use crate::protocol::*;
use crate::server_store::{ServerStore, StoreError};
use std::io::{Read, Seek, SeekFrom};
use std::net::{IpAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Fault injection for tests (all off by default).
#[derive(Default, Debug)]
pub struct Faults {
    /// When non-zero, close the connection after sending this many preview chunks.
    pub drop_after_preview_chunks: AtomicU32,
    /// When set, apply the next push but close the connection before answering
    /// (the "ack lost" case). Cleared after it fires once.
    pub drop_before_push_response: AtomicBool,
}

/// Server configuration.
pub struct ServerConfig {
    /// The Mac's static identity.
    pub identity: Identity,
    /// Path of `sync.sqlite`.
    pub store_path: PathBuf,
    /// How long a pairing connection waits for the owner's approval.
    pub pairing_timeout: Duration,
    /// Log sink.
    pub log: Box<dyn Fn(&str) + Send + Sync>,
    /// Fault injection.
    pub faults: Faults,
}

/// True for loopback, RFC 1918 private, link-local and IPv6 unique-local addresses. Latent
/// sync refuses every other peer: it is a LAN protocol, with no port forwarding (spec §10).
pub fn is_lan_peer(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_lan_peer(IpAddr::V4(v4));
            }
            let s = v6.segments()[0];
            v6.is_loopback() || (s & 0xffc0) == 0xfe80 || (s & 0xfe00) == 0xfc00
        }
    }
}

#[derive(Debug)]
#[allow(dead_code)] // fields are read through Debug in the connection log
enum HandlerError {
    Channel(ChannelError),
    Store(StoreError),
    Protocol(String),
}
impl From<ChannelError> for HandlerError {
    fn from(e: ChannelError) -> Self {
        HandlerError::Channel(e)
    }
}
impl From<StoreError> for HandlerError {
    fn from(e: StoreError) -> Self {
        HandlerError::Store(e)
    }
}

fn send(ch: &mut Channel, r: &Response) -> Result<(), HandlerError> {
    Ok(ch.send(&to_bytes(r))?)
}

/// First up to eight Unicode scalar values, safe to slice even when the input is not ASCII.
fn head(s: &str) -> &str {
    let end = s.char_indices().nth(8).map(|(i, _)| i).unwrap_or(s.len());
    &s[..end]
}

fn recv(ch: &mut Channel) -> Result<Request, HandlerError> {
    let b = ch.recv()?;
    serde_json::from_slice(&b).map_err(|e| HandlerError::Protocol(format!("bad request: {e}")))
}

/// Accept connections until `stop` is set. The listener should be non-blocking or have a
/// short accept timeout for `stop` to be noticed promptly; this polls every 200 ms.
pub fn serve(listener: TcpListener, cfg: Arc<ServerConfig>, stop: Arc<AtomicBool>) -> std::io::Result<()> {
    listener.set_nonblocking(true)?;
    while !stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, peer)) => {
                if let Err(e) = stream.set_nonblocking(false) {
                    (cfg.log)(&format!("could not configure connection from {peer}: {e}"));
                    continue;
                }
                if !is_lan_peer(peer.ip()) {
                    (cfg.log)(&format!("refused non-LAN peer {peer}"));
                    continue;
                }
                let cfg = cfg.clone();
                std::thread::spawn(move || {
                    if let Err(e) = handle_connection(stream, &cfg) {
                        (cfg.log)(&format!("connection from {peer} ended: {e:?}"));
                    }
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(200))
            }
            // A connection aborted in the backlog is routine (probes, Bonjour, port
            // scanners) and must not bring the endpoint down. The raw EMFILE/ENFILE codes
            // are transient descriptor exhaustion; back off instead of exiting.
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::ConnectionAborted
                        | std::io::ErrorKind::ConnectionReset
                        | std::io::ErrorKind::Interrupted
                        | std::io::ErrorKind::TimedOut
                ) =>
            {
                (cfg.log)(&format!("transient accept error: {e}"));
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) if matches!(e.raw_os_error(), Some(23) | Some(24)) => {
                (cfg.log)(&format!("accept: out of file descriptors ({e}); backing off"));
                std::thread::sleep(Duration::from_secs(1));
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn handle_connection(stream: TcpStream, cfg: &ServerConfig) -> Result<(), HandlerError> {
    stream.set_read_timeout(Some(Duration::from_secs(120))).ok();
    stream.set_write_timeout(Some(Duration::from_secs(60))).ok();
    let mut ch = Channel::accept(stream, &cfg.identity)?;
    let key = hex(ch.remote_static());
    let dev = device_id(ch.remote_static());
    let mut store = ServerStore::open(&cfg.store_path)?;

    let (device_name, version) = match recv(&mut ch)? {
        Request::Hello { protocol_version, min_protocol_version, device_name, .. } => {
            if protocol_version < MIN_PROTOCOL_VERSION || min_protocol_version > PROTOCOL_VERSION {
                send(&mut ch, &Response::Error {
                    code: "protocol_mismatch".into(),
                    message: format!("Mac speaks {MIN_PROTOCOL_VERSION}..={PROTOCOL_VERSION}, device {min_protocol_version}..={protocol_version}"),
                })?;
                return Ok(());
            }
            (device_name, protocol_version.min(PROTOCOL_VERSION))
        }
        _ => return Err(HandlerError::Protocol("expected hello".into())),
    };

    if !store.is_authorized(&key)? {
        let revoked = store.device_by_key(&key)?.is_some();
        send(&mut ch, &Response::NeedsPairing { revoked })?;
        return match recv(&mut ch) {
            Ok(Request::PairRequest { device_name }) => pair(&mut ch, &mut store, cfg, &key, &dev, &device_name),
            Ok(_) => {
                send(&mut ch, &Response::Error { code: "unauthorized".into(), message: "device is not paired".into() })?;
                Ok(())
            }
            Err(_) => Ok(()), // client hung up after learning it is not paired
        };
    }

    store.touch_device(&key)?;
    let server_id = device_id(&cfg.identity.public);
    send(&mut ch, &Response::Welcome {
        protocol_version: version,
        server_id,
        server_name: store.server_name()?,
        capabilities: CAPABILITIES.iter().map(|s| s.to_string()).collect(),
    })?;
    (cfg.log)(&format!("{device_name} ({}) connected", &dev[..8]));

    loop {
        let req = match recv(&mut ch) {
            Ok(r) => r,
            Err(HandlerError::Channel(ChannelError::Io(_))) => return Ok(()),
            Err(e) => return Err(e),
        };
        if !store.is_authorized(&key)? {
            send(&mut ch, &Response::Error { code: "revoked".into(), message: "this device's access was revoked on the Mac".into() })?;
            (cfg.log)(&format!("refused request from revoked device {}", &dev[..8]));
            return Ok(());
        }
        match req {
            Request::Push { ops } => {
                let mut results = Vec::with_capacity(ops.len());
                for op in &ops {
                    let r = store.apply_op(&dev, op)?;
                    (cfg.log)(&format!(
                        "op {} {} asset {} -> {}{} rev {}",
                        head(&op.op_id),
                        op.changes.keys().cloned().collect::<Vec<_>>().join(","),
                        head(&op.asset_id),
                        r.status,
                        if r.duplicate { " (duplicate)" } else { "" },
                        r.revision
                    ));
                    results.push(r);
                }
                if cfg.faults.drop_before_push_response.swap(false, Ordering::SeqCst) {
                    return Ok(()); // test: applied, but the ack never arrives
                }
                send(&mut ch, &Response::PushResult { results })?;
            }
            Request::Pull { since } => {
                let (assets, cursor) = store.changes_since(since)?;
                let conflicts = store.conflicts_for(&dev, since)?;
                send(&mut ch, &Response::PullResult { assets, conflicts, cursor })?;
            }
            Request::GetPreview { asset_id, preview_hash, offset, max_len } => {
                let Some((path, hash, size)) = store.preview_file(&asset_id)? else {
                    send(&mut ch, &Response::Error { code: "not_shared".into(), message: format!("asset {asset_id} is not shared") })?;
                    continue;
                };
                if hash != preview_hash {
                    send(&mut ch, &Response::Error { code: "preview_changed".into(), message: "the preview was regenerated; pull again".into() })?;
                    continue;
                }
                let len = (max_len.min(MAX_CHUNK) as u64).min(size.saturating_sub(offset)) as usize;
                let mut buf = vec![0u8; len];
                let mut f = std::fs::File::open(&path).map_err(|e| HandlerError::Protocol(e.to_string()))?;
                f.seek(SeekFrom::Start(offset)).map_err(|e| HandlerError::Protocol(e.to_string()))?;
                f.read_exact(&mut buf).map_err(|e| HandlerError::Protocol(e.to_string()))?;
                send(&mut ch, &Response::PreviewChunk { offset, total: size, len: len as u32 })?;
                ch.send(&buf)?;
                let left = cfg.faults.drop_after_preview_chunks.load(Ordering::SeqCst);
                if left > 0 {
                    if left == 1 {
                        cfg.faults.drop_after_preview_chunks.store(0, Ordering::SeqCst);
                        return Ok(()); // test: transfer interrupted
                    }
                    cfg.faults.drop_after_preview_chunks.store(left - 1, Ordering::SeqCst);
                }
            }
            Request::Bye => return Ok(()),
            Request::Hello { .. } | Request::PairRequest { .. } => {
                send(&mut ch, &Response::Error { code: "bad_state".into(), message: "unexpected message".into() })?;
            }
        }
    }
}

fn pair(ch: &mut Channel, store: &mut ServerStore, cfg: &ServerConfig, key: &str, dev: &str, name: &str) -> Result<(), HandlerError> {
    let name: String = name.chars().filter(|c| !c.is_control()).take(64).collect();
    let id = store.create_pairing_request(key, dev, &name, ch.sas())?;
    // The code is deliberately NOT printed here: the owner must read it off the phone and
    // type it on the Mac, which is what proves both ends saw the same handshake.
    (cfg.log)(&format!(
        "pairing request #{id} from \"{name}\" (device {}). To approve, run: latent-syncd approve <code shown on the iPhone>",
        &dev[..8]
    ));
    send(ch, &Response::PairPending { sas: ch.sas().to_string() })?;
    let deadline = Instant::now() + cfg.pairing_timeout;
    let server_id = device_id(&cfg.identity.public);
    loop {
        let state = store.pairing_state(id)?;
        let (approved, reason) = match state.as_str() {
            "approved" => (true, String::new()),
            "denied" => (false, "denied on the Mac".to_string()),
            "expired" => (false, "request expired".to_string()),
            _ if Instant::now() > deadline => {
                store.deny(id)?;
                (false, "not approved in time".to_string())
            }
            _ => {
                std::thread::sleep(Duration::from_millis(200));
                continue;
            }
        };
        (cfg.log)(&format!("pairing request #{id}: {}", if approved { "approved" } else { &reason }));
        send(ch, &Response::PairResult { approved, server_id, server_name: store.server_name()?, reason })?;
        return Ok(());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lan_filter() {
        for ok in ["127.0.0.1", "10.1.2.3", "192.168.1.20", "172.16.0.9", "169.254.3.3", "::1", "fe80::1", "fd00::5", "::ffff:192.168.0.2"] {
            assert!(is_lan_peer(ok.parse().unwrap()), "{ok}");
        }
        for bad in ["8.8.8.8", "100.64.0.1", "2001:4860::8888", "::ffff:1.1.1.1"] {
            assert!(!is_lan_peer(bad.parse().unwrap()), "{bad}");
        }
    }
}
