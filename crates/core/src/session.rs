//! The session with one paired device. It outlives every link.
//!
//! Reliable messages are cut into numbered fragments. The receiver acknowledges the
//! next number it expects; the sender keeps everything unacknowledged. When a link
//! dies and another comes up, each side says where it got to (`SYNC`/`RESUME`) and
//! the sender continues from there, so nothing is lost and nothing arrives twice.
//!
//! Several links can be up at once (say LAN and Tailscale). Both ends sort them the
//! same way, by `(rung, link id)`, send on the first, keep the second as a warm
//! standby and close the rest. Frames are accepted from any of them.

use crate::msg::{Class, Msg};
use crate::net::Rung;
use crate::store::{SeenAddr, Store};
use crate::wire::{kind, LinkReader, LinkWriter, MAX_PLAIN};
use bytes::{Bytes, BytesMut};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;

const FRAG: usize = MAX_PLAIN - 16;
const FLAG_FIRST: u8 = 1;
const FLAG_LAST: u8 = 2;
/// Largest message the receiver will reassemble.
const MAX_MSG: usize = 64 * 1024 * 1024;
/// Reliable messages waiting for a link: beyond this the oldest are dropped.
const MAX_PENDING_BYTES: usize = 96 * 1024 * 1024;
const MAX_PENDING: usize = 20_000;

const PING_EVERY: Duration = Duration::from_secs(5);
const STANDBY_PING_EVERY: Duration = Duration::from_secs(20);
const DEAD_ACTIVE: Duration = Duration::from_secs(6);
const DEAD_IDLE: Duration = Duration::from_secs(15);
const DEAD_AFTER_WAKE: Duration = Duration::from_secs(3);

/// Whether a device is in use or resting (phone screen off). When either side is
/// idle nobody pings on a timer, so a sleeping phone is not woken for nothing; a
/// dead link is then found the moment there is something to send.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Active,
    Idle,
}

pub struct NewLink {
    pub id: u64,
    pub rung: Rung,
    pub label: String,
    pub dialed: bool,
    pub writer: LinkWriter,
    pub reader: LinkReader,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    pub up: bool,
    pub rung: Option<Rung>,
    pub label: String,
    pub rtt_ms: Option<u32>,
    pub links: usize,
    /// Rungs of every live link, best first.
    pub rungs: Vec<Rung>,
    /// Reliable messages not yet acknowledged.
    pub queued: usize,
    pub peer_idle: bool,
}

pub enum SessionEvent {
    Up,
    Down,
    Link,
    Msg(Msg),
    /// The peer says it no longer has us paired.
    Unpaired,
}

struct Lane {
    tx: mpsc::Sender<Vec<u8>>,
    /// Held for a whole message so two senders' fragments do not interleave.
    lock: tokio::sync::Mutex<()>,
}

struct Lanes {
    ctl: mpsc::Sender<Vec<u8>>,
    data: mpsc::Sender<Vec<u8>>,
    media: Lane,
    bulk: Lane,
}

enum Cmd {
    Send(Bytes, Option<Instant>),
    Link(NewLink),
    Wake,
    Mode(Mode),
    Addrs(Vec<SeenAddr>),
    Close(Option<String>),
}

/// A cheap handle to the session; all sending goes through it.
#[derive(Clone)]
pub struct Peer {
    pub id: String,
    cmd: mpsc::UnboundedSender<Cmd>,
    lanes: Arc<Mutex<Option<Arc<Lanes>>>>,
    status: watch::Receiver<Status>,
    rpc: Arc<Mutex<HashMap<u64, oneshot::Sender<Msg>>>>,
    next_rpc: Arc<AtomicU64>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum SendError {
    /// No link right now (only for classes that do not wait).
    Down,
    /// The link is backed up; the message was dropped.
    Busy,
    TooLarge,
    Closed,
    Timeout,
}

impl std::fmt::Display for SendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            SendError::Down => "not connected",
            SendError::Busy => "link is busy",
            SendError::TooLarge => "message too large",
            SendError::Closed => "device is no longer paired",
            SendError::Timeout => "no answer in time",
        })
    }
}
impl std::error::Error for SendError {}

impl Peer {
    pub fn status(&self) -> Status {
        self.status.borrow().clone()
    }
    pub fn watch(&self) -> watch::Receiver<Status> {
        self.status.clone()
    }
    pub fn is_up(&self) -> bool {
        self.status.borrow().up
    }

