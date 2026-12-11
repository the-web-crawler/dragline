//! A node: this device's identity, its paired devices, and everything that keeps a
//! session with each of them up.
//!
//! Both ends listen and both ends dial. That matters after one of them has slept: the
//! one that wakes first reaches out, and an incoming connection is what wakes a
//! dozing phone's radio.

use crate::discovery::{Beacon, Discovery};
use crate::identity::Identity;
use crate::ladder::{self, Candidate, Target};
use crate::msg::Msg;
use crate::net::{self, Rung};
use crate::pairing::{self, PairInfo};
use crate::session::{self, Mode, NewLink, Peer, SessionEvent, Status};
use crate::store::{now_secs, Kind, PeerRecord, SeenAddr, Store};
use crate::wire::{self, kind, BoxStream, Established};
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, Notify, Semaphore};
use tokio::task::JoinHandle;

#[derive(Clone, Debug)]
pub struct NodeConfig {
    /// Where the identity key and paired-device list live.
    pub dir: PathBuf,
    pub name: String,
    pub kind: Kind,
    /// TCP port to listen on; 0 means the default, falling back to any free port.
    pub port: u16,
    /// Relays this device uses (`host:port` or `host:port#token`).
    pub relays: Vec<String>,
    /// Send LAN beacons all the time (desktops) or only while searching (phones).
    pub beacon_always: bool,
    /// Take part in LAN discovery at all.
    pub discovery: bool,
    /// Tell paired devices this machine's addresses so they can dial back.
    pub advertise: bool,
}

#[derive(Debug)]
pub enum Event {
    PeerUp(String),
    PeerDown(String),
    /// The best link to this peer changed (rung, address or latency class).
    LinkChanged(String),
    Msg { peer: String, msg: Msg },
    Paired(PeerRecord),
    Unpaired(String),
    /// A pairing attempt against our code failed; the code is now void.
    PairFailed(String),
}

