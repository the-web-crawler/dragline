//! Addresses: which rung of the ladder an address belongs to, what this machine's
//! addresses are, and how sockets are tuned so a dead path is noticed quickly.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;
use tokio::net::TcpStream;

/// The ladder, best first. A session always prefers the lowest rung that works and
/// climbs back when a better one returns.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Rung {
    /// USB cable, through `adb reverse`.
    Usb = 0,
    /// Same local network.
    Lan = 1,
    /// Tailscale (or any address in its ranges).
    Tailscale = 2,
    /// A public or manually entered address.
    Public = 3,
    /// Through a relay that sees only ciphertext.
    Relay = 4,
}

impl Rung {
    pub fn from_u8(n: u8) -> Rung {
        match n {
            0 => Rung::Usb,
            1 => Rung::Lan,
            2 => Rung::Tailscale,
            3 => Rung::Public,
            _ => Rung::Relay,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Rung::Usb => "usb",
            Rung::Lan => "lan",
            Rung::Tailscale => "tailscale",
            Rung::Public => "public",
            Rung::Relay => "relay",
        }
    }
}

/// Which rung an address is on, or `None` if it is no use to another device.
pub fn classify(ip: IpAddr) -> Option<Rung> {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            if v4.is_loopback() || v4.is_unspecified() || v4.is_multicast() || v4.is_broadcast() {
                None
            } else if o[0] == 100 && (o[1] & 0xc0) == 64 {
                Some(Rung::Tailscale)
            } else if v4.is_private() || v4.is_link_local() {
                Some(Rung::Lan)
            } else {
                Some(Rung::Public)
            }
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return classify(IpAddr::V4(v4));
            }
            let s = v6.segments();
            if v6.is_loopback() || v6.is_unspecified() || v6.is_multicast() {
                None
            } else if (s[0] & 0xffc0) == 0xfe80 {
                None // link-local needs a scope; the IPv4 or ULA address covers the LAN
            } else if s[0] == 0xfd7a && s[1] == 0x115c && s[2] == 0xa1e0 {
                Some(Rung::Tailscale)
            } else if (s[0] & 0xfe00) == 0xfc00 {
                Some(Rung::Lan)
            } else {
                Some(Rung::Public)
            }
        }
    }
}

/// Like [`classify`], but an address inside one of this machine's own subnets is on
/// the local network whatever range it is in (campus and office networks often hand
/// out public addresses).
pub fn classify_here(ip: IpAddr) -> Option<Rung> {
    let rung = classify(ip)?;
    if rung != Rung::Public {
        return Some(rung);
    }
    if let (IpAddr::V4(v4), Ok(ifs)) = (ip, if_addrs::get_if_addrs()) {
        for i in ifs {
            if i.is_loopback() || ignored_iface(&i.name) {
                continue;
            }
            if let if_addrs::IfAddr::V4(a) = &i.addr {
                let mask = u32::from(a.netmask);
                // A /32 or a default-route-sized mask says nothing about neighbours.
                if mask != 0 && mask != u32::MAX && mask.leading_ones() >= 16 && (u32::from(a.ip) & mask) == (u32::from(v4) & mask) {
                    return Some(Rung::Lan);
                }
            }
        }
    }
    Some(rung)
}

/// `::ffff:1.2.3.4` and `1.2.3.4` are the same place; use the short form.
pub fn canonical(addr: SocketAddr) -> SocketAddr {
    SocketAddr::new(addr.ip().to_canonical(), addr.port())
}

/// Interfaces that never lead to another device of ours.
fn ignored_iface(name: &str) -> bool {
    ["docker", "veth", "br-", "virbr", "podman", "cni", "lxc", "vmnet", "vboxnet", "dummy", "rmnet_ims"]
        .iter()
        .any(|p| name.starts_with(p))
}

/// This machine's addresses worth telling a peer about.
pub fn local_addrs() -> Vec<IpAddr> {
    let mut out: Vec<IpAddr> = Vec::new();
    if let Ok(ifs) = if_addrs::get_if_addrs() {
        for i in ifs {
            if i.is_loopback() || ignored_iface(&i.name) {
                continue;
            }
            let ip = i.ip();
            if classify(ip).is_some() && !out.contains(&ip) {
                out.push(ip);
            }
        }
    }
    out.sort_by_key(|ip| (classify(*ip), ip.is_ipv6()));
    out.truncate(16);
    out
}