    /// Sends without waiting. Reliable messages are queued; `Fast` and `Media` are
    /// dropped if there is no room; `Bulk` here is dropped if the lane is full (use
    /// [`send_bulk`](Self::send_bulk) to wait instead).
    pub fn send(&self, msg: &Msg, class: Class) -> Result<(), SendError> {
        match class {
            Class::Reliable { ttl } => {
                let raw = msg.encode();
                if raw.len() > MAX_MSG {
                    return Err(SendError::TooLarge);
                }
                self.cmd.send(Cmd::Send(raw, ttl.map(|t| Instant::now() + t))).map_err(|_| SendError::Closed)
            }
            Class::Fast => {
                let raw = msg.encode();
                if raw.len() > FRAG {
                    return Err(SendError::TooLarge);
                }
                let lanes = self.lanes.lock().unwrap().clone().ok_or(SendError::Down)?;
                let mut f = Vec::with_capacity(raw.len() + 1);
                f.push(kind::FAST);
                f.extend_from_slice(&raw);
                lanes.ctl.try_send(f).map_err(|_| SendError::Busy)
            }
            Class::Media | Class::Bulk => {
                let lanes = self.lanes.lock().unwrap().clone().ok_or(SendError::Down)?;
                let (lane, k) = if class == Class::Media { (&lanes.media, kind::MEDIA) } else { (&lanes.bulk, kind::BULK) };
                let raw = msg.encode();
                let frames = fragment(k, &raw);
                let Ok(_guard) = lane.lock.try_lock() else { return Err(SendError::Busy) };
                // All or nothing: half a video frame is no use to anyone.
                if lane.tx.capacity() < frames.len() {
                    return Err(SendError::Busy);
                }
                for f in frames {
                    lane.tx.try_send(f).map_err(|_| SendError::Busy)?;
                }
                Ok(())
            }
        }
    }

    /// Sends file data, waiting for room. Fails if the link drops meanwhile.
    pub async fn send_bulk(&self, msg: &Msg) -> Result<(), SendError> {
        let lanes = self.lanes.lock().unwrap().clone().ok_or(SendError::Down)?;
        let raw = msg.encode();
        let _guard = lanes.bulk.lock.lock().await;
        for f in fragment(kind::BULK, &raw) {
            lanes.bulk.tx.send(f).await.map_err(|_| SendError::Down)?;
        }
        Ok(())
    }

    /// Sends a request and waits for the reply that echoes its id. The request is
    /// reliable but expires with the timeout, so a late reconnect does not replay it.
    pub async fn request(&self, msg: Msg, timeout: Duration) -> Result<Msg, SendError> {
        let id = self.next_rpc.fetch_add(1, Ordering::Relaxed);
        let msg = msg.with("id", id);
        let (tx, rx) = oneshot::channel();
        self.rpc.lock().unwrap().insert(id, tx);
        let sent = self.send(&msg, Class::Reliable { ttl: Some(timeout) });
        let out = match sent {
            Err(e) => Err(e),
            Ok(()) => match tokio::time::timeout(timeout, rx).await {
                Ok(Ok(m)) => Ok(m),
                Ok(Err(_)) => Err(SendError::Closed),
                Err(_) => Err(SendError::Timeout),
            },
        };
        self.rpc.lock().unwrap().remove(&id);
        out
    }

    /// Like [`request`](Self::request) for requests that carry file data: sent on the
    /// bulk lane, not kept for replay (the caller retries).
    pub async fn request_bulk(&self, msg: Msg, timeout: Duration) -> Result<Msg, SendError> {
        let id = self.next_rpc.fetch_add(1, Ordering::Relaxed);
        let msg = msg.with("id", id);
        let (tx, rx) = oneshot::channel();
        self.rpc.lock().unwrap().insert(id, tx);
        let out = match self.send_bulk(&msg).await {
            Err(e) => Err(e),
            Ok(()) => match tokio::time::timeout(timeout, rx).await {
                Ok(Ok(m)) => Ok(m),
                Ok(Err(_)) => Err(SendError::Closed),
                Err(_) => Err(SendError::Timeout),
            },
        };
        self.rpc.lock().unwrap().remove(&id);
        out
    }

    pub(crate) fn add_link(&self, link: NewLink) {
        let _ = self.cmd.send(Cmd::Link(link));
    }
    /// Check every link now (the network changed, or the device just woke).
    pub fn wake(&self) {
        let _ = self.cmd.send(Cmd::Wake);
    }
    pub(crate) fn set_mode(&self, mode: Mode) {
        let _ = self.cmd.send(Cmd::Mode(mode));
    }
    pub(crate) fn set_addrs(&self, addrs: Vec<SeenAddr>) {
        let _ = self.cmd.send(Cmd::Addrs(addrs));
    }
    /// Ends the session. With a reason, the peer is told first.
    pub(crate) fn close(&self, bye: Option<String>) {
        let _ = self.cmd.send(Cmd::Close(bye));
    }
}