#[derive(Clone, Debug, Serialize)]
pub struct LinkInfo {
    pub rung: Rung,
    pub label: String,
    pub rtt_ms: Option<u32>,
    pub links: usize,
    pub queued: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct PeerInfo {
    pub id: String,
    pub name: String,
    pub kind: Kind,
    pub fingerprint: String,
    pub up: bool,
    pub link: Option<LinkInfo>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Found {
    pub id: String,
    pub name: String,
    pub kind: Kind,
    pub addr: String,
    /// Other addresses the device says it has, with the port, best first.
    pub addrs: Vec<String>,
    pub pairing: bool,
    pub paired: bool,
}

#[derive(Serialize, Deserialize)]
struct Hello {
    v: u32,
    id: String,
    name: String,
    kind: Kind,
    /// Chosen by the dialer; names the link on both ends.
    link: u64,
    rung: u8,
    port: u16,
    #[serde(default)]
    pairing: bool,
}

struct Offer {
    code: String,
    until: Instant,
}

struct Entry {
    peer: Peer,
    kick: Arc<Notify>,
    tasks: Vec<JoinHandle<()>>,
}

struct Inner {
    cfg: NodeConfig,
    identity: Identity,
    store: Arc<Store>,
    peers: Mutex<HashMap<String, Entry>>,
    discovery: Arc<Discovery>,
    events: mpsc::Sender<Event>,
    sess_tx: mpsc::Sender<(String, SessionEvent)>,
    offer: Mutex<Option<Offer>>,
    port: AtomicU16,
    mode: Mutex<Mode>,
    handshakes: Arc<Semaphore>,
}

#[derive(Clone)]
pub struct Node {
    inner: Arc<Inner>,
}

impl Node {
    pub async fn start(cfg: NodeConfig) -> Result<(Node, mpsc::Receiver<Event>)> {
        std::fs::create_dir_all(&cfg.dir).with_context(|| format!("creating {}", cfg.dir.display()))?;
        let identity = Identity::load_or_create(&cfg.dir)?;
        let store = Arc::new(Store::open(&cfg.dir)?);
        let (events, events_rx) = mpsc::channel(1024);
        let (sess_tx, mut sess_rx) = mpsc::channel(1024);

        let want = if cfg.port == 0 { crate::DEFAULT_PORT } else { cfg.port };
        let listener = match bind(want) {
            Ok(l) => l,
            Err(e) if cfg.port == 0 => {
                tracing::warn!("port {want} unavailable ({e}); using another");
                bind(0)?
            }
            Err(e) => return Err(e).with_context(|| format!("listening on port {want}")),
        };
        let port = listener.local_addr()?.port();

        let inner = Arc::new(Inner {
            discovery: Discovery::new(cfg.beacon_always),
            cfg,
            identity,
            store,
            peers: Mutex::default(),
            events,
            sess_tx,
            offer: Mutex::new(None),
            port: AtomicU16::new(port),
            mode: Mutex::new(Mode::Active),
            handshakes: Arc::new(Semaphore::new(64)),
        });
        let node = Node { inner: inner.clone() };

        for rec in inner.store.all() {
            node.start_peer(&rec);
        }

        // Incoming connections.
        {
            let inner = inner.clone();
            tokio::spawn(async move {
                loop {
                    match listener.accept().await {
                        Ok((stream, from)) => {
                            net::tune(&stream);
                            let Ok(permit) = inner.handshakes.clone().try_acquire_owned() else { continue };
                            let node = Node { inner: inner.clone() };
                            tokio::spawn(async move {
                                let r = tokio::time::timeout(Duration::from_secs(15), node.accept(Box::new(stream), net::canonical(from).to_string(), false)).await;
                                if let Ok(Err(e)) = r {
                                    tracing::debug!("incoming {from}: {e:#}");
                                }
                                drop(permit);
                            });
                        }
                        Err(e) => {
                            tracing::warn!("accept: {e}");
                            tokio::time::sleep(Duration::from_millis(500)).await;
                        }
                    }
                }
            });
        }

        // Session events, re-labelled for the application.
        {
            let node = node.clone();
            tokio::spawn(async move {
                while let Some((id, ev)) = sess_rx.recv().await {
                    let out = match ev {
                        SessionEvent::Up => Event::PeerUp(id),
                        SessionEvent::Down => {
                            node.kick(&id);
                            Event::PeerDown(id)
                        }
                        SessionEvent::Link => Event::LinkChanged(id),
                        SessionEvent::Msg(msg) => Event::Msg { peer: id, msg },
                        SessionEvent::Unpaired => {
                            node.forget(&id, false);
                            continue;
                        }
                    };
                    if node.inner.events.send(out).await.is_err() {
                        break;
                    }
                }
            });
        }

        // LAN beacons: hearing a paired device that is not connected means dial now.
        if inner.cfg.discovery {
            let (heard_tx, mut heard_rx) = mpsc::unbounded_channel::<String>();
            let me = Beacon { v: crate::PROTOCOL, id: inner.identity.id(), name: inner.cfg.name.clone(), kind: inner.cfg.kind, port, pairing: false, addrs: Vec::new() };
            inner.discovery.spawn(me, heard_tx);
            let node = node.clone();
            tokio::spawn(async move {
                while let Some(id) = heard_rx.recv().await {
                    let wants = {
                        let g = node.inner.peers.lock().unwrap();
                        g.get(&id).map(|e| {
                            let s = e.peer.status();
                            !s.up || s.rung.map(|r| r > Rung::Lan).unwrap_or(true)
                        })
                    };
                    if wants == Some(true) {
                        node.kick(&id);
                    }
                }
            });
        }

        // Watch this machine's addresses. A change means the network moved under us:
        // tell peers the new addresses, test every link, and dial again at once.
        {
            let node = node.clone();
            tokio::spawn(async move {
                let mut last: Vec<std::net::IpAddr> = Vec::new();
                let mut first = true;
                loop {
                    let now = net::local_addrs();
                    if now != last || first {
                        last = now;
                        node.push_addrs(&last);
                        if !first {
                            tracing::info!("network changed: {:?}", last);
                            node.net_changed();
                        }
                        first = false;
                    }
                    tokio::time::sleep(Duration::from_secs(3)).await;
                }
            });
        }

        Ok((node, events_rx))
    }

    pub fn id(&self) -> String {
        self.inner.identity.id()
    }
    pub fn name(&self) -> &str {
        &self.inner.cfg.name
    }
    pub fn kind(&self) -> Kind {
        self.inner.cfg.kind
    }
    pub fn fingerprint(&self) -> String {
        crate::identity::fingerprint(&self.inner.identity.public)
    }
    pub fn port(&self) -> u16 {
        self.inner.port.load(Ordering::Relaxed)
    }
    pub fn store(&self) -> &Arc<Store> {
        &self.inner.store
    }

    pub fn peer(&self, id: &str) -> Option<Peer> {
        self.inner.peers.lock().unwrap().get(id).map(|e| e.peer.clone())
    }

    pub fn peers(&self) -> Vec<PeerInfo> {
        let g = self.inner.peers.lock().unwrap();
        let mut out: Vec<PeerInfo> = self
            .inner
            .store
            .all()
            .into_iter()
            .map(|rec| {
                let st: Status = g.get(&rec.id).map(|e| e.peer.status()).unwrap_or_default();
                PeerInfo {
                    fingerprint: hex::decode(&rec.key).map(|k| crate::identity::fingerprint(&k)).unwrap_or_default(),
                    id: rec.id,
                    name: rec.name,
                    kind: rec.kind,
                    up: st.up,
                    link: st.rung.map(|rung| LinkInfo { rung, label: st.label.clone(), rtt_ms: st.rtt_ms, links: st.links, queued: st.queued }),
                }
            })
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    /// Devices heard on the LAN in the last minute.
    pub fn discovered(&self) -> Vec<Found> {
        self.inner
            .discovery
            .recent()
            .into_iter()
            .map(|s| {
                let addrs = s.beacon.addrs.iter().map(|ip| SocketAddr::new(*ip, s.beacon.port)).filter(|a| *a != s.addr).map(|a| a.to_string()).collect();
                Found { paired: self.inner.store.get(&s.beacon.id).is_some(), id: s.beacon.id, name: s.beacon.name, kind: s.beacon.kind, addr: s.addr.to_string(), addrs, pairing: s.beacon.pairing }
            })
            .collect()
    }

    /// The device went to rest or came back (phone screen off/on).
    pub fn set_mode(&self, mode: Mode) {
        *self.inner.mode.lock().unwrap() = mode;
        let g = self.inner.peers.lock().unwrap();
        for e in g.values() {
            e.peer.set_mode(mode);
            if mode == Mode::Active {
                e.kick.notify_one();
            }
        }
    }

    /// The network changed, or the device woke: test every link and dial now.
    pub fn net_changed(&self) {
        self.inner.discovery.announce();
        let g = self.inner.peers.lock().unwrap();
        for e in g.values() {
            e.peer.wake();
            e.kick.notify_one();
        }
    }

    fn kick(&self, id: &str) {
        if let Some(e) = self.inner.peers.lock().unwrap().get(id) {
            e.kick.notify_one();
        }
    }

    fn push_addrs(&self, ips: &[std::net::IpAddr]) {
        if !self.inner.cfg.advertise {
            return;
        }
        let port = self.port();
        let addrs: Vec<SeenAddr> = ips.iter().map(|ip| SeenAddr { ip: ip.to_string(), port, seen: 0 }).collect();
        for e in self.inner.peers.lock().unwrap().values() {
            e.peer.set_addrs(addrs.clone());
        }
    }

    // ---- pairing ----

    /// Starts showing a pairing code. It works once and expires after `ttl`.
    pub fn pair_offer(&self, ttl: Duration) -> String {
        let code = pairing::new_code();
        *self.inner.offer.lock().unwrap() = Some(Offer { code: code.clone(), until: Instant::now() + ttl });
        self.inner.discovery.pairing.store(true, Ordering::Relaxed);
        self.inner.discovery.announce();
        let inner = self.inner.clone();
        let c = code.clone();
        tokio::spawn(async move {
            tokio::time::sleep(ttl).await;
            let mut g = inner.offer.lock().unwrap();
            if g.as_ref().map(|o| o.code == c).unwrap_or(false) {
                *g = None;
                inner.discovery.pairing.store(false, Ordering::Relaxed);
            }
        });
        code
    }

    pub fn pair_cancel(&self) {
        *self.inner.offer.lock().unwrap() = None;
        self.inner.discovery.pairing.store(false, Ordering::Relaxed);
    }

    /// The code on show and the seconds it has left.
    pub fn pair_state(&self) -> Option<(String, u64)> {
        let g = self.inner.offer.lock().unwrap();
        g.as_ref().filter(|o| o.until > Instant::now()).map(|o| (o.code.clone(), o.until.duration_since(Instant::now()).as_secs()))
    }

    fn take_offer(&self) -> Option<String> {
        let mut g = self.inner.offer.lock().unwrap();
        let o = g.take()?;
        self.inner.discovery.pairing.store(false, Ordering::Relaxed);
        (o.until > Instant::now()).then_some(o.code)
    }

    fn my_info(&self) -> PairInfo {
        PairInfo { name: self.inner.cfg.name.clone(), kind: self.inner.cfg.kind, port: self.port(), relays: self.inner.cfg.relays.clone() }
    }

    /// Pairs with the device at `hostport` that is showing `code`.
    /// `hostport` may list several addresses for the same device, separated by commas;
    /// they are tried in order and the first that connects is used. Only connecting is
    /// retried: the code is spent on the first address that answers.
    pub async fn pair_with(&self, hostport: &str, code: &str) -> Result<PeerRecord> {
        let typed = hostport.split(',').map(str::trim).find(|h| !h.is_empty()).unwrap_or("").to_string();
        let mut found = None;
        let mut why: Vec<String> = Vec::new();
        for host in hostport.split(',').map(str::trim).filter(|h| !h.is_empty()) {
            let addrs = net::resolve(host, crate::DEFAULT_PORT).await;
            if addrs.is_empty() {
                why.push(format!("{host}: no such name"));
            }
            for addr in addrs.into_iter().take(3) {
                match net::connect(addr, Duration::from_secs(4)).await {
                    Ok(s) => {
                        found = Some((addr, s));
                        break;
                    }
                    Err(e) => why.push(format!("{addr}: {}", connect_error(&e))),
                }
            }
            if found.is_some() {
                break;
            }
        }
        let Some((addr, stream)) = found else { bail!("could not connect ({})", why.join("; ")) };
        let hostport = typed.as_str();
        let fut = async {
            let mut est = wire::handshake(Box::new(stream), &self.inner.identity.private, true).await?;
            let hello = self.hello(rand::random(), Rung::Lan, true);
            est.writer.send(&wire::json_frame(kind::HELLO, &hello)).await?;
            let info = pairing::join(&mut est.writer, &mut est.reader, &est.handshake_hash, code, self.my_info()).await?;
            est.writer.shutdown().await;
            anyhow::Ok((est.remote_static, info))
        };
        let (key, info) = tokio::time::timeout(Duration::from_secs(20), fut).await.map_err(|_| anyhow!("the other device did not answer"))??;
        let rec = PeerRecord {
            id: crate::identity::device_id(&key),
            name: info.name,
            kind: info.kind,
            key: hex::encode(key),
            addrs: vec![SeenAddr { ip: addr.ip().to_string(), port: info.port, seen: now_secs() }],
            manual: if hostport.parse::<SocketAddr>().is_err() && hostport.parse::<std::net::IpAddr>().is_err() { vec![hostport.to_string()] } else { Vec::new() },
            relays: info.relays,
            paired_at: now_secs(),
            allow: Default::default(),
            send: Default::default(),
        };
        self.adopt(rec.clone());
        Ok(rec)
    }

    fn adopt(&self, rec: PeerRecord) {
        self.forget(&rec.id, false);
        self.inner.store.put(rec.clone());
        self.start_peer(&rec);
        self.push_addrs(&net::local_addrs());
        let _ = self.inner.events.try_send(Event::Paired(rec));
    }

    /// Removes a pairing and tells the other device.
    pub fn unpair(&self, id: &str) {
        self.forget(id, true);
    }

    fn forget(&self, id: &str, tell: bool) {
        let entry = self.inner.peers.lock().unwrap().remove(id);
        if let Some(e) = entry {
            e.peer.close(tell.then(|| "unpaired".to_string()));
            for t in e.tasks {
                t.abort();
            }
        }
        if self.inner.store.remove(id) {
            let _ = self.inner.events.try_send(Event::Unpaired(id.to_string()));
        }
    }

    // ---- links ----

    fn hello(&self, link: u64, rung: Rung, pairing: bool) -> Hello {
        Hello { v: crate::PROTOCOL, id: self.id(), name: self.inner.cfg.name.clone(), kind: self.inner.cfg.kind, link, rung: rung as u8, port: self.port(), pairing }
    }

    fn start_peer(&self, rec: &PeerRecord) {
        let mode = *self.inner.mode.lock().unwrap();
        let peer = session::spawn(rec.id.clone(), self.inner.store.clone(), self.inner.sess_tx.clone(), mode);
        let kick = Arc::new(Notify::new());
        let mut tasks = vec![tokio::spawn(self.clone().dialer(rec.id.clone(), peer.clone(), kick.clone()))];
        // A desktop keeps a place in the relay room so a roaming phone finds it at once.
        if self.inner.cfg.kind == Kind::Desktop {
            for spec in &self.inner.cfg.relays {
                tasks.push(tokio::spawn(self.clone().relay_waiter(rec.id.clone(), peer.clone(), spec.clone())));
            }
        }
        self.inner.peers.lock().unwrap().insert(rec.id.clone(), Entry { peer, kick, tasks });
    }

    /// The responder's side of a new link.
    async fn accept(&self, stream: BoxStream, from: String, via_relay: bool) -> Result<()> {
        let mut est = wire::handshake(stream, &self.inner.identity.private, false).await?;
        let first = est.reader.read().await?;
        if first.first() != Some(&kind::HELLO) {
            bail!("expected hello");
        }
        let hello: Hello = wire::parse_json(&first)?;
        if hello.pairing {
            return self.accept_pairing(est, from).await;
        }
        let Some(rec) = self.inner.store.by_key(&est.remote_static) else {
            let _ = est.writer.send(&pairing::bye("unpaired")).await;
            bail!("unknown device {}", hello.id);
        };
        let Some(peer) = self.peer(&rec.id) else { bail!("no session for {}", rec.id) };
        let rung = if via_relay { Rung::Relay } else { Rung::from_u8(hello.rung) };
        est.writer.send(&wire::json_frame(kind::HELLO, &self.hello(hello.link, rung, false))).await?;
        if rec.name != hello.name && !hello.name.is_empty() {
            self.inner.store.update(&rec.id, |r| r.name = hello.name.clone());
        }
        peer.add_link(NewLink { id: hello.link, rung, label: from, dialed: false, writer: est.writer, reader: est.reader });
        Ok(())
    }

    async fn accept_pairing(&self, mut est: Established, from: String) -> Result<()> {
        // One attempt per code: take it before looking at what the other side sends.
        let Some(code) = self.take_offer() else {
            let _ = est.writer.send(&pairing::bye("not accepting pairing right now")).await;
            tracing::info!("pairing attempt from {from} refused: no code is on show");
            bail!("pairing attempt from {from} with no code on show");
        };
        tracing::info!("pairing attempt from {from}");
        match pairing::host(&mut est.writer, &mut est.reader, &est.handshake_hash, &code, self.my_info()).await {
            Ok(info) => {
                let ip = from.parse::<SocketAddr>().map(|a| a.ip().to_string()).unwrap_or_default();
                let rec = PeerRecord {
                    id: crate::identity::device_id(&est.remote_static),
                    name: info.name,
                    kind: info.kind,
                    key: hex::encode(est.remote_static),
                    addrs: if ip.is_empty() { Vec::new() } else { vec![SeenAddr { ip, port: info.port, seen: now_secs() }] },
                    manual: Vec::new(),
                    relays: info.relays,
                    paired_at: now_secs(),
                    allow: Default::default(),
            send: Default::default(),
                };
                self.adopt(rec);
                Ok(())
            }
            Err(e) => {
                let _ = self.inner.events.try_send(Event::PairFailed(format!("{e:#}")));
                Err(e)
            }
        }
    }

    /// The dialer's side of a new link. `Ok(None)` means a relay matched us as the
    /// answering side and the link was taken in that way.
    async fn dial(&self, rec: &PeerRecord, cand: &Candidate, relay_wait: Option<Duration>) -> Result<Option<NewLink>> {
        let key = rec.public().ok_or_else(|| anyhow!("bad stored key"))?;
        let stream: BoxStream = match &cand.target {
            Target::Addr(a) => Box::new(net::connect(*a, Duration::from_secs(4)).await?),
            Target::Host(h) => {
                let addrs = net::resolve(h, crate::DEFAULT_PORT).await;
                let a = *addrs.first().ok_or_else(|| anyhow!("{h} did not resolve"))?;
                Box::new(net::connect(a, Duration::from_secs(4)).await?)
            }
            Target::Relay(spec) => {
                let room = crate::relay::room(&self.inner.identity.public, &key);
                let (s, initiator) = crate::relay::join(spec, &room, relay_wait).await?;
                if !initiator {
                    tokio::time::timeout(Duration::from_secs(15), self.accept(Box::new(s), cand.label(), true)).await.map_err(|_| anyhow!("handshake timed out"))??;
                    return Ok(None);
                }
                Box::new(s)
            }
        };
        let fut = async {
            let mut est = wire::handshake(stream, &self.inner.identity.private, true).await?;
            if est.remote_static != key {
                bail!("the device at {} is not {}", cand.label(), rec.name);
            }
            let link: u64 = rand::random();
            est.writer.send(&wire::json_frame(kind::HELLO, &self.hello(link, cand.rung, false))).await?;
            let reply = est.reader.read().await?;
            match reply.first() {
                Some(&kind::HELLO) => {}
                Some(&kind::BYE) => {
                    let why = String::from_utf8_lossy(&reply[1..]).to_string();
                    if why == "unpaired" {
                        self.forget(&rec.id, false);
                    }
                    bail!("refused: {why}");
                }
                _ => bail!("unexpected reply"),
            }
            Ok(NewLink { id: link, rung: cand.rung, label: cand.label(), dialed: true, writer: est.writer, reader: est.reader })
        };
        match tokio::time::timeout(Duration::from_secs(10), fut).await {
            Ok(r) => r.map(Some),
            Err(_) => bail!("handshake timed out"),
        }
    }

    /// Keeps one peer connected: races the whole ladder when down, re-probes better
    /// rungs when up.
    async fn dialer(self, id: String, peer: Peer, kick: Arc<Notify>) {
        let mut failures = 0u32;
        let mut status = peer.watch();
        // Let incoming links and the first address scan settle.
        tokio::time::sleep(Duration::from_millis(150)).await;
        loop {
            let Some(rec) = self.inner.store.get(&id) else { return };
            let st = peer.status();
            let idle = *self.inner.mode.lock().unwrap() == Mode::Idle;
            let desktop = self.inner.cfg.kind == Kind::Desktop;
            let all = ladder::candidates(&rec, self.inner.discovery.lookup(&id), self.inner.cfg.kind == Kind::Phone, if desktop { &[] } else { &self.inner.cfg.relays });
            let want: Vec<Candidate> = all
                .into_iter()
                // The desktop's relay presence is the standing waiter, not a dial.
                .filter(|c| !(desktop && c.rung == Rung::Relay))
                .filter(|c| match st.rung {
                    Some(best) if st.up => c.rung < best,
                    _ => true,
                })
                .collect();

            let mut connected = false;
            if !want.is_empty() {
                if !st.up {
                    self.inner.discovery.periodic.store(true, Ordering::Relaxed);
                    self.inner.discovery.announce();
                }
                connected = self.race(&rec, &peer, want, st.up).await;
            }
            if connected || peer.is_up() {
                failures = 0;
                if !self.inner.cfg.beacon_always && self.all_up() {
                    self.inner.discovery.periodic.store(false, Ordering::Relaxed);
                }
            } else {
                failures += 1;
            }

            let wait = if peer.is_up() {
                // Up: look for a better rung now and then.
                if peer.status().rung == Some(Rung::Usb) || (peer.status().rung == Some(Rung::Lan)) {
                    Duration::from_secs(if idle { 600 } else { 120 })
                } else {
                    Duration::from_secs(if idle { 300 } else { 30 })
                }
            } else {
                let secs = [1u64, 2, 4, 8, 15, 30][failures.saturating_sub(1).min(5) as usize];
                let secs = if idle { secs.max(30) * 2 } else { secs };
                Duration::from_millis(secs * 1000 + rand::random::<u64>() % 500)
            };
            let was_up = peer.is_up();
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = kick.notified() => { failures = 0; }
                _ = async {
                    // Wake as soon as the session goes down.
                    loop {
                        if status.changed().await.is_err() { std::future::pending::<()>().await }
                        if status.borrow().up != was_up { break }
                    }
                } => { if was_up { failures = 0 } }
            }
        }
    }

    fn all_up(&self) -> bool {
        self.inner.peers.lock().unwrap().values().all(|e| e.peer.is_up())
    }

    /// Tries every candidate, better rungs first with a short head start. Returns
    /// whether any link was made.
    async fn race(&self, rec: &PeerRecord, peer: &Peer, cands: Vec<Candidate>, probing: bool) -> bool {
        let mut rungs: Vec<Rung> = cands.iter().map(|c| c.rung).collect();
        rungs.dedup();
        let mut set = tokio::task::JoinSet::new();
        for c in cands.into_iter().take(16) {
            let step = rungs.iter().position(|r| *r == c.rung).unwrap_or(0) as u64;
            let node = self.clone();
            let rec = rec.clone();
            let peer = peer.clone();
            set.spawn(async move {
                tokio::time::sleep(Duration::from_millis(step * 250)).await;
                // If a better rung already won the race, do not bother with this one.
                if let Some(best) = peer.status().rung {
                    if best <= c.rung {
                        return false;
                    }
                }
                match node.dial(&rec, &c, Some(Duration::from_secs(8))).await {
                    Ok(link) => {
                        if let Some(link) = link {
                            peer.add_link(link);
                        }
                        true
                    }
                    Err(e) => {
                        if !probing {
                            tracing::debug!("{}: {} via {}: {e:#}", rec.name, c.label(), c.rung.label());
                        }
                        false
                    }
                }
            });
        }
        let mut any = false;
        while let Some(r) = set.join_next().await {
            any |= r.unwrap_or(false);
        }
        any
    }

    /// Desktop only: wait in the relay room for this peer, forever.
    async fn relay_waiter(self, id: String, peer: Peer, spec: String) {
        let mut backoff = 2u64;
        loop {
            // Already talking through a relay: nothing to wait for.
            if peer.status().rungs.contains(&Rung::Relay) {
                tokio::time::sleep(Duration::from_secs(10)).await;
                continue;
            }
            let Some(rec) = self.inner.store.get(&id) else { return };
            let Some(key) = rec.public() else { return };
            let room = crate::relay::room(&self.inner.identity.public, &key);
            match crate::relay::join(&spec, &room, None).await {
                Ok((stream, initiator)) => {
                    backoff = 2;
                    let r = if initiator {
                        // Rare: the phone was waiting first. Dial through the matched stream.
                        self.finish_relay_dial(&rec, &peer, Box::new(stream), &spec).await
                    } else {
                        tokio::time::timeout(Duration::from_secs(15), self.accept(Box::new(stream), format!("relay {}", crate::relay::split_token(&spec).0), true)).await.unwrap_or_else(|_| Err(anyhow!("timed out")))
                    };
                    if let Err(e) = r {
                        tracing::debug!("relay link with {}: {e:#}", rec.name);
                    }
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
                Err(e) => {
                    tracing::debug!("relay {}: {e:#}", crate::relay::split_token(&spec).0);
                    tokio::time::sleep(Duration::from_secs(backoff)).await;
                    backoff = (backoff * 2).min(60);
                }
            }
        }
    }

    async fn finish_relay_dial(&self, rec: &PeerRecord, peer: &Peer, stream: BoxStream, spec: &str) -> Result<()> {
        let key = rec.public().ok_or_else(|| anyhow!("bad stored key"))?;
        let fut = async {
            let mut est = wire::handshake(stream, &self.inner.identity.private, true).await?;
            if est.remote_static != key {
                bail!("relay peer is not {}", rec.name);
            }
            let link: u64 = rand::random();
            est.writer.send(&wire::json_frame(kind::HELLO, &self.hello(link, Rung::Relay, false))).await?;
            let reply = est.reader.read().await?;
            if reply.first() != Some(&kind::HELLO) {
                bail!("refused");
            }
            peer.add_link(NewLink { id: link, rung: Rung::Relay, label: format!("relay {}", crate::relay::split_token(spec).0), dialed: true, writer: est.writer, reader: est.reader });
            Ok(())
        };
        tokio::time::timeout(Duration::from_secs(15), fut).await.map_err(|_| anyhow!("timed out"))?
    }

    /// For tests and the USB rung: treat an already-connected stream as an incoming link.
    pub async fn accept_stream(&self, stream: BoxStream, label: &str) -> Result<()> {
        self.accept(stream, label.to_string(), false).await
    }
}

fn bind(port: u16) -> Result<TcpListener> {
    // One dual-stack socket where the system allows it, IPv4 otherwise.
    let v6 = (|| -> std::io::Result<std::net::TcpListener> {
        let s = socket2::Socket::new(socket2::Domain::IPV6, socket2::Type::STREAM, Some(socket2::Protocol::TCP))?;
        s.set_only_v6(false)?;
        s.set_reuse_address(true)?;
        s.set_nonblocking(true)?;
        s.bind(&SocketAddr::from((std::net::Ipv6Addr::UNSPECIFIED, port)).into())?;
        s.listen(128)?;
        Ok(s.into())
    })();
    let std_listener = match v6 {
        Ok(l) => l,
        Err(_) => {
            let s = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, Some(socket2::Protocol::TCP))?;
            s.set_reuse_address(true)?;
            s.set_nonblocking(true)?;
            s.bind(&SocketAddr::from((std::net::Ipv4Addr::UNSPECIFIED, port)).into())?;
            s.listen(128)?;
            s.into()
        }
    };
    Ok(TcpListener::from_std(std_listener)?)
}

/// A connect failure in words a person can act on.
fn connect_error(e: &anyhow::Error) -> String {
    if e.downcast_ref::<tokio::time::error::Elapsed>().is_some() {
        return "no answer".into();
    }
    match e.downcast_ref::<std::io::Error>() {
        Some(io) => match io.kind() {
            std::io::ErrorKind::ConnectionRefused => "refused".into(),
            std::io::ErrorKind::PermissionDenied => "blocked on this device".into(),
            _ => io.to_string(),
        },
        None => e.to_string(),
    }
}
