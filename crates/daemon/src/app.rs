//! The daemon's centre: what to do with each message from a phone, and what to tell
//! the phones when something happens here.

use crate::capture::{self, Capture};
use crate::clip::Clipboard;
use crate::config::{self, Config};
use crate::inject::{Injector, Input};
use crate::notify::{Notifier, Reaction, Toast};
use bytes::Bytes;
use dragline_core::fs::FsServer;
use dragline_core::node::{Event, Node};
use dragline_core::session::Peer;
use dragline_core::{Class, Msg};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tokio::sync::{broadcast, mpsc};

/// Something the web UI should hear about.
#[derive(Clone)]
pub enum UiEvent {
    Json(Arc<str>),
    /// One frame of a phone's screen: `[flags][ts u64][data]`.
    Video(Bytes),
}

/// What we know about a phone right now. Rebuilt from the phone after a restart.
#[derive(Default, Clone)]
pub struct Phone {
    pub info: Value,
    pub battery: Option<i64>,
    pub charging: bool,
    pub call: Value,
    /// Its notifications, by key, in arrival order.
    pub notifs: Vec<Value>,
}

pub struct App {
    pub node: Node,
    pub cfg: RwLock<Config>,
    pub cfg_path: PathBuf,
    pub token: String,
    pub ui: broadcast::Sender<UiEvent>,
    pub phones: Mutex<HashMap<String, Phone>>,
    clip: Mutex<Option<Clipboard>>,
    inject: Mutex<Option<Injector>>,
    inject_error: Mutex<Option<String>>,
    casts: Mutex<HashMap<String, Arc<Capture>>>,
    notifier: Option<Notifier>,
    /// The phone's last answers to slow, repeatable questions (conversation list,
    /// contacts, call log, a conversation's latest page), by peer and request. Kept in
    /// memory only: nothing of the phone's is written to this computer's disk.
    pub answers: Mutex<HashMap<(String, String), Value>>,
    /// The notification a click asked to see, for a window that is still opening.
    pub focus: Mutex<Option<(String, String, std::time::Instant)>>,
    /// Notifications just opened by a click: the notification daemon closes them
    /// next, and that must not count as dismissing them on the phone.
    opened: Mutex<HashMap<String, std::time::Instant>>,
    /// How many Dragline windows are on screen right now.
    pub visible: std::sync::atomic::AtomicUsize,
    /// Shells that phones have open here.
    pub terms: Arc<crate::term::Terms>,
}

/// Requests whose last answer is worth showing at once while a fresh one is fetched.
pub fn cacheable(msg: &Value) -> bool {
    match msg.get("t").and_then(Value::as_str) {
        Some("sms.threads" | "contacts.list" | "call.log") => true,
        // Only a conversation's newest page; older pages are fetched as they are scrolled to.
        Some("sms.messages") => msg.get("before").is_none(),
        _ => false,
    }
}

/// What a phone may be allowed to do here (this computer's `allow` halves).
pub const FEATURES: [&str; 7] = ["clipboard", "notifications", "files", "input", "screen", "open", "terminal"];
/// What this computer may do towards a phone (its `send` halves).
pub const SENDS: [&str; 11] = ["clipboard", "notifications", "files", "screen", "control", "open", "sms", "calls", "contacts", "contactedit", "ring"];

/// Which `send` half governs a message this computer is about to send, if any.
pub fn send_feature(t: &str) -> Option<&'static str> {
    Some(match t {
        "clip.set" => "clipboard",
        "ring" => "ring",
        "share" => "open",
        "notif.post" | "notif.remove" => "notifications",
        _ if t.starts_with("sms.") => "sms",
        _ if t.starts_with("call.") => "calls",
        "contacts.save" | "contacts.delete" => "contactedit",
        _ if t.starts_with("contacts.") => "contacts",
        _ if t.starts_with("fs.") => "files",
        _ if t.starts_with("pin.") => "control",
        _ if t.starts_with("screen.") => "screen",
        _ => return None,
    })
}

const WORDS: [(&str, &str); 11] = [("contactedit", "Changing contacts is"), ("clipboard", "Sending the clipboard is"), ("notifications", "Sending notifications is"), ("files", "Browsing the phone's files is"), ("screen", "Viewing the phone's screen is"), ("control", "Controlling the phone is"), ("open", "Sending links is"), ("sms", "Text messages are"), ("calls", "Calls are"), ("contacts", "Contacts are"), ("ring", "Ringing the phone is")];

