//! The ladder: every way this device might reach a peer, best first.

use crate::net::{classify_here as classify, Rung};
use crate::store::PeerRecord;
use std::net::{IpAddr, SocketAddr};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Target {
    Addr(SocketAddr),
    /// `host:port` that still needs resolving.
    Host(String),
    /// A relay spec, `host:port#token`.
    Relay(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Candidate {
    pub rung: Rung,
    pub target: Target,
}

impl Candidate {
    pub fn label(&self) -> String {
        match &self.target {
            Target::Addr(a) => a.to_string(),
            Target::Host(h) => h.clone(),
            Target::Relay(r) => format!("relay {}", crate::relay::split_token(r).0),
        }
    }
}

/// Builds the ladder for one peer from everything known about it.
///
/// * `discovered`: where its LAN beacon was last heard, if recently.
/// * `usb`: try the `adb reverse` loopback port (phones only).
/// * `my_relays`: relays this device is configured with, tried along with the peer's.
pub fn candidates(peer: &PeerRecord, discovered: Option<SocketAddr>, usb: bool, my_relays: &[String]) -> Vec<Candidate> {
    let mut out: Vec<Candidate> = Vec::new();
    let mut push = |c: Candidate| {
        if !out.contains(&c) {
            out.push(c);
        }
    };
    if usb {
        push(Candidate { rung: Rung::Usb, target: Target::Addr(SocketAddr::from(([127, 0, 0, 1], crate::USB_PORT))) });
    }
    if let Some(a) = discovered {
        push(Candidate { rung: Rung::Lan, target: Target::Addr(a) });
    }
    for a in peer.addrs.iter().take(12) {
        let Ok(ip) = a.ip.parse::<IpAddr>() else { continue };
        let Some(rung) = classify(ip) else { continue };
        push(Candidate { rung, target: Target::Addr(SocketAddr::new(ip, a.port)) });
    }
    for m in &peer.manual {
        let hp = crate::net::with_port(m, crate::DEFAULT_PORT);
        let rung = match hp.parse::<SocketAddr>() {
            Ok(sa) => classify(sa.ip()).unwrap_or(Rung::Public),
            Err(_) if hp.contains(".ts.net") => Rung::Tailscale,
            Err(_) => Rung::Public,
        };
        match hp.parse::<SocketAddr>() {
            Ok(sa) => push(Candidate { rung, target: Target::Addr(sa) }),
            Err(_) => push(Candidate { rung, target: Target::Host(hp) }),
        }
    }
    for r in peer.relays.iter().chain(my_relays.iter()) {
        push(Candidate { rung: Rung::Relay, target: Target::Relay(r.clone()) });
    }
    out.sort_by_key(|c| c.rung);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Kind, SeenAddr};

    #[test]
    fn ordered_and_deduplicated() {
        let peer = PeerRecord {
            id: "x".into(),
            name: "x".into(),
            kind: Kind::Desktop,
            key: String::new(),
            addrs: vec![
                SeenAddr { ip: "100.64.0.9".into(), port: 1, seen: 0 },
                SeenAddr { ip: "192.168.1.9".into(), port: 1, seen: 0 },
                SeenAddr { ip: "127.0.0.1".into(), port: 1, seen: 0 },
            ],
            manual: vec!["home.example.org".into(), "desk.tail1234.ts.net:5".into()],
            relays: vec!["relay.example.org".into()],
            paired_at: 0,
            allow: Default::default(),
            send: Default::default(),
        };
        let c = candidates(&peer, Some("192.168.1.9:1".parse().unwrap()), true, &["relay.example.org".into()]);
        let rungs: Vec<Rung> = c.iter().map(|c| c.rung).collect();
        assert_eq!(rungs, vec![Rung::Usb, Rung::Lan, Rung::Tailscale, Rung::Tailscale, Rung::Public, Rung::Relay]);
    }
}
