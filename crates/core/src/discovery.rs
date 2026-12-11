//! LAN discovery: a small UDP broadcast saying "this device is here, on this port".
//!
//! A beacon is a hint and nothing more. It is not authenticated and does not need to
//! be: all it can do is make a peer try an address, and the Noise handshake there
//! either proves the right key or fails.

use crate::store::Kind;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, Notify};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Beacon {
    pub v: u32,
    pub id: String,
    pub name: String,
    pub kind: Kind,
    pub port: u16,
    /// The device is showing a pairing code right now.
    #[serde(default)]
    pub pairing: bool,
    /// Every address the device has, best first: the one the beacon arrived from is
    /// not always the one that can be dialled (a VPN on the phone, for one).
    #[serde(default)]
    pub addrs: Vec<IpAddr>,
}

#[derive(Clone, Debug)]
pub struct Seen {
    pub beacon: Beacon,
    pub addr: SocketAddr,
    pub at: Instant,
}

pub struct Discovery {
    seen: Mutex<HashMap<String, Seen>>,
    /// Whether this node broadcasts on a timer. A phone only does while it is looking
    /// for a desktop; a desktop always does.
    pub periodic: AtomicBool,
    pub pairing: AtomicBool,
    kick: Notify,
}

impl Discovery {
    pub fn new(periodic: bool) -> Arc<Discovery> {
        Arc::new(Discovery { seen: Mutex::default(), periodic: AtomicBool::new(periodic), pairing: AtomicBool::new(false), kick: Notify::new() })
    }

    /// Devices heard from in the last minute.
    pub fn recent(&self) -> Vec<Seen> {
        let mut g = self.seen.lock().unwrap();
        g.retain(|_, s| s.at.elapsed() < Duration::from_secs(60));
        g.values().cloned().collect()
    }

    pub fn lookup(&self, id: &str) -> Option<SocketAddr> {
        let g = self.seen.lock().unwrap();
        g.get(id).filter(|s| s.at.elapsed() < Duration::from_secs(60)).map(|s| s.addr)
    }

    /// Broadcast now (network changed, pairing started).
    pub fn announce(&self) {
        self.kick.notify_one();
    }

    /// Binds the beacon port and runs until dropped. `heard` gets the id of each
    /// device whose beacon arrives.
    pub fn spawn(self: &Arc<Self>, me: Beacon, heard: mpsc::UnboundedSender<String>) {
        let this = self.clone();
        tokio::spawn(async move {
            let sock = match bind() {
                Ok(s) => Arc::new(s),
                Err(e) => {
                    tracing::warn!("LAN discovery unavailable: {e}");
                    return;
                }
            };
            let tx = sock.clone();
            let sender = {
                let this = this.clone();
                let me = me.clone();
                async move {
                    loop {
                        let periodic = this.periodic.load(Ordering::Relaxed) || this.pairing.load(Ordering::Relaxed);
                        if periodic {
                            let mut b = me.clone();
                            b.pairing = this.pairing.load(Ordering::Relaxed);
                            b.addrs = crate::net::local_addrs();
                            if let Ok(raw) = serde_json::to_vec(&b) {
                                for dst in crate::net::broadcast_addrs() {
                                    let _ = tx.send_to(&raw, SocketAddrV4::new(dst, crate::BEACON_PORT)).await;
                                }
                            }
                        }
                        let wait = if this.pairing.load(Ordering::Relaxed) { 2 } else { 8 };
                        tokio::select! {
                            _ = tokio::time::sleep(Duration::from_secs(wait)) => {}
                            _ = this.kick.notified() => {
                                // An explicit announce goes out even on a quiet node.
                                if !periodic {
                                    let mut me = me.clone();
                                    me.addrs = crate::net::local_addrs();
                                    if let Ok(raw) = serde_json::to_vec(&me) {
                                        for dst in crate::net::broadcast_addrs() {
                                            let _ = tx.send_to(&raw, SocketAddrV4::new(dst, crate::BEACON_PORT)).await;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            };
            let receiver = async {
                let mut buf = [0u8; 1024];
                loop {
                    let Ok((n, from)) = sock.recv_from(&mut buf).await else {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        continue;
                    };
                    let Ok(b) = serde_json::from_slice::<Beacon>(&buf[..n]) else { continue };
                    if b.id == me.id || b.id.len() > 64 || b.name.len() > 128 {
                        continue;
                    }
                    let addr = SocketAddr::new(from.ip().to_canonical(), b.port);
                    let id = b.id.clone();
                    let mut g = this.seen.lock().unwrap();
                    if g.len() > 256 {
                        g.retain(|_, s| s.at.elapsed() < Duration::from_secs(60));
                    }
                    g.insert(id.clone(), Seen { beacon: b, addr, at: Instant::now() });
                    drop(g);
                    let _ = heard.send(id);
                }
            };
            tokio::join!(sender, receiver);
        });
    }
}

fn bind() -> std::io::Result<UdpSocket> {
    let s = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::DGRAM, Some(socket2::Protocol::UDP))?;
    s.set_reuse_address(true)?;
    #[cfg(unix)]
    let _ = s.set_reuse_port(true);
    s.set_broadcast(true)?;
    s.set_nonblocking(true)?;
    s.bind(&SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), crate::BEACON_PORT).into())?;
    UdpSocket::from_std(s.into())
}