fn fragment(k: u8, raw: &[u8]) -> Vec<Vec<u8>> {
    let n = raw.len().div_ceil(FRAG).max(1);
    let mut out = Vec::with_capacity(n);
    for (i, chunk) in raw.chunks(FRAG).enumerate() {
        let mut flags = 0;
        if i == 0 {
            flags |= FLAG_FIRST;
        }
        if i == n - 1 {
            flags |= FLAG_LAST;
        }
        let mut f = Vec::with_capacity(chunk.len() + 2);
        f.push(k);
        f.push(flags);
        f.extend_from_slice(chunk);
        out.push(f);
    }
    if raw.is_empty() {
        out.push(vec![k, FLAG_FIRST | FLAG_LAST]);
    }
    out
}

struct Queued {
    raw: Bytes,
    deadline: Option<Instant>,
}

struct Frag {
    last: bool,
    data: Bytes,
}

struct Tx {
    epoch: u64,
    /// Sequence number of `sent[0]`: everything before it is acknowledged.
    base: u64,
    sent: VecDeque<Frag>,
    /// Messages with fragments in `sent`, with the sequence number just past their end.
    inflight: VecDeque<(u64, Queued)>,
    pending: VecDeque<Queued>,
    pending_bytes: usize,
}

impl Tx {
    fn next_seq(&self) -> u64 {
        self.base + self.sent.len() as u64
    }
    fn ack(&mut self, n: u64) {
        while self.base < n && !self.sent.is_empty() {
            self.sent.pop_front();
            self.base += 1;
        }
        while self.inflight.front().map(|(end, _)| *end <= self.base).unwrap_or(false) {
            self.inflight.pop_front();
        }
    }
    /// The peer has no memory of our stream: start a new one and resend whatever was
    /// not fully acknowledged.
    fn reset(&mut self) {
        self.epoch = rand::random();
        self.base = 0;
        self.sent.clear();
        while let Some((_, q)) = self.inflight.pop_back() {
            self.pending_bytes += q.raw.len();
            self.pending.push_front(q);
        }
    }
    fn backlog(&self) -> usize {
        self.inflight.len() + self.pending.len()
    }
}

struct Rx {
    epoch: Option<u64>,
    next: u64,
    asm: BytesMut,
}

struct Link {
    id: u64,
    rung: Rung,
    label: String,
    since: Instant,
    lanes: Arc<Lanes>,
    resumed: bool,
    cursor: u64,
    last_rx: Instant,
    last_ping: Instant,
    ping: Option<(u64, Instant)>,
    /// If nothing arrives by then, the link is dead.
    deadline: Option<Instant>,
    rtt: Option<Duration>,
    media_asm: Option<BytesMut>,
    bulk_asm: Option<BytesMut>,
    tasks: [JoinHandle<()>; 2],
}

impl Link {
    fn ctl(&self, frame: Vec<u8>) {
        let _ = self.lanes.ctl.try_send(frame);
    }
    fn key(&self) -> (Rung, u64) {
        (self.rung, self.id)
    }
}

enum FromLink {
    Frame(u64, Vec<u8>),
    Closed(u64, String),
}

struct Actor {
    id: String,
    store: Arc<Store>,
    events: mpsc::Sender<(String, SessionEvent)>,
    links: Vec<Link>,
    best: Option<u64>,
    tx: Tx,
    rx: Rx,
    mode: Mode,
    peer_idle: bool,
    up: bool,
    my_addrs: Vec<SeenAddr>,
    lanes: Arc<Mutex<Option<Arc<Lanes>>>>,
    status: watch::Sender<Status>,
    rpc: Arc<Mutex<HashMap<u64, oneshot::Sender<Msg>>>>,
    from_links_tx: mpsc::Sender<FromLink>,
    ack_due: Option<u64>,
    out: Vec<Msg>,
}

