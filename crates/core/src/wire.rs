//! One encrypted link over any ordered byte stream (TCP, a relayed TCP pair).
//!
//! ```text
//! dialer    -> "DRGL1"
//! both      <> Noise_XX_25519_ChaChaPoly_BLAKE2s (3 messages, u16 length prefix)
//! then      <> frames: [u16 len][ChaCha20-Poly1305(plaintext)], nonce = frame counter
//! plaintext  = [u8 kind][body]
//! ```
//!
//! XX gives each side the other's static key; the caller decides whether that key is a
//! paired device. Nothing here trusts an address.

use anyhow::{bail, Context, Result};
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufWriter, ReadHalf, WriteHalf};

pub const MAGIC: &[u8; 5] = b"DRGL1";
pub const NOISE: &str = "Noise_XX_25519_ChaChaPoly_BLAKE2s";
/// Largest plaintext in one frame. Small enough that an urgent frame never waits long
/// behind a file chunk.
pub const MAX_PLAIN: usize = 32 * 1024;
const TAG: usize = 16;

pub mod kind {
    pub const HELLO: u8 = 0x01;
    pub const SYNC: u8 = 0x02;
    pub const RESUME: u8 = 0x03;
    pub const DATA: u8 = 0x04;
    pub const ACK: u8 = 0x05;
    pub const PING: u8 = 0x06;
    pub const PONG: u8 = 0x07;
    pub const FAST: u8 = 0x08;
    pub const MEDIA: u8 = 0x09;
    pub const BULK: u8 = 0x0a;
    pub const BYE: u8 = 0x0b;
    pub const PAIR: u8 = 0x0c;
}

pub trait Stream: AsyncRead + AsyncWrite + Send + Unpin + 'static {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin + 'static> Stream for T {}
pub type BoxStream = Box<dyn Stream>;

pub struct LinkWriter {
    w: BufWriter<WriteHalf<BoxStream>>,
    noise: Arc<snow::StatelessTransportState>,
    nonce: u64,
    buf: Vec<u8>,
}

pub struct LinkReader {
    r: ReadHalf<BoxStream>,
    noise: Arc<snow::StatelessTransportState>,
    nonce: u64,
    buf: Vec<u8>,
}

pub struct Established {
    pub remote_static: [u8; 32],
    /// Unique to this handshake on both ends; pairing binds to it.
    pub handshake_hash: Vec<u8>,
    pub writer: LinkWriter,
    pub reader: LinkReader,
}

impl LinkWriter {
    /// Encrypts and queues one frame. Call [`flush`](Self::flush) when the queue is empty.
    pub async fn write(&mut self, plain: &[u8]) -> Result<()> {
        if plain.len() > MAX_PLAIN + 64 {
            bail!("frame too large: {}", plain.len());
        }
        self.buf.resize(plain.len() + TAG, 0);
        let n = self.noise.write_message(self.nonce, plain, &mut self.buf)?;
        self.nonce += 1;
        self.w.write_all(&(n as u16).to_be_bytes()).await?;
        self.w.write_all(&self.buf[..n]).await?;
        Ok(())
    }

    pub async fn flush(&mut self) -> Result<()> {
        self.w.flush().await?;
        Ok(())
    }

    pub async fn send(&mut self, plain: &[u8]) -> Result<()> {
        self.write(plain).await?;
        self.flush().await
    }

    pub async fn shutdown(&mut self) {
        let _ = self.w.shutdown().await;
    }
}

impl LinkReader {
    /// Reads and decrypts the next frame. A failed tag is fatal: the link is closed.
    pub async fn read(&mut self) -> Result<Vec<u8>> {
        let mut len = [0u8; 2];
        self.r.read_exact(&mut len).await?;
        let n = u16::from_be_bytes(len) as usize;
        if n < TAG {
            bail!("short frame");
        }
        self.buf.resize(n, 0);
        self.r.read_exact(&mut self.buf).await?;
        let mut out = vec![0u8; n - TAG];
        let m = self.noise.read_message(self.nonce, &self.buf, &mut out).context("frame failed authentication")?;
        self.nonce += 1;
        out.truncate(m);
        Ok(out)
    }
}

/// Runs the handshake. The initiator is whoever dialed (or whoever the relay named).
pub async fn handshake(mut stream: BoxStream, private: &[u8; 32], initiator: bool) -> Result<Established> {
    let builder = snow::Builder::new(NOISE.parse()?).local_private_key(private);
    let mut hs = if initiator { builder.build_initiator()? } else { builder.build_responder()? };
    let mut buf = vec![0u8; 1024];

    if initiator {
        stream.write_all(MAGIC).await?;
    } else {
        let mut magic = [0u8; 5];
        stream.read_exact(&mut magic).await?;
        if &magic != MAGIC {
            bail!("not a Dragline link");
        }
    }

    async fn send(s: &mut BoxStream, hs: &mut snow::HandshakeState, buf: &mut [u8]) -> Result<()> {
        let n = hs.write_message(&[], buf)?;
        s.write_all(&(n as u16).to_be_bytes()).await?;
        s.write_all(&buf[..n]).await?;
        s.flush().await?;
        Ok(())
    }
    async fn recv(s: &mut BoxStream, hs: &mut snow::HandshakeState, buf: &mut [u8]) -> Result<()> {
        let mut len = [0u8; 2];
        s.read_exact(&mut len).await?;
        let n = u16::from_be_bytes(len) as usize;
        if n > buf.len() {
            bail!("oversized handshake message");
        }
        s.read_exact(&mut buf[..n]).await?;
        let mut scratch = [0u8; 256];
        hs.read_message(&buf[..n], &mut scratch)?;
        Ok(())
    }

    if initiator {
        send(&mut stream, &mut hs, &mut buf).await?;
        recv(&mut stream, &mut hs, &mut buf).await?;
        send(&mut stream, &mut hs, &mut buf).await?;
    } else {
        recv(&mut stream, &mut hs, &mut buf).await?;
        send(&mut stream, &mut hs, &mut buf).await?;
        recv(&mut stream, &mut hs, &mut buf).await?;
    }

    let mut remote_static = [0u8; 32];
    remote_static.copy_from_slice(hs.get_remote_static().context("no remote static key")?);
    let handshake_hash = hs.get_handshake_hash().to_vec();
    let noise = Arc::new(hs.into_stateless_transport_mode()?);
    let (r, w) = tokio::io::split(stream);
    Ok(Established {
        remote_static,
        handshake_hash,
        writer: LinkWriter { w: BufWriter::with_capacity(64 * 1024, w), noise: noise.clone(), nonce: 0, buf: Vec::new() },
        reader: LinkReader { r, noise, nonce: 0, buf: Vec::new() },
    })
}

/// `[kind][json]`
pub fn json_frame(kind: u8, v: &impl serde::Serialize) -> Vec<u8> {
    let mut f = vec![kind];
    serde_json::to_writer(&mut f, v).expect("json frame");
    f
}

pub fn parse_json<T: serde::de::DeserializeOwned>(frame: &[u8]) -> Result<T> {
    Ok(serde_json::from_slice(frame.get(1..).unwrap_or(&[]))?)
}
