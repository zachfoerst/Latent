//! Authenticated, encrypted channel: `Noise_XX_25519_ChaChaPoly_BLAKE2s` over TCP.
//!
//! * **XX** gives mutual authentication with static keys and hides both identities from
//!   passive observers. Each side learns the other's static public key; authorisation is
//!   then a lookup of that key (server: authorised devices; device: the pinned Mac key).
//! * The prologue binds the protocol name and version, so a downgrade fails the handshake.
//! * The **short authentication string** (SAS) is derived from the handshake hash. Both
//!   ends of one handshake compute the same six digits; a man in the middle runs two
//!   handshakes and cannot make their digits match, so typing the phone's code on the Mac
//!   proves there is no one in between.
//!
//! Framing: each Noise message is sent as `u16 BE length || ciphertext`. One application
//! message may span several Noise messages; the first plaintext byte of each is 1 for the
//! final fragment and 0 otherwise.

use std::io::{Read, Write};
use std::net::TcpStream;

/// Noise protocol name.
pub const NOISE_PARAMS: &str = "Noise_XX_25519_ChaChaPoly_BLAKE2s";
const PROLOGUE: &[u8] = b"latent-sync/1";
const MAX_NOISE: usize = 65_535;
const TAG: usize = 16;
const MAX_FRAGMENT: usize = MAX_NOISE - TAG - 1;
/// Largest application message accepted (bounds memory on malformed input).
pub const MAX_MESSAGE: usize = 8 << 20;

/// Channel errors.
#[derive(Debug)]
pub enum ChannelError {
    /// Socket error.
    Io(std::io::Error),
    /// Handshake or decryption failure (wrong key, tampering, protocol mismatch).
    Crypto(String),
    /// Peer violated framing.
    Protocol(String),
}

impl std::fmt::Display for ChannelError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ChannelError::Io(e) => write!(f, "network: {e}"),
            ChannelError::Crypto(e) => write!(f, "secure channel: {e}"),
            ChannelError::Protocol(e) => write!(f, "protocol: {e}"),
        }
    }
}
impl std::error::Error for ChannelError {}
impl From<std::io::Error> for ChannelError {
    fn from(e: std::io::Error) -> Self {
        ChannelError::Io(e)
    }
}
impl From<snow::Error> for ChannelError {
    fn from(e: snow::Error) -> Self {
        ChannelError::Crypto(e.to_string())
    }
}

/// A static X25519 identity.
#[derive(Clone)]
pub struct Identity {
    /// 32-byte private key.
    pub private: Vec<u8>,
    /// 32-byte public key.
    pub public: Vec<u8>,
}

impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Identity(public={})", hex(&self.public))
    }
}

impl Identity {
    /// Generate a new random identity (OS CSPRNG).
    pub fn generate() -> Identity {
        let b = snow::Builder::new(NOISE_PARAMS.parse().expect("valid params"));
        let kp = b.generate_keypair().expect("keypair");
        Identity { private: kp.private, public: kp.public }
    }

    /// Serialise as 128 hex chars (private || public), the form stored in the Keychain.
    pub fn to_hex(&self) -> String {
        format!("{}{}", hex(&self.private), hex(&self.public))
    }

    /// Parse [`Identity::to_hex`].
    pub fn from_hex(s: &str) -> Option<Identity> {
        let b = unhex(s)?;
        (b.len() == 64).then(|| Identity { private: b[..32].to_vec(), public: b[32..].to_vec() })
    }

    /// Short fingerprint of the public key for display ("ab12-cd34-ef56-7890").
    pub fn fingerprint(&self) -> String {
        fingerprint(&self.public)
    }
}

/// Fingerprint of a public key.
pub fn fingerprint(public: &[u8]) -> String {
    let h = blake3::hash(public).to_hex().to_string();
    format!("{}-{}-{}-{}", &h[0..4], &h[4..8], &h[8..12], &h[12..16])
}

/// Stable id of a device, derived from its public key so it cannot be claimed by another key.
pub fn device_id(public: &[u8]) -> String {
    let mut h = blake3::Hasher::new();
    h.update(b"latent-sync/device-id/v1\0");
    h.update(public);
    h.finalize().to_hex()[..32].to_string()
}

/// Lowercase hex.
pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Parse lowercase/uppercase hex.
pub fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

/// An established channel.
pub struct Channel {
    stream: TcpStream,
    transport: snow::TransportState,
    remote_static: Vec<u8>,
    sas: String,
    buf: Vec<u8>,
}

fn sas_from_hash(hh: &[u8]) -> String {
    let mut h = blake3::Hasher::new();
    h.update(b"latent-sync/sas/v1\0");
    h.update(hh);
    let d = h.finalize();
    let n = u64::from_le_bytes(d.as_bytes()[..8].try_into().unwrap()) % 1_000_000;
    format!("{n:06}")
}

fn write_frame(s: &mut TcpStream, data: &[u8]) -> Result<(), ChannelError> {
    s.write_all(&(data.len() as u16).to_be_bytes())?;
    s.write_all(data)?;
    Ok(())
}

fn read_frame(s: &mut TcpStream, buf: &mut Vec<u8>) -> Result<(), ChannelError> {
    let mut len = [0u8; 2];
    s.read_exact(&mut len)?;
    let n = u16::from_be_bytes(len) as usize;
    buf.resize(n, 0);
    s.read_exact(buf)?;
    Ok(())
}