/// Starts the session task for one paired device.
pub fn spawn(id: String, store: Arc<Store>, events: mpsc::Sender<(String, SessionEvent)>, mode: Mode) -> Peer {
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (status_tx, status_rx) = watch::channel(Status::default());
    let lanes: Arc<Mutex<Option<Arc<Lanes>>>> = Arc::default();
    let rpc: Arc<Mutex<HashMap<u64, oneshot::Sender<Msg>>>> = Arc::default();
    let (fl_tx, fl_rx) = mpsc::channel(256);
    let actor = Actor {
        id: id.clone(),
        store,
        events,
        links: Vec::new(),
        best: None,
        tx: Tx { epoch: rand::random(), base: 0, sent: VecDeque::new(), inflight: VecDeque::new(), pending: VecDeque::new(), pending_bytes: 0 },
        rx: Rx { epoch: None, next: 0, asm: BytesMut::new() },
        mode,
        peer_idle: false,
        up: false,
        my_addrs: Vec::new(),
        lanes: lanes.clone(),
        status: status_tx,
        rpc: rpc.clone(),
        from_links_tx: fl_tx,
        ack_due: None,
        out: Vec::new(),
    };
    tokio::spawn(actor.run(cmd_rx, fl_rx));
    Peer { id, cmd: cmd_tx, lanes, status: status_rx, rpc, next_rpc: Arc::new(AtomicU64::new(1)) }
}

impl Actor {
    async fn run(mut self, mut cmds: mpsc::UnboundedReceiver<Cmd>, mut from_links: mpsc::Receiver<FromLink>) {
        let mut tick = tokio::time::interval(Duration::from_millis(500));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut wall = std::time::SystemTime::now();
        loop {
            // Room on the data lane is only interesting while something waits for it.
            let room = match self.best_link() {
                Some(l) if l.resumed && (l.cursor < self.tx.next_seq() || !self.tx.pending.is_empty()) => Some(l.lanes.data.clone()),
                _ => None,
            };
            tokio::select! {
                biased;
                c = cmds.recv() => {
                    let Some(c) = c else { break };
                    if self.on_cmd(c).await { break }
                }
                f = from_links.recv() => {
                    let Some(f) = f else { break };
                    self.on_link(f);
                    // Drain what is already here so one ACK covers the batch.
                    for _ in 0..64 {
                        match from_links.try_recv() { Ok(f) => self.on_link(f), Err(_) => break }
                    }
                }
                Ok(permit) = async { room.unwrap().reserve_owned().await }, if room.is_some() => {
                    drop(permit);
                }
                _ = tick.tick() => {
                    // The machine slept: every timer here stood still, the network did not.
                    let now = std::time::SystemTime::now();
                    let jumped = now.duration_since(wall).map(|d| d > Duration::from_secs(8)).unwrap_or(true);
                    wall = now;
                    if jumped { self.check_now() }
                    self.on_tick();
                }
            }
            self.pump();
            self.flush_ack();
            self.publish();
            if !self.out.is_empty() {
                for m in std::mem::take(&mut self.out) {
                    if self.events.send((self.id.clone(), SessionEvent::Msg(m))).await.is_err() {
                        return;
                    }
                }
            }
        }
        for l in self.links.drain(..) {
            for t in l.tasks {
                t.abort();
            }
        }
        *self.lanes.lock().unwrap() = None;
        self.status.send_modify(|s| *s = Status::default());
    }

    fn best_link(&self) -> Option<&Link> {
        let id = self.best?;
        self.links.iter().find(|l| l.id == id)
    }

    fn dead_after(&self) -> Duration {
        if self.mode == Mode::Idle || self.peer_idle {
            DEAD_IDLE
        } else {
            DEAD_ACTIVE
        }
    }

    async fn on_cmd(&mut self, c: Cmd) -> bool {
        match c {
            Cmd::Send(raw, deadline) => {
                self.tx.pending_bytes += raw.len();
                self.tx.pending.push_back(Queued { raw, deadline });
                while self.tx.pending.len() > MAX_PENDING || self.tx.pending_bytes > MAX_PENDING_BYTES {
                    if let Some(q) = self.tx.pending.pop_front() {
                        self.tx.pending_bytes -= q.raw.len();
                        tracing::warn!("{}: queue full, dropped the oldest undelivered message", self.id);
                    }
                }
            }
            Cmd::Link(nl) => self.add_link(nl),
            Cmd::Wake => self.check_now(),
            Cmd::Mode(m) => {
                if self.mode != m {
                    self.mode = m;
                    self.send_sys_mode();
                    if m == Mode::Active {
                        self.check_now();
                    }
                }
            }
            Cmd::Addrs(a) => {
                if self.my_addrs.iter().map(|x| (&x.ip, x.port)).ne(a.iter().map(|x| (&x.ip, x.port))) {
                    self.my_addrs = a;
                    if self.up {
                        self.send_sys_addrs();
                    }
                }
            }
            Cmd::Close(bye) => {
                if let Some(reason) = bye {
                    for l in &self.links {
                        l.ctl(crate::pairing::bye(&reason));
                    }
                    tokio::time::sleep(Duration::from_millis(300)).await;
                }
                return true;
            }
        }
        false
    }