impl App {
    pub async fn start(node: Node, cfg: Config, cfg_path: PathBuf, token: String, mut events: mpsc::Receiver<Event>) -> Arc<App> {
        let (ui, _) = broadcast::channel(512);
        let (react_tx, mut react_rx) = mpsc::unbounded_channel();
        let notifier = match Notifier::connect(react_tx).await {
            Ok(n) => Some(n),
            Err(e) => {
                tracing::warn!("no desktop notification service: {e}");
                None
            }
        };
        let app = Arc::new(App {
            node,
            cfg: RwLock::new(cfg),
            cfg_path,
            token,
            ui,
            phones: Mutex::default(),
            clip: Mutex::new(None),
            inject: Mutex::new(None),
            inject_error: Mutex::new(None),
            casts: Mutex::default(),
            notifier,
            answers: Mutex::default(),
            focus: Mutex::default(),
            opened: Mutex::default(),
            visible: Default::default(),
            terms: Default::default(),
        });
        {
            let app = app.clone();
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                    app.terms.reap();
                }
            });
        }

        // Clipboard: tell every connected phone when something is copied here. The
        // compositor may not be up yet when the session starts us, so keep trying.
        {
            let app = app.clone();
            let rt = tokio::runtime::Handle::current();
            tokio::spawn(async move {
                let mut said = false;
                loop {
                    let (a, rt2) = (app.clone(), rt.clone());
                    match Clipboard::start(move |text| {
                        let a = a.clone();
                        rt2.spawn(async move { a.clipboard_changed(text) });
                    }) {
                        Ok(c) => {
                            *app.clip.lock().unwrap() = Some(c);
                            app.emit_peers();
                            break;
                        }
                        Err(e) => {
                            let waiting = format!("{e:#}").contains("no Wayland session");
                            if !said || !waiting {
                                tracing::warn!("clipboard sync unavailable{}: {e:#}", if waiting { " for now" } else { "" });
                                said = true;
                            }
                            // A compositor without the protocol will not grow it later.
                            if !waiting {
                                break;
                            }
                        }
                    }
                    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                }
            });
        }

        // This desktop's own notifications, for phones that asked to see them.
        if let Some(n) = &app.notifier {
            let (seen_tx, mut seen_rx) = mpsc::unbounded_channel();
            match crate::watch::start(n.bus_name(), seen_tx).await {
                Ok(()) => {
                    let a = app.clone();
                    tokio::spawn(async move {
                        while let Some(seen) = seen_rx.recv().await {
                            a.on_seen(seen);
                        }
                    });
                }
                Err(e) => tracing::warn!("cannot watch this desktop's notifications: {e}"),
            }
        }

        {
            let a = app.clone();
            tokio::spawn(async move {
                while let Some(ev) = events.recv().await {
                    a.on_event(ev).await;
                }
            });
        }
        {
            let a = app.clone();
            tokio::spawn(async move {
                while let Some(r) = react_rx.recv().await {
                    a.on_reaction(r).await;
                }
            });
        }
        app
    }

    /// This computer's `allow` half for a feature. Everything defaults to on except
    /// the terminal, which hands over the whole account and so has to be chosen.
    pub fn allowed(&self, peer: &str, feature: &str) -> bool {
        self.node.store().get(peer).map(|r| r.allow.get(feature).copied().unwrap_or(feature != "terminal")).unwrap_or(false)
    }

    /// This computer's `send` half for a feature. Everything defaults to on except
    /// pushing this desktop's notifications to the phone.
    pub fn sends(&self, peer: &str, feature: &str) -> bool {
        self.node.store().get(peer).map(|r| r.send.get(feature).copied().unwrap_or(feature != "notifications")).unwrap_or(false)
    }

    /// Refuses a message to the phone whose direction is switched off here.
    pub fn gate(&self, peer: &str, t: &str) -> Result<(), String> {
        match send_feature(t) {
            Some(f) if !self.sends(peer, f) => {
                let what = WORDS.iter().find(|w| w.0 == f).map(|w| w.1).unwrap_or(f);
                Err(format!("{what} switched off for this phone in Dragline's settings on this computer."))
            }
            _ => Ok(()),
        }
    }

    /// Tells a phone our current switches (and name and version).
    pub fn tell_info(&self, peer: &str) {
        if let Some(p) = self.node.peer(peer) {
            let _ = p.send(&self.info_msg(peer), Class::ttl(60));
        }
    }

    fn emit(&self, v: Value) {
        let _ = self.ui.send(UiEvent::Json(v.to_string().into()));
    }

    pub fn emit_peers(&self) {
        self.emit(json!({ "ev": "state", "state": self.snapshot() }));
    }

    /// Everything the UI and the command line show.
    pub fn snapshot(&self) -> Value {
        let phones = self.phones.lock().unwrap();
        let peers: Vec<Value> = self
            .node
            .peers()
            .into_iter()
            .map(|p| {
                let ph = phones.get(&p.id).cloned().unwrap_or_default();
                let rec = self.node.store().get(&p.id);
                let allow: serde_json::Map<String, Value> = FEATURES.iter().map(|f| (f.to_string(), json!(self.allowed(&p.id, f)))).collect();
                let send: serde_json::Map<String, Value> = SENDS.iter().map(|f| (f.to_string(), json!(self.sends(&p.id, f)))).collect();
                json!({
                    "send": send,
                    "id": p.id, "name": p.name, "kind": p.kind, "fingerprint": p.fingerprint, "up": p.up, "link": p.link,
                    "info": ph.info, "battery": ph.battery, "charging": ph.charging, "call": ph.call, "notifs": ph.notifs,
                    "allow": allow, "terminals": self.terms.count(&p.id), "manual": rec.as_ref().map(|r| r.manual.clone()).unwrap_or_default(),
                })
            })
            .collect();
        let cfg = self.cfg.read().unwrap();
        json!({
            "me": { "id": self.node.id(), "name": self.node.name(), "fingerprint": self.node.fingerprint(), "port": self.node.port(), "version": env!("CARGO_PKG_VERSION") },
            "peers": peers,
            "pairing": self.node.pair_state().map(|(code, secs)| json!({ "code": code, "secs": secs })),
            "found": self.node.discovered(),
            "config": &*cfg,
            "caps": {
                "clipboard": self.clip.lock().unwrap().is_some(),
                "notifications": self.notifier.is_some(),
                "input_error": self.inject_error.lock().unwrap().clone(),
            },
        })
    }

    pub fn save_config(&self) {
        let cfg = self.cfg.read().unwrap().clone();
        if let Err(e) = cfg.save(&self.cfg_path) {
            tracing::error!("saving config: {e:#}");
        }
    }

    // ---- things that happen here ----

    fn clipboard_changed(&self, text: String) {
        for p in self.node.peers() {
            if p.up && self.sends(&p.id, "clipboard") {
                if let Some(peer) = self.node.peer(&p.id) {
                    tracing::info!("clipboard to {}: {} bytes", p.name, text.len());
                    let _ = peer.send(&Msg::new("clip.set").with("text", text.clone()), Class::ttl(60));
                }
            }
        }
    }

    /// Sends the current clipboard to a phone on request.
    pub fn push_clipboard(&self, peer: &str) -> Result<(), String> {
        self.gate(peer, "clip.set")?;
        let text = self.clip.lock().unwrap().as_ref().and_then(|c| c.current()).ok_or("nothing has been copied yet")?;
        let p = self.node.peer(peer).ok_or("no such device")?;
        p.send(&Msg::new("clip.set").with("text", text), Class::ttl(60)).map_err(|e| e.to_string())
    }

    /// One of this desktop's own notifications appeared or went away.
    fn on_seen(&self, seen: crate::watch::Seen) {
        let msg = match seen {
            crate::watch::Seen::Posted { id, app, title, body } => {
                let time = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
                Msg::new("notif.post").with("key", format!("d{id}")).with("app", app).with("title", title).with("text", body).with("time", time)
            }
            crate::watch::Seen::Closed { id } => Msg::new("notif.remove").with("key", format!("d{id}")),
        };
        for p in self.node.peers() {
            if p.up && self.sends(&p.id, "notifications") {
                if let Some(peer) = self.node.peer(&p.id) {
                    let _ = peer.send(&msg, Class::ttl(120));
                }
            }
        }
    }

    async fn on_reaction(&self, r: Reaction) {
        let (tag, what) = match &r {
            Reaction::Action { tag, action } => (tag.clone(), Some(action.clone())),
            Reaction::Reply { tag, .. } => (tag.clone(), None),
            Reaction::Dismissed { tag } => (tag.clone(), None),
        };
        let mut parts = tag.splitn(3, ':');
        let (kind, peer_id, key) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""), parts.next().unwrap_or(""));
        let Some(peer) = self.node.peer(peer_id) else { return };
        match (kind, r) {
            ("n", Reaction::Dismissed { .. }) => {
                if self.opened.lock().unwrap().remove(&tag).map(|at| at.elapsed() < std::time::Duration::from_secs(3)).unwrap_or(false) {
                    return;
                }
                self.forget_notif(peer_id, key);
                let _ = peer.send(&Msg::new("notif.dismiss").with("key", key), Class::RELIABLE);
            }
            ("n", Reaction::Reply { text, .. }) => {
                let index = self.reply_index(peer_id, key).unwrap_or(0);
                let _ = peer.send(&Msg::new("notif.action").with("key", key).with("index", index).with("text", text), Class::ttl(60));
            }
            ("n", Reaction::Action { .. }) => {
                let action = what.unwrap_or_default();
                if let Some(i) = action.strip_prefix('a').and_then(|n| n.parse::<u64>().ok()) {
                    let _ = peer.send(&Msg::new("notif.action").with("key", key).with("index", i), Class::ttl(60));
                } else {
                    // A reply needs somewhere to type, and "default" means "show me".
                    self.opened.lock().unwrap().insert(tag.clone(), std::time::Instant::now());
                    *self.focus.lock().unwrap() = Some((peer_id.to_string(), key.to_string(), std::time::Instant::now()));
                    self.emit(json!({ "ev": "focus", "peer": peer_id, "notif": key }));
                    // A window already on screen goes there itself; otherwise open one.
                    if self.visible.load(std::sync::atomic::Ordering::Relaxed) == 0 {
                        crate::open_ui(self, "notifications");
                    }
                }
            }
            ("call", Reaction::Action { .. }) => {
                let t = match what.as_deref() {
                    Some("answer") => "call.answer",
                    Some("decline") => "call.end",
                    Some("silence") => "call.silence",
                    _ => return,
                };
                let _ = peer.send(&Msg::new(t).with("id", 0), Class::ttl(20));
            }
            _ => {}
        }
    }

    fn reply_index(&self, peer: &str, key: &str) -> Option<u64> {
        let g = self.phones.lock().unwrap();
        let n = g.get(peer)?.notifs.iter().find(|n| n["key"] == key)?;
        n["actions"].as_array()?.iter().position(|a| a["reply"] == true).map(|i| i as u64)
    }

    fn forget_notif(&self, peer: &str, key: &str) {
        if let Some(ph) = self.phones.lock().unwrap().get_mut(peer) {
            ph.notifs.retain(|n| n["key"] != key);
        }
        self.emit(json!({ "ev": "notif.remove", "peer": peer, "key": key }));
    }

    // ---- things the phones tell us ----

    async fn on_event(self: &Arc<Self>, ev: Event) {
        match ev {
            Event::PeerUp(id) => {
                tracing::info!("{} connected", self.peer_name(&id));
                self.tell_info(&id);
                // Fetch the slow lists now, so they are there when the window opens.
                for (t, feature) in [("contacts.list", "contacts"), ("sms.threads", "sms"), ("call.log", "calls")] {
                    if !self.sends(&id, feature) {
                        continue;
                    }
                    let (app, id) = (self.clone(), id.clone());
                    tokio::spawn(async move {
                        let head = match t {
                            "contacts.list" => json!({ "t": t }),
                            _ => json!({ "t": t, "limit": 200 }),
                        };
                        if let Some(p) = app.node.peer(&id) {
                            if let Ok(m) = p.request(Msg::from_head(head.clone()), std::time::Duration::from_secs(40)).await {
                                if m.head.get("err").is_none() {
                                    app.answers.lock().unwrap().insert((id, head.to_string()), strip(m.head));
                                }
                            }
                        }
                    });
                }
                self.emit_peers();
            }
            Event::PeerDown(id) => {
                tracing::info!("{} disconnected", self.peer_name(&id));
                // Nothing may stay pressed, and nobody is watching the cast.
                if let Some(i) = self.inject.lock().unwrap().as_ref() {
                    i.send(Input::ReleaseAll);
                }
                self.casts.lock().unwrap().remove(&id);
                self.emit_peers();
            }
            Event::LinkChanged(_) => self.emit_peers(),
            Event::Paired(rec) => {
                tracing::info!("paired with {}", rec.name);
                self.toast("pair", "Dragline", &format!("Paired with {}", rec.name), "", false).await;
                self.emit_peers();
            }
            Event::Unpaired(id) => {
                self.phones.lock().unwrap().remove(&id);
                self.terms.close_all(&id, None);
                self.answers.lock().unwrap().retain(|k, _| k.0 != id);
                if let Some(n) = &self.notifier {
                    n.close_prefix(&format!("n:{id}:")).await;
                }
                self.emit_peers();
            }
            Event::PairFailed(why) => {
                tracing::warn!("pairing failed: {why}");
                self.toast("pair", "Dragline", "Pairing failed", "The code was wrong or expired. Show a new one to try again.", false).await;
                self.emit_peers();
            }
            Event::Msg { peer, msg } => self.on_msg(peer, msg).await,
        }
    }

    fn peer_name(&self, id: &str) -> String {
        self.node.store().get(id).map(|r| r.name).unwrap_or_else(|| id.to_string())
    }

    fn info_msg(&self, peer: &str) -> Msg {
        let allow: serde_json::Map<String, Value> = FEATURES.iter().map(|f| (f.to_string(), json!(self.allowed(peer, f)))).collect();
        let send: serde_json::Map<String, Value> = SENDS.iter().map(|f| (f.to_string(), json!(self.sends(peer, f)))).collect();
        Msg::new("info").with("allow", Value::Object(allow)).with("send", Value::Object(send)).with("name", self.node.name()).with("kind", "desktop").with("version", env!("CARGO_PKG_VERSION")).with("os", "linux").with("features", json!(FEATURES))
    }

    async fn toast(&self, tag: &str, app: &str, title: &str, body: &str, urgent: bool) {
        if let Some(n) = &self.notifier {
            n.show(Toast { tag, app, title, body, icon: "phone", urgent, ..Default::default() }).await;
        }
    }

    async fn on_msg(self: &Arc<Self>, peer_id: String, msg: Msg) {
        let Some(peer) = self.node.peer(&peer_id) else { return };
        let t = msg.t().to_string();
        match t.as_str() {
            "info" => {
                let mut g = self.phones.lock().unwrap();
                let ph = g.entry(peer_id.clone()).or_default();
                if let Some(b) = msg.i64("battery") {
                    ph.battery = Some(b);
                    ph.charging = msg.bool("charging").unwrap_or(false);
                }
                ph.info = msg.head.clone();
                drop(g);
                self.emit_peers();
            }
            "battery" => {
                let mut g = self.phones.lock().unwrap();
                let ph = g.entry(peer_id.clone()).or_default();
                ph.battery = msg.i64("level");
                ph.charging = msg.bool("charging").unwrap_or(false);
                drop(g);
                self.emit(json!({ "ev": "battery", "peer": peer_id, "level": msg.i64("level"), "charging": msg.bool("charging") }));
            }
            // The phone explaining itself, for the log here.
            "log" => {
                if let Some(text) = msg.str("text") {
                    tracing::info!("{}: {}", self.peer_name(&peer_id), text.chars().take(300).collect::<String>());
                }
            }
            "clip.set" => {
                if !self.allowed(&peer_id, "clipboard") {
                    return;
                }
                if let (Some(text), Some(c)) = (msg.str("text"), self.clip.lock().unwrap().as_ref()) {
                    tracing::info!("clipboard from {}: {} bytes", self.peer_name(&peer_id), text.len());
                    if text.len() <= crate::clip::MAX_TEXT {
                        c.set(text.to_string());
                    }
                }
            }
            "notif.sync" => {
                let keys: Vec<String> = msg.head["keys"].as_array().map(|a| a.iter().filter_map(|k| k.as_str().map(str::to_string)).collect()).unwrap_or_default();
                let gone: Vec<String> = {
                    let mut g = self.phones.lock().unwrap();
                    let ph = g.entry(peer_id.clone()).or_default();
                    let gone = ph.notifs.iter().filter_map(|n| n["key"].as_str()).filter(|k| !keys.iter().any(|x| x == k)).map(str::to_string).collect();
                    ph.notifs.retain(|n| n["key"].as_str().map(|k| keys.iter().any(|x| x == k)).unwrap_or(false));
                    gone
                };
                if let Some(n) = &self.notifier {
                    for k in &gone {
                        n.close(&format!("n:{peer_id}:{k}")).await;
                    }
                }
                self.emit_peers();
            }
            "notif.post" => self.notif_post(&peer, &peer_id, msg).await,
            // The phone swiped away one of this desktop's notifications.
            "notif.dismiss" => {
                if let (Some(n), Some(id)) = (&self.notifier, msg.str("key").and_then(|k| k.strip_prefix('d')).and_then(|k| k.parse::<u32>().ok())) {
                    if self.sends(&peer_id, "notifications") {
                        n.close_id(id).await;
                    }
                }
            }
            "notif.remove" => {
                let key = msg.str("key").unwrap_or("").to_string();
                self.forget_notif(&peer_id, &key);
                if let Some(n) = &self.notifier {
                    n.close(&format!("n:{peer_id}:{key}")).await;
                }
                let _ = std::fs::remove_file(large_icon_path(&peer_id, &key));
            }
            "call.state" => {
                let state = msg.str("state").unwrap_or("idle").to_string();
                self.phones.lock().unwrap().entry(peer_id.clone()).or_default().call = msg.head.clone();
                self.emit(json!({ "ev": "call", "peer": peer_id, "call": msg.head }));
                let tag = format!("call:{peer_id}:");
                if let Some(n) = &self.notifier {
                    if state == "ringing" && self.allowed(&peer_id, "notifications") {
                        let who = match (msg.str("name").unwrap_or(""), msg.str("number").unwrap_or("")) {
                            ("", "") => "Unknown caller".to_string(),
                            ("", num) => num.to_string(),
                            (name, "") => name.to_string(),
                            (name, num) => format!("{name} ({num})"),
                        };
                        n.show(Toast {
                            tag: &tag,
                            app: &self.peer_name(&peer_id),
                            title: "Incoming call",
                            body: &who,
                            icon: "call-start",
                            actions: vec![("answer".into(), "Answer".into()), ("decline".into(), "Decline".into()), ("silence".into(), "Silence".into())],
                            urgent: true,
                            sticky: true,
                            ..Default::default()
                        })
                        .await;
                    } else {
                        n.close(&tag).await;
                    }
                }
            }
            "share" => {
                if !self.allowed(&peer_id, "open") {
                    return;
                }
                if let Some(url) = msg.str("url") {
                    // Only web links are opened; anything else could start a program.
                    if url.starts_with("https://") || url.starts_with("http://") {
                        let _ = std::process::Command::new("xdg-open").arg(url).stdin(std::process::Stdio::null()).spawn();
                    }
                } else if let Some(text) = msg.str("text") {
                    if let Some(c) = self.clip.lock().unwrap().as_ref() {
                        c.set(text.to_string());
                    }
                    self.toast("share", &self.peer_name(&peer_id), "Text copied to the clipboard", text, false).await;
                }
            }
            "term.open" => {
                if !self.allowed(&peer_id, "terminal") {
                    let _ = peer.send(&msg.reply_err("denied", "The terminal is switched off on the computer. Turn it on for this phone in Dragline's settings there."), Class::ttl(30));
                    return;
                }
                match self.terms.open(&peer_id, peer.clone(), &msg) {
                    Ok(term) => {
                        tracing::info!("{} opened terminal {term}", self.peer_name(&peer_id));
                        let _ = peer.send(&msg.reply().with("term", term), Class::ttl(30));
                        // Never silently: a shell is the whole account.
                        self.toast(&format!("term:{peer_id}:{term}"), &self.peer_name(&peer_id), "Terminal opened", "This phone opened a terminal on this computer.", false).await;
                        self.emit_peers();
                    }
                    Err(e) => {
                        let _ = peer.send(&msg.reply_err("failed", e), Class::ttl(30));
                    }
                }
            }
            "term.in" | "term.size" | "term.ack" | "term.close" | "term.keep" => {
                // Typing into a shell that is already open is refused too once the switch goes off.
                if self.allowed(&peer_id, "terminal") {
                    for term in self.terms.handle(&peer_id, &msg) {
                        let _ = peer.send(&Msg::new("term.end").with("term", term).with("why", "That terminal is no longer open on the computer."), Class::ttl(600));
                    }
                    if t == "term.close" {
                        self.emit_peers();
                    }
                }
            }
            "in.move" | "in.abs" | "in.scroll" | "in.btn" | "in.key" | "in.text" => self.input(&peer, &peer_id, &msg),
            "screen.start" => {
                let a = self.clone();
                tokio::spawn(async move { a.screen_start(peer, peer_id, msg).await });
            }
            "screen.stop" => {
                self.casts.lock().unwrap().remove(&peer_id);
            }
            "screen.key" => {
                if let Some(c) = self.casts.lock().unwrap().get(&peer_id) {
                    c.keyframe();
                }
            }
            "a" => {
                // Sound to go with the picture: flag 2, same framing.
                let mut b = Vec::with_capacity(msg.blob.len() + 9);
                b.push(2);
                b.extend_from_slice(&msg.u64("ts").unwrap_or(0).to_be_bytes());
                b.extend_from_slice(&msg.blob);
                let _ = self.ui.send(UiEvent::Video(b.into()));
            }
            "v" => {
                // A frame of the phone's screen, for whoever has the mirror open.
                let mut b = Vec::with_capacity(msg.blob.len() + 9);
                b.push(if msg.bool("k").unwrap_or(false) { 1 } else { 0 });
                b.extend_from_slice(&msg.u64("ts").unwrap_or(0).to_be_bytes());
                b.extend_from_slice(&msg.blob);
                let _ = self.ui.send(UiEvent::Video(b.into()));
            }
            _ if t.starts_with("fs.") && !t.ends_with(".ok") && !t.ends_with(".err") => {
                if !self.allowed(&peer_id, "files") {
                    let _ = peer.send(&msg.reply_err("denied", "File access is switched off on the computer"), Class::ttl(30));
                    return;
                }
                let server = FsServer { roots: self.cfg.read().unwrap().roots() };
                tokio::spawn(async move { server.handle(&peer, msg).await });
            }
            _ => {
                // Everything else (messages, call log, status updates) is for the UI.
                self.emit(json!({ "ev": "msg", "peer": peer_id, "msg": msg.head }));
            }
        }
    }

    async fn notif_post(self: &Arc<Self>, peer: &Peer, peer_id: &str, msg: Msg) {
        let key = msg.str("key").unwrap_or("").to_string();
        if key.is_empty() {
            return;
        }
        let pkg = msg.str("pkg").unwrap_or("").to_string();
        let mut head = msg.head.clone();
        if !msg.blob.is_empty() {
            let p = large_icon_path(peer_id, &key);
            if let Some(dir) = p.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if std::fs::write(&p, &msg.blob).is_ok() {
                head["large"] = json!(true);
            }
        }
        // Android re-posts the same notification freely; only a real change is news.
        let changed = {
            let mut g = self.phones.lock().unwrap();
            let ph = g.entry(peer_id.to_string()).or_default();
            match ph.notifs.iter_mut().find(|n| n["key"] == key.as_str()) {
                Some(slot) => {
                    let same = slot["title"] == head["title"] && slot["text"] == head["text"];
                    *slot = head.clone();
                    !same
                }
                None => {
                    ph.notifs.push(head.clone());
                    true
                }
            }
        };
        self.emit(json!({ "ev": "notif.post", "peer": peer_id, "notif": head }));

        // The app's icon, fetched once and kept.
        let icon = app_icon_path(&pkg);
        if !pkg.is_empty() && !icon.exists() {
            let (peer, pkg, icon) = (peer.clone(), pkg.clone(), icon.clone());
            tokio::spawn(async move {
                if let Ok(r) = peer.request(Msg::new("notif.icon").with("pkg", pkg), Duration::from_secs(15)).await {
                    if !r.blob.is_empty() {
                        if let Some(dir) = icon.parent() {
                            let _ = std::fs::create_dir_all(dir);
                        }
                        let _ = std::fs::write(&icon, &r.blob);
                    }
                }
            });
        }

        let show = {
            let cfg = self.cfg.read().unwrap();
            cfg.notifications.show && !cfg.notifications.muted.contains(&pkg)
        };
        if !changed || !show || msg.bool("ongoing").unwrap_or(false) || !self.allowed(peer_id, "notifications") {
            return;
        }
        let Some(n) = &self.notifier else { return };
        let large = large_icon_path(peer_id, &key);
        let icon_str = if head["large"] == true { large.to_string_lossy().to_string() } else if icon.exists() { icon.to_string_lossy().to_string() } else { "phone".to_string() };
        // Clicking the notification itself opens it in Dragline.
        let mut actions = vec![("default".to_string(), "Open in Dragline".to_string())];
        let mut has_reply = false;
        if let Some(list) = head["actions"].as_array() {
            for (i, a) in list.iter().enumerate().take(4) {
                let title = a["title"].as_str().unwrap_or("").to_string();
                if a["reply"] == true {
                    has_reply = true;
                    if !n.has_inline_reply() {
                        actions.push((format!("r{i}"), format!("{title}…")));
                    }
                } else {
                    actions.push((format!("a{i}"), title));
                }
            }
        }
        n.show(Toast {
            tag: &format!("n:{peer_id}:{key}"),
            app: msg.str("app").unwrap_or("Phone"),
            title: msg.str("title").unwrap_or(""),
            body: msg.str("text").unwrap_or(""),
            icon: &icon_str,
            actions,
            silent: msg.bool("silent").unwrap_or(false),
            inline_reply: has_reply,
            ..Default::default()
        })
        .await;
    }

    fn input(&self, peer: &Peer, peer_id: &str, msg: &Msg) {
        if !self.allowed(peer_id, "input") {
            return;
        }
        let mut g = self.inject.lock().unwrap();
        if g.is_none() {
            // Tried once per failure reason; the phone is told why nothing moves.
            if self.inject_error.lock().unwrap().is_some() {
                return;
            }
            let (layout, variant) = {
                let cfg = self.cfg.read().unwrap();
                (cfg.keyboard.layout.clone(), cfg.keyboard.variant.clone())
            };
            match Injector::start(&layout, &variant) {
                Ok(i) => *g = Some(i),
                Err(e) => {
                    let why = format!("{e:#}");
                    tracing::warn!("cannot inject input: {why}");
                    let _ = peer.send(&Msg::new("error").with("about", "input").with("detail", why.clone()), Class::ttl(30));
                    *self.inject_error.lock().unwrap() = Some(why);
                    return;
                }
            }
        }
        let inj = g.as_ref().unwrap();
        let f = |k: &str| msg.f64(k).unwrap_or(0.0);
        match msg.t() {
            "in.move" => inj.send(Input::Move { dx: f("dx"), dy: f("dy") }),
            "in.abs" => {
                let output = self.casts.lock().unwrap().get(peer_id).map(|c| c.output.clone());
                inj.send(Input::Abs { x: f("x"), y: f("y"), output });
            }
            "in.scroll" => inj.send(Input::Scroll { dx: f("dx"), dy: f("dy") }),
            "in.btn" => inj.send(Input::Button { b: msg.u64("b").unwrap_or(0) as u8, down: msg.bool("down").unwrap_or(false) }),
            "in.key" => inj.send(Input::Key { code: msg.u64("code").unwrap_or(0) as u32, down: msg.bool("down").unwrap_or(false) }),
            "in.text" => {
                if let Some(t) = msg.str("text") {
                    if t.len() <= 16 * 1024 {
                        inj.send(Input::Text(t.to_string()));
                    }
                }
            }
            _ => {}
        }
    }

    async fn screen_start(self: Arc<Self>, peer: Peer, peer_id: String, msg: Msg) {
        if !self.allowed(&peer_id, "screen") {
            let _ = peer.send(&msg.reply_err("denied", "Screen sharing is switched off on the computer"), Class::ttl(30));
            return;
        }
        let avc = msg.head["codecs"].as_array().map(|a| a.iter().any(|c| c == "avc")).unwrap_or(true);
        if !avc {
            let _ = peer.send(&msg.reply_err("unsupported", "This computer can only send H.264"), Class::ttl(30));
            return;
        }
        // Drop any earlier cast first so its capture stops before the new one starts.
        self.casts.lock().unwrap().remove(&peer_id);
        let (output, fps, bitrate) = {
            let cfg = self.cfg.read().unwrap();
            let output = msg.str("output").map(str::to_string).filter(|o| !o.is_empty()).or_else(|| Some(cfg.screen.output.clone()).filter(|o| !o.is_empty()));
            (output, msg.u64("fps").map(|f| f as u32).unwrap_or(cfg.screen.fps).min(cfg.screen.fps.max(1)), cfg.screen.bitrate_kbps * 1000)
        };
        let max = msg.u64("max").unwrap_or(1920).clamp(320, 3840) as u32;
        let sink_peer = peer.clone();
        let started = tokio::task::spawn_blocking(move || {
            capture::start(capture::Options { output, max, fps, bitrate }, move |f| {
                let m = Msg::new("v").with("k", f.key).with("ts", f.ts).with_blob(f.data);
                sink_peer.send(&m, Class::Media).is_ok()
            })
        })
        .await;
        match started {
            Ok(Ok(cap)) => {
                let reply = msg.reply().with("w", cap.width).with("h", cap.height).with("codec", "avc").with("output", cap.output.clone()).with("outputs", json!(cap.outputs));
                self.casts.lock().unwrap().insert(peer_id, Arc::new(cap));
                let _ = peer.send(&reply, Class::ttl(30));
            }
            Ok(Err(e)) => {
                let _ = peer.send(&msg.reply_err("failed", format!("{e:#}")), Class::ttl(30));
            }
            Err(e) => {
                let _ = peer.send(&msg.reply_err("failed", e.to_string()), Class::ttl(30));
            }
        }
    }
}

fn safe_name(s: &str) -> String {
    use std::fmt::Write;
    // Keys and package names come from the phone; never let them steer a path.
    let mut out = String::new();
    for b in s.bytes().take(120) {
        if b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-' {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02x}");
        }
    }
    if out.is_empty() || out.starts_with('.') {
        out.insert(0, '_');
    }
    out
}

pub fn app_icon_path(pkg: &str) -> PathBuf {
    config::cache_dir().join("icons").join(format!("{}.png", safe_name(pkg)))
}

pub fn large_icon_path(peer: &str, key: &str) -> PathBuf {
    config::cache_dir().join("large").join(safe_name(peer)).join(format!("{}.png", safe_name(key)))
}

/// An answer without its request id, so two answers to the same question compare equal.
pub fn strip(mut head: Value) -> Value {
    if let Some(o) = head.as_object_mut() {
        o.remove("re");
    }
    head
}