/// Where to send LAN beacons: every interface's broadcast address plus the global one.
pub fn broadcast_addrs() -> Vec<Ipv4Addr> {
    let mut out = vec![Ipv4Addr::BROADCAST];
    if let Ok(ifs) = if_addrs::get_if_addrs() {
        for i in ifs {
            if i.is_loopback() || ignored_iface(&i.name) {
                continue;
            }
            if let if_addrs::IfAddr::V4(v4) = &i.addr {
                if classify(IpAddr::V4(v4.ip)) != Some(Rung::Lan) {
                    continue;
                }
                if let Some(b) = v4.broadcast {
                    if !out.contains(&b) {
                        out.push(b);
                    }
                }
            }
        }
    }
    out
}

/// Low latency, and a path that stops answering is dropped by the kernel in about
/// twenty seconds instead of TCP's default quarter of an hour. The session notices
/// sooner than that; this is the backstop.
pub fn tune(stream: &TcpStream) {
    let _ = stream.set_nodelay(true);
    let sock = socket2::SockRef::from(stream);
    let ka = socket2::TcpKeepalive::new().with_time(Duration::from_secs(30)).with_interval(Duration::from_secs(10));
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let ka = ka.with_retries(3);
    let _ = sock.set_tcp_keepalive(&ka);
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let _ = sock.set_tcp_user_timeout(Some(Duration::from_secs(20)));
}

pub async fn connect(addr: SocketAddr, timeout: Duration) -> Result<TcpStream> {
    let s = tokio::time::timeout(timeout, TcpStream::connect(addr)).await??;
    tune(&s);
    Ok(s)
}

/// Resolves `host:port` (a name or a literal) to socket addresses.
pub async fn resolve(hostport: &str, default_port: u16) -> Vec<SocketAddr> {
    let target = with_port(hostport, default_port);
    match tokio::time::timeout(Duration::from_secs(4), tokio::net::lookup_host(target)).await {
        Ok(Ok(it)) => it.collect(),
        _ => Vec::new(),
    }
}

/// Adds `default_port` unless the text already ends in a port.
pub fn with_port(hostport: &str, default_port: u16) -> String {
    let h = hostport.trim();
    if h.parse::<SocketAddr>().is_ok() {
        return h.to_string();
    }
    if let Ok(ip) = h.parse::<IpAddr>() {
        return SocketAddr::new(ip, default_port).to_string();
    }
    match h.rsplit_once(':') {
        Some((_, p)) if p.parse::<u16>().is_ok() && !h.starts_with('[') => h.to_string(),
        Some((_, p)) if p.parse::<u16>().is_ok() && h.contains("]:") => h.to_string(),
        _ => format!("{h}:{default_port}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rungs() {
        let c = |s: &str| classify(s.parse().unwrap());
        assert_eq!(c("192.168.1.5"), Some(Rung::Lan));
        assert_eq!(c("10.0.2.2"), Some(Rung::Lan));
        assert_eq!(c("100.113.183.33"), Some(Rung::Tailscale));
        assert_eq!(c("100.128.0.1"), Some(Rung::Public));
        assert_eq!(c("8.8.8.8"), Some(Rung::Public));
        assert_eq!(c("127.0.0.1"), None);
        assert_eq!(c("fe80::1"), None);
        assert_eq!(c("fd7a:115c:a1e0::1"), Some(Rung::Tailscale));
        assert_eq!(c("fd00::1"), Some(Rung::Lan));
        assert_eq!(c("2001:db8::1"), Some(Rung::Public));
        assert!(Rung::Usb < Rung::Lan && Rung::Lan < Rung::Tailscale && Rung::Public < Rung::Relay);
    }

    #[test]
    fn ports() {
        assert_eq!(with_port("example.com", 1), "example.com:1");
        assert_eq!(with_port("example.com:99", 1), "example.com:99");
        assert_eq!(with_port("10.0.0.1", 7), "10.0.0.1:7");
        assert_eq!(with_port("10.0.0.1:8", 7), "10.0.0.1:8");
        assert_eq!(with_port("fd00::1", 7), "[fd00::1]:7");
        assert_eq!(with_port("[fd00::1]:9", 7), "[fd00::1]:9");
    }
}