    fn add_link(&mut self, nl: NewLink) {
        let (ctl_tx, ctl_rx) = mpsc::channel(256);
        let (data_tx, data_rx) = mpsc::channel(32);
        let (media_tx, media_rx) = mpsc::channel(24);
        let (bulk_tx, bulk_rx) = mpsc::channel(8);
        let lanes = Arc::new(Lanes {
            ctl: ctl_tx,
            data: data_tx,
            media: Lane { tx: media_tx, lock: tokio::sync::Mutex::new(()) },
            bulk: Lane { tx: bulk_tx, lock: tokio::sync::Mutex::new(()) },
        });
        let id = nl.id;
        let w = tokio::spawn(writer(id, nl.writer, [ctl_rx, data_rx, media_rx, bulk_rx], self.from_links_tx.clone()));
        let r = tokio::spawn(reader(id, nl.reader, self.from_links_tx.clone()));
        let now = Instant::now();
        // A second link with the same id would make both ends disagree about order.
        self.close_link(id, "replaced");
        let link = Link {
            id,
            rung: nl.rung,
            label: nl.label,
            since: now,
            lanes,
            resumed: false,
            cursor: 0,
            last_rx: now,
            last_ping: now,
            ping: None,
            deadline: Some(now + Duration::from_secs(10)),
            rtt: None,
            media_asm: None,
            bulk_asm: None,
            tasks: [w, r],
        };
        let mut f = vec![kind::SYNC];
        f.extend_from_slice(&self.tx.epoch.to_be_bytes());
        link.ctl(f);
        tracing::debug!("{}: link {:x} up via {} ({})", self.id, id, link.rung.label(), link.label);
        self.links.push(link);
    }

    fn close_link(&mut self, id: u64, why: &str) {
        let Some(i) = self.links.iter().position(|l| l.id == id) else { return };
        let l = self.links.remove(i);
        tracing::debug!("{}: link {:x} ({}) closed: {}", self.id, id, l.rung.label(), why);
        for t in l.tasks {
            t.abort();
        }
        self.choose_best();
    }

    /// Picks the link to send on. Both ends compute the same answer.
    fn choose_best(&mut self) {
        let new = self.links.iter().filter(|l| l.resumed).min_by_key(|l| l.key()).map(|l| l.id);
        if new != self.best {
            self.best = new;
            let base = self.tx.base;
            let lanes = match self.links.iter_mut().find(|l| Some(l.id) == new) {
                Some(l) => {
                    // Start again from the oldest unacknowledged fragment, so what this
                    // link carries is one unbroken run.
                    l.cursor = base;
                    Some(l.lanes.clone())
                }
                None => None,
            };
            *self.lanes.lock().unwrap() = lanes;
            let was_up = self.up;
            self.up = new.is_some();
            let ev = match (was_up, self.up) {
                (false, true) => SessionEvent::Up,
                (true, false) => SessionEvent::Down,
                _ => SessionEvent::Link,
            };
            if self.up && !was_up {
                self.send_sys_mode();
                self.send_sys_addrs();
            }
            if !self.up {
                // Whatever the peer was waiting on from us is gone with the link.
                self.rpc.lock().unwrap().retain(|_, tx| !tx.is_closed());
            }
            let _ = self.events.try_send((self.id.clone(), ev));
        }
    }

    fn queue_sys(&mut self, m: Msg) {
        let raw = m.encode();
        self.tx.pending_bytes += raw.len();
        self.tx.pending.push_back(Queued { raw, deadline: Some(Instant::now() + Duration::from_secs(30)) });
    }
    fn send_sys_mode(&mut self) {
        if self.up {
            self.queue_sys(Msg::new("sys.mode").with("idle", self.mode == Mode::Idle));
        }
    }
    fn send_sys_addrs(&mut self) {
        if !self.my_addrs.is_empty() {
            let v = serde_json::to_value(&self.my_addrs).unwrap_or_default();
            self.queue_sys(Msg::new("sys.addrs").with("addrs", v));
        }
    }

    /// Ask every link to prove it is alive, soon.
    fn check_now(&mut self) {
        let now = Instant::now();
        for l in &mut self.links {
            let nonce: u64 = rand::random();
            let mut f = vec![kind::PING];
            f.extend_from_slice(&nonce.to_be_bytes());
            l.ctl(f);
            l.ping = Some((nonce, now));
            l.last_ping = now;
            let d = now + DEAD_AFTER_WAKE;
            l.deadline = Some(l.deadline.map_or(d, |x| x.min(d)));
        }
    }