impl Channel {
    /// Run the initiator (device) side of the handshake.
    pub fn connect(mut stream: TcpStream, me: &Identity) -> Result<Channel, ChannelError> {
        stream.set_nodelay(true).ok();
        let mut hs = snow::Builder::new(NOISE_PARAMS.parse().expect("params"))
            .local_private_key(&me.private)?
            .prologue(PROLOGUE)?
            .build_initiator()?;
        let mut msg = vec![0u8; MAX_NOISE];
        let mut buf = Vec::new();
        let mut payload = vec![0u8; MAX_NOISE];
        // -> e
        let n = hs.write_message(&[], &mut msg)?;
        write_frame(&mut stream, &msg[..n])?;
        // <- e, ee, s, es
        read_frame(&mut stream, &mut buf)?;
        hs.read_message(&buf, &mut payload)?;
        // -> s, se
        let n = hs.write_message(&[], &mut msg)?;
        write_frame(&mut stream, &msg[..n])?;
        Self::finish(stream, hs)
    }

    /// Run the responder (Mac) side of the handshake.
    pub fn accept(mut stream: TcpStream, me: &Identity) -> Result<Channel, ChannelError> {
        stream.set_nodelay(true).ok();
        let mut hs = snow::Builder::new(NOISE_PARAMS.parse().expect("params"))
            .local_private_key(&me.private)?
            .prologue(PROLOGUE)?
            .build_responder()?;
        let mut msg = vec![0u8; MAX_NOISE];
        let mut buf = Vec::new();
        let mut payload = vec![0u8; MAX_NOISE];
        read_frame(&mut stream, &mut buf)?;
        hs.read_message(&buf, &mut payload)?;
        let n = hs.write_message(&[], &mut msg)?;
        write_frame(&mut stream, &msg[..n])?;
        read_frame(&mut stream, &mut buf)?;
        hs.read_message(&buf, &mut payload)?;
        Self::finish(stream, hs)
    }

    fn finish(stream: TcpStream, hs: snow::HandshakeState) -> Result<Channel, ChannelError> {
        let remote_static = hs
            .get_remote_static()
            .ok_or_else(|| ChannelError::Crypto("peer sent no static key".into()))?
            .to_vec();
        let sas = sas_from_hash(hs.get_handshake_hash());
        let transport = hs.into_transport_mode()?;
        Ok(Channel { stream, transport, remote_static, sas, buf: Vec::new() })
    }

    /// The peer's authenticated static public key.
    pub fn remote_static(&self) -> &[u8] {
        &self.remote_static
    }

    /// Six-digit short authentication string for this handshake.
    pub fn sas(&self) -> &str {
        &self.sas
    }

    /// Underlying socket (for timeouts and peer address).
    pub fn stream(&self) -> &TcpStream {
        &self.stream
    }

    /// Send one application message.
    pub fn send(&mut self, data: &[u8]) -> Result<(), ChannelError> {
        if data.len() > MAX_MESSAGE {
            return Err(ChannelError::Protocol("message too large".into()));
        }
        let mut out = vec![0u8; MAX_NOISE];
        let mut plain = Vec::with_capacity(MAX_FRAGMENT + 1);
        let mut chunks = data.chunks(MAX_FRAGMENT).peekable();
        if data.is_empty() {
            let n = self.transport.write_message(&[1], &mut out)?;
            return write_frame(&mut self.stream, &out[..n]);
        }
        while let Some(c) = chunks.next() {
            plain.clear();
            plain.push(if chunks.peek().is_none() { 1 } else { 0 });
            plain.extend_from_slice(c);
            let n = self.transport.write_message(&plain, &mut out)?;
            write_frame(&mut self.stream, &out[..n])?;
        }
        self.stream.flush()?;
        Ok(())
    }

    /// Receive one application message.
    pub fn recv(&mut self) -> Result<Vec<u8>, ChannelError> {
        let mut msg = Vec::new();
        let mut plain = vec![0u8; MAX_NOISE];
        loop {
            let mut buf = std::mem::take(&mut self.buf);
            read_frame(&mut self.stream, &mut buf)?;
            let n = self.transport.read_message(&buf, &mut plain)?;
            self.buf = buf;
            if n == 0 {
                return Err(ChannelError::Protocol("empty fragment".into()));
            }
            msg.extend_from_slice(&plain[1..n]);
            if msg.len() > MAX_MESSAGE {
                return Err(ChannelError::Protocol("message too large".into()));
            }
            if plain[0] == 1 {
                return Ok(msg);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn handshake_authenticates_both_ends_and_sas_matches() {
        let server = Identity::generate();
        let client = Identity::generate();
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let sp = server.public.clone();
        let cp = client.public.clone();
        let h = std::thread::spawn(move || {
            let (s, _) = l.accept().unwrap();
            let mut ch = Channel::accept(s, &server).unwrap();
            assert_eq!(ch.remote_static(), &cp[..]);
            let m = ch.recv().unwrap();
            ch.send(&m).unwrap();
            ch.sas().to_string()
        });
        let mut ch = Channel::connect(TcpStream::connect(addr).unwrap(), &client).unwrap();
        assert_eq!(ch.remote_static(), &sp[..]);
        let big: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        ch.send(&big).unwrap();
        assert_eq!(ch.recv().unwrap(), big, "multi-fragment message round trips");
        let server_sas = h.join().unwrap();
        assert_eq!(server_sas, ch.sas());
        assert_eq!(ch.sas().len(), 6);
    }

    #[test]
    fn identity_hex_round_trip() {
        let id = Identity::generate();
        let back = Identity::from_hex(&id.to_hex()).unwrap();
        assert_eq!(back.public, id.public);
        assert_eq!(back.private, id.private);
        assert_eq!(device_id(&id.public).len(), 32);
    }
}
