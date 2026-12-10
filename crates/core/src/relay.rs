//! The relay: the last rung, for two devices that cannot reach each other directly
//! and have no Tailscale. It joins two TCP connections that ask for the same room and
//! copies bytes. The bytes are a Noise session between the devices; the relay never
//! holds a key and cannot read or alter them.
//!
//! ```text
//! client -> "DRGR1" room[32] token_len[1] token
//! relay  -> 0x00 ... (keep-alive while waiting)
//! relay  -> 0x01 (matched, you answer) | 0x02 (matched, you start) | 0xff (refused)
//! then raw bytes both ways
//! ```

use anyhow::{bail, Result};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;

pub const MAGIC: &[u8; 5] = b"DRGR1";

/// The room two paired devices meet in: a hash of both public keys, so it means
/// nothing to anyone else and neither key is shown to the relay.
pub fn room(a: &[u8; 32], b: &[u8; 32]) -> [u8; 32] {
    let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
    let mut h = Sha256::new();
    h.update(b"dragline-relay-room-v1");
    h.update(lo);
    h.update(hi);
    h.finalize().into()
}

/// Splits `host:port#token`.
pub fn split_token(spec: &str) -> (&str, &str) {
    spec.split_once('#').unwrap_or((spec, ""))
}

/// Joins a room and waits up to `wait` for the other device. Returns the stream and
/// whether this side starts the handshake.
pub async fn join(spec: &str, room: &[u8; 32], wait: Option<Duration>) -> Result<(TcpStream, bool)> {
    let (hostport, token) = split_token(spec);
    let addrs = crate::net::resolve(hostport, crate::RELAY_PORT).await;
    let Some(addr) = addrs.first().copied() else { bail!("relay {hostport} did not resolve") };
    let mut s = crate::net::connect(addr, Duration::from_secs(6)).await?;
    let mut hello = Vec::with_capacity(40 + token.len());
    hello.extend_from_slice(MAGIC);
    hello.extend_from_slice(room);
    hello.push(token.len().min(255) as u8);
    hello.extend_from_slice(&token.as_bytes()[..token.len().min(255)]);
    s.write_all(&hello).await?;

    let deadline = wait.map(|w| tokio::time::Instant::now() + w);
    loop {
        let mut b = [0u8; 1];
        // The relay sends a keep-alive every 20 s; silence for 50 s means it is gone.
        let mut limit = Duration::from_secs(50);
        if let Some(d) = deadline {
            let left = d.saturating_duration_since(tokio::time::Instant::now());
            if left.is_zero() {
                bail!("nobody else in the relay room");
            }
            limit = limit.min(left);
        }
        match tokio::time::timeout(limit, s.read_exact(&mut b)).await {
            Ok(Ok(_)) => match b[0] {
                0x00 => continue,
                0x01 => return Ok((s, false)),
                0x02 => return Ok((s, true)),
                _ => bail!("relay refused the connection"),
            },
            Ok(Err(e)) => return Err(e.into()),
            Err(_) if deadline.is_some() => bail!("nobody else in the relay room"),
            Err(_) => bail!("relay went quiet"),
        }
    }
}

#[derive(Clone, Default)]
pub struct RelayOptions {
    /// If set, clients must present this token.
    pub token: Option<String>,
    /// Most rooms with someone waiting.
    pub max_waiting: usize,
}

type Rooms = Arc<Mutex<HashMap<[u8; 32], oneshot::Sender<TcpStream>>>>;

/// Runs a relay on `listener` until the task is dropped.
pub async fn serve(listener: TcpListener, opts: RelayOptions) -> Result<()> {
    let rooms: Rooms = Arc::default();
    let max_waiting = if opts.max_waiting == 0 { 4096 } else { opts.max_waiting };
    loop {
        let (stream, from) = listener.accept().await?;
        let rooms = rooms.clone();
        let opts = opts.clone();
        tokio::spawn(async move {
            if let Err(e) = client(stream, rooms, opts, max_waiting).await {
                tracing::debug!("relay client {from}: {e}");
            }
        });
    }
}

async fn client(mut s: TcpStream, rooms: Rooms, opts: RelayOptions, max_waiting: usize) -> Result<()> {
    crate::net::tune(&s);
    let mut head = [0u8; 38];
    tokio::time::timeout(Duration::from_secs(10), s.read_exact(&mut head)).await??;
    if &head[..5] != MAGIC {
        bail!("bad magic");
    }
    let mut room = [0u8; 32];
    room.copy_from_slice(&head[5..37]);
    let mut token = vec![0u8; head[37] as usize];
    tokio::time::timeout(Duration::from_secs(10), s.read_exact(&mut token)).await??;
    if let Some(want) = &opts.token {
        use subtle::ConstantTimeEq;
        if !bool::from(want.as_bytes().ct_eq(&token)) {
            let _ = s.write_all(&[0xff]).await;
            bail!("bad token");
        }
    }

    // Someone already waiting? Hand them this stream.
    let waiting = rooms.lock().unwrap().remove(&room);
    let mut s = match waiting {
        Some(tx) => match tx.send(s) {
            Ok(()) => return Ok(()),
            Err(s) => s, // the waiter left a moment ago; wait in its place
        },
        None => s,
    };

    let (tx, mut rx) = oneshot::channel();
    let full = {
        let mut g = rooms.lock().unwrap();
        if g.len() >= max_waiting {
            true
        } else {
            g.insert(room, tx);
            false
        }
    };
    if full {
        let _ = s.write_all(&[0xff]).await;
        bail!("relay full");
    }
    let mut tick = tokio::time::interval(Duration::from_secs(20));
    let mut probe = [0u8; 1];
    let mut other = loop {
        tokio::select! {
            got = &mut rx => match got {
                Ok(other) => break other,
                Err(_) => return Ok(()), // replaced by a newer waiter
            },
            _ = tick.tick() => {
                if s.write_all(&[0x00]).await.is_err() {
                    forget(&rooms, &room);
                    return Ok(());
                }
            }
            // A waiting client has nothing to say; any read result means it left or misbehaved.
            _ = s.read(&mut probe) => {
                forget(&rooms, &room);
                return Ok(());
            }
        }
    };
    s.write_all(&[0x01]).await?;
    other.write_all(&[0x02]).await?;
    let _ = tokio::io::copy_bidirectional(&mut s, &mut other).await;
    Ok(())
}

fn forget(rooms: &Rooms, room: &[u8; 32]) {
    let mut g = rooms.lock().unwrap();
    if g.get(room).map(|tx| tx.is_closed()).unwrap_or(false) {
        g.remove(room);
    }
}