    fn on_tick(&mut self) {
        let now = Instant::now();
        let dead_after = self.dead_after();
        let quiet = self.mode == Mode::Idle || self.peer_idle;
        let best = self.best;
        let mut dead = Vec::new();
        for l in &mut self.links {
            if l.deadline.map(|d| now >= d).unwrap_or(false) {
                dead.push((l.id, if l.resumed { "stopped answering" } else { "never finished starting" }));
                continue;
            }
            if quiet || !l.resumed {
                continue;
            }
            let every = if Some(l.id) == best { PING_EVERY } else { STANDBY_PING_EVERY };
            if l.ping.is_none() && now.duration_since(l.last_rx.max(l.last_ping)) >= every {
                let nonce: u64 = rand::random();
                let mut f = vec![kind::PING];
                f.extend_from_slice(&nonce.to_be_bytes());
                l.ctl(f);
                l.ping = Some((nonce, now));
                l.last_ping = now;
                if l.deadline.is_none() {
                    l.deadline = Some(now + dead_after);
                }
            }
        }
        for (id, why) in dead {
            self.close_link(id, why);
        }

        // Keep the best link and one standby; both ends agree which those are.
        if self.links.iter().filter(|l| l.resumed).count() > 2 {
            let mut order: Vec<(Rung, u64, Instant)> = self.links.iter().filter(|l| l.resumed).map(|l| (l.rung, l.id, l.since)).collect();
            order.sort();
            for (_, id, since) in order.into_iter().skip(2) {
                if now.duration_since(since) > Duration::from_secs(4) {
                    self.close_link(id, "surplus");
                }
            }
        }

        // Messages that waited too long to be worth sending.
        if self.tx.pending.iter().any(|q| q.deadline.map(|d| now >= d).unwrap_or(false)) {
            let mut freed = 0;
            self.tx.pending.retain(|q| {
                let keep = q.deadline.map(|d| now < d).unwrap_or(true);
                if !keep {
                    freed += q.raw.len();
                }
                keep
            });
            self.tx.pending_bytes -= freed;
        }
    }

    fn on_link(&mut self, f: FromLink) {
        match f {
            FromLink::Closed(id, why) => self.close_link(id, &why),
            FromLink::Frame(id, frame) => {
                if let Err(why) = self.on_frame(id, frame) {
                    self.close_link(id, why);
                }
            }
        }
    }

    fn on_frame(&mut self, id: u64, frame: Vec<u8>) -> Result<(), &'static str> {
        let now = Instant::now();
        let dead_after = self.dead_after();
        let tx_base = self.tx.base;
        let Some(li) = self.links.iter().position(|l| l.id == id) else { return Ok(()) };
        let Some((&k, body)) = frame.split_first() else { return Err("empty frame") };
        {
            let l = &mut self.links[li];
            l.last_rx = now;
            // Anything arriving proves the link is alive; if we still wait on an
            // acknowledgement, give it a fresh allowance.
            l.deadline = if l.resumed && (l.cursor > tx_base || l.ping.is_some()) { Some(now + dead_after) } else if l.resumed { None } else { l.deadline };
        }
        match k {
            kind::SYNC => {
                let epoch = be64(body).ok_or("bad sync")?;
                if self.rx.epoch != Some(epoch) {
                    self.rx.epoch = Some(epoch);
                    self.rx.next = 0;
                    self.rx.asm.clear();
                }
                let mut f = vec![kind::RESUME];
                f.extend_from_slice(&epoch.to_be_bytes());
                f.extend_from_slice(&self.rx.next.to_be_bytes());
                self.links[li].ctl(f);
            }
            kind::RESUME => {
                let epoch = be64(body).ok_or("bad resume")?;
                let next = be64(body.get(8..).unwrap_or(&[])).ok_or("bad resume")?;
                if epoch != self.tx.epoch {
                    return Ok(()); // answers a stream we have since restarted
                }
                if next < self.tx.base || next > self.tx.next_seq() {
                    // The peer forgot our stream (it restarted). Begin a new one.
                    self.tx.reset();
                    let mut f = vec![kind::SYNC];
                    f.extend_from_slice(&self.tx.epoch.to_be_bytes());
                    for l in &mut self.links {
                        l.resumed = false;
                        l.cursor = 0;
                        l.deadline = Some(now + Duration::from_secs(10));
                        l.ctl(f.clone());
                    }
                    self.choose_best();
                    return Ok(());
                }
                self.tx.ack(next);
                let l = &mut self.links[li];
                l.resumed = true;
                l.cursor = next;
                l.deadline = None;
                self.choose_best();
            }
            kind::DATA => {
                let seq = be64(body).ok_or("bad data")?;
                let flags = *body.get(8).ok_or("bad data")?;
                let data = &body[9..];
                if self.rx.epoch.is_none() {
                    return Err("data before sync");
                }
                if seq > self.rx.next {
                    return Err("gap in sequence");
                }
                if seq == self.rx.next {
                    if self.rx.asm.len() + data.len() > MAX_MSG {
                        return Err("message too large");
                    }
                    self.rx.asm.extend_from_slice(data);
                    self.rx.next += 1;
                    if flags & FLAG_LAST != 0 {
                        let raw = self.rx.asm.split().freeze();
                        if let Some(m) = Msg::decode(raw) {
                            self.deliver(m);
                        }
                    }
                }
                self.ack_due = Some(id);
            }
            kind::ACK => {
                let n = be64(body).ok_or("bad ack")?;
                if n <= self.tx.next_seq() {
                    self.tx.ack(n);
                    let base = self.tx.base;
                    let l = &mut self.links[li];
                    if l.cursor <= base && l.ping.is_none() {
                        l.deadline = None;
                    }
                }
            }
            kind::PING => {
                let mut f = vec![kind::PONG];
                f.extend_from_slice(body.get(..8).ok_or("bad ping")?);
                self.links[li].ctl(f);
            }
            kind::PONG => {
                let nonce = be64(body).ok_or("bad pong")?;
                let base = self.tx.base;
                let l = &mut self.links[li];
                if let Some((n, at)) = l.ping {
                    if n == nonce {
                        l.rtt = Some(now.duration_since(at));
                        l.ping = None;
                        if l.cursor <= base && l.resumed {
                            l.deadline = None;
                        }
                    }
                }
            }
            kind::FAST => {
                if let Some(m) = Msg::decode(Bytes::copy_from_slice(body)) {
                    self.deliver(m);
                }
            }
            kind::MEDIA | kind::BULK => {
                let flags = *body.first().ok_or("bad fragment")?;
                let data = &body[1..];
                let l = &mut self.links[li];
                let slot = if k == kind::MEDIA { &mut l.media_asm } else { &mut l.bulk_asm };
                if flags & FLAG_FIRST != 0 {
                    *slot = Some(BytesMut::with_capacity(data.len()));
                }
                // A fragment without its beginning belongs to a message cut off by a
                // link change; skip until the next beginning.
                if let Some(buf) = slot {
                    if buf.len() + data.len() > MAX_MSG {
                        *slot = None;
                        return Err("message too large");
                    }
                    buf.extend_from_slice(data);
                    if flags & FLAG_LAST != 0 {
                        let raw = slot.take().unwrap().freeze();
                        if let Some(m) = Msg::decode(raw) {
                            self.deliver(m);
                        }
                    }
                }
            }
            kind::BYE => {
                let reason = String::from_utf8_lossy(body).to_string();
                if reason == "unpaired" {
                    let _ = self.events.try_send((self.id.clone(), SessionEvent::Unpaired));
                }
                return Err("peer said goodbye");
            }
            _ => {} // a newer peer's frame kind: ignore
        }
        Ok(())
    }

    fn deliver(&mut self, m: Msg) {
        match m.t() {
            "sys.mode" => {
                self.peer_idle = m.bool("idle").unwrap_or(false);
                return;
            }
            "sys.addrs" => {
                if let Some(list) = m.head.get("addrs").and_then(|v| serde_json::from_value::<Vec<SeenAddr>>(v.clone()).ok()) {
                    let now = crate::store::now_secs();
                    self.store.update(&self.id, |rec| {
                        let mut fresh: Vec<SeenAddr> = list.into_iter().take(16).map(|mut a| { a.seen = now; a }).collect();
                        // Keep a few older ones: yesterday's address is often tomorrow's.
                        for old in rec.addrs.drain(..) {
                            if fresh.len() < 24 && !fresh.iter().any(|a| a.ip == old.ip && a.port == old.port) {
                                fresh.push(old);
                            }
                        }
                        rec.addrs = fresh;
                    });
                }
                return;
            }
            _ => {}
        }
        if let Some(re) = m.u64("re") {
            if let Some(tx) = self.rpc.lock().unwrap().remove(&re) {
                let _ = tx.send(m);
                return;
            }
        }
        self.out.push(m);
    }

    /// Moves reliable fragments onto the best link's data lane, as many as fit.
    fn pump(&mut self) {
        let Some(best) = self.best else { return };
        let Some(li) = self.links.iter().position(|l| l.id == best) else { return };
        let now = Instant::now();
        let dead_after = self.dead_after();
        loop {
            let l = &mut self.links[li];
            if l.cursor < self.tx.base {
                l.cursor = self.tx.base;
            }
            if l.cursor == self.tx.next_seq() {
                // Number the next waiting message.
                let q = loop {
                    match self.tx.pending.pop_front() {
                        None => break None,
                        Some(q) => {
                            self.tx.pending_bytes -= q.raw.len();
                            if q.deadline.map(|d| now >= d).unwrap_or(false) {
                                continue;
                            }
                            break Some(q);
                        }
                    }
                };
                let Some(q) = q else { break };
                let n = q.raw.len().div_ceil(FRAG).max(1);
                for i in 0..n {
                    let start = i * FRAG;
                    let end = (start + FRAG).min(q.raw.len());
                    self.tx.sent.push_back(Frag { last: i == n - 1, data: q.raw.slice(start..end) });
                }
                let end = self.tx.next_seq();
                self.tx.inflight.push_back((end, q));
            }
            let frag = &self.tx.sent[(l.cursor - self.tx.base) as usize];
            let mut f = Vec::with_capacity(frag.data.len() + 10);
            f.push(kind::DATA);
            f.extend_from_slice(&l.cursor.to_be_bytes());
            f.push(if frag.last { FLAG_LAST } else { 0 });
            f.extend_from_slice(&frag.data);
            if l.lanes.data.try_send(f).is_err() {
                break;
            }
            l.cursor += 1;
            if l.deadline.is_none() {
                l.deadline = Some(now + dead_after);
            }
        }
    }

    fn flush_ack(&mut self) {
        let Some(id) = self.ack_due.take() else { return };
        let mut f = vec![kind::ACK];
        f.extend_from_slice(&self.rx.next.to_be_bytes());
        match self.links.iter().find(|l| l.id == id).or_else(|| self.best_link()) {
            Some(l) => l.ctl(f),
            None => {}
        }
    }

    fn publish(&mut self) {
        let mut rungs: Vec<(Rung, u64)> = self.links.iter().filter(|l| l.resumed).map(|l| l.key()).collect();
        rungs.sort();
        let best = self.best_link();
        let s = Status {
            up: self.up,
            rung: best.map(|l| l.rung),
            label: best.map(|l| l.label.clone()).unwrap_or_default(),
            rtt_ms: best.and_then(|l| l.rtt).map(|d| d.as_millis() as u32),
            links: rungs.len(),
            rungs: rungs.into_iter().map(|(r, _)| r).collect(),
            queued: self.tx.backlog(),
            peer_idle: self.peer_idle,
        };
        self.status.send_if_modified(|cur| {
            if *cur != s {
                *cur = s;
                true
            } else {
                false
            }
        });
    }
}

fn be64(b: &[u8]) -> Option<u64> {
    Some(u64::from_be_bytes(b.get(..8)?.try_into().ok()?))
}

/// Writes frames from four lanes in strict priority: control, reliable data, media,
/// bulk. A file transfer therefore never delays a key press by more than one frame.
async fn writer(id: u64, mut w: LinkWriter, mut lanes: [mpsc::Receiver<Vec<u8>>; 4], closed: mpsc::Sender<FromLink>) {
    let why = loop {
        let [a, b, c, d] = &mut lanes;
        let frame = tokio::select! {
            biased;
            f = a.recv() => f,
            f = b.recv() => f,
            f = c.recv() => f,
            f = d.recv() => f,
        };
        let Some(frame) = frame else { break "closed".to_string() };
        if let Err(e) = w.write(&frame).await {
            break e.to_string();
        }
        // Keep going while frames are ready; flush once the lanes are empty.
        let mut err = None;
        'more: loop {
            for lane in lanes.iter_mut() {
                if let Ok(f) = lane.try_recv() {
                    if let Err(e) = w.write(&f).await {
                        err = Some(e.to_string());
                        break 'more;
                    }
                    continue 'more;
                }
            }
            break;
        }
        if let Some(e) = err {
            break e;
        }
        if let Err(e) = w.flush().await {
            break e.to_string();
        }
    };
    w.shutdown().await;
    let _ = closed.send(FromLink::Closed(id, why)).await;
}

async fn reader(id: u64, mut r: LinkReader, to: mpsc::Sender<FromLink>) {
    loop {
        match r.read().await {
            Ok(f) => {
                if to.send(FromLink::Frame(id, f)).await.is_err() {
                    return;
                }
            }
            Err(e) => {
                let _ = to.send(FromLink::Closed(id, e.to_string())).await;
                return;
            }
        }
    }
}
