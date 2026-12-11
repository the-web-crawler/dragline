//! The Rust core inside the Android app.
//!
//! Kotlin sees four functions on `com.twc.dragline.core.Core`:
//!
//! * `start(dir, name, callback)`: start the node. Idempotent.
//! * `call(json)`: control operations, answered synchronously with JSON.
//! * `send(peer, class, ttlSecs, head, blob)`: send one application message.
//! * `request(peer, head, blob, timeoutMs, bulk)`: send a request and block for the
//!   reply, returned encoded as `[u32 head_len][head][blob]`.
//!
//! and gets two callbacks, always on the same native thread: `onMessage(peer, head,
//! blob)` for application messages and `onEvent(json)` for session events.
//!
//! File requests (`fs.*`) never reach Kotlin: the core serves them here, the same
//! code the desktop runs.

use bytes::Bytes;
use dragline_core::fs::{self, FsServer, Root};
use dragline_core::node::{Event, Node, NodeConfig};
use dragline_core::session::Mode;
use dragline_core::{Class, Kind, Msg};
use jni::objects::{GlobalRef, JByteArray, JObject, JString, JValue};
use jni::sys::{jboolean, jbyteArray, jint, jstring};
use jni::{JNIEnv, JavaVM};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc as std_mpsc, Mutex, OnceLock, RwLock};
use std::time::Duration;
use tokio::runtime::Runtime;

enum Up {
    Message(String, String, Bytes),
    Event(String),
}

struct State {
    rt: Runtime,
    node: Node,
    up: Mutex<std_mpsc::Sender<Up>>,
    fs: RwLock<FsServer>,
    xfers: Mutex<HashMap<u64, tokio::task::AbortHandle>>,
    next_xfer: AtomicU64,
}

static STATE: OnceLock<State> = OnceLock::new();

fn emit(ev: Value) {
    if let Some(s) = STATE.get() {
        let _ = s.up.lock().unwrap().send(Up::Event(ev.to_string()));
    }
}

fn jstr(env: &mut JNIEnv, s: &JString) -> String {
    env.get_string(s).map(|s| s.into()).unwrap_or_default()
}

fn peer_event(node: &Node, ev: &str, id: &str) -> Value {
    let info = node.peers().into_iter().find(|p| p.id == id);
    json!({ "ev": ev, "peer": id, "info": info })
}

#[no_mangle]
pub extern "system" fn Java_com_twc_dragline_core_Core_start<'l>(mut env: JNIEnv<'l>, _this: JObject<'l>, dir: JString<'l>, name: JString<'l>, callback: JObject<'l>) -> jboolean {
    if STATE.get().is_some() {
        return 1;
    }
    android_logger::init_once(android_logger::Config::default().with_max_level(log::LevelFilter::Debug).with_tag("dragline-core"));
    let dir = PathBuf::from(jstr(&mut env, &dir));
    let name = jstr(&mut env, &name);
    let Ok(jvm) = env.get_java_vm() else { return 0 };
    let Ok(cb) = env.new_global_ref(callback) else { return 0 };

    let rt = match tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().thread_name("dragline").build() {
        Ok(rt) => rt,
        Err(e) => {
            log::error!("runtime: {e}");
            return 0;
        }
    };
    let cfg = NodeConfig { dir, name, kind: Kind::Phone, port: 0, relays: Vec::new(), beacon_always: false, discovery: true, advertise: true };
    let (node, mut events) = match rt.block_on(Node::start(cfg)) {
        Ok(x) => x,
        Err(e) => {
            log::error!("starting node: {e:#}");
            return 0;
        }
    };

    let (up_tx, up_rx) = std_mpsc::channel::<Up>();
    std::thread::Builder::new().name("dragline-up".into()).spawn(move || deliver(jvm, cb, up_rx)).ok();

    let state = State { rt, node: node.clone(), up: Mutex::new(up_tx), fs: RwLock::new(FsServer::default()), xfers: Mutex::default(), next_xfer: AtomicU64::new(1) };
    if STATE.set(state).is_err() {
        return 1;
    }
    let s = STATE.get().unwrap();
    s.rt.spawn(async move {
        while let Some(ev) = events.recv().await {
            match ev {
                Event::PeerUp(id) => emit(peer_event(&node, "up", &id)),
                Event::PeerDown(id) => emit(peer_event(&node, "down", &id)),
                Event::LinkChanged(id) => emit(peer_event(&node, "link", &id)),
                Event::Paired(rec) => emit(json!({ "ev": "paired", "peer": rec.id, "name": rec.name })),
                Event::Unpaired(id) => emit(json!({ "ev": "unpaired", "peer": id })),
                Event::PairFailed(why) => emit(json!({ "ev": "pairfailed", "detail": why })),
                Event::Msg { peer, msg } => {
                    if msg.t().starts_with("fs.") && !msg.t().ends_with(".ok") && !msg.t().ends_with(".err") {
                        serve_fs(&node, peer, msg);
                    } else if let Some(s) = STATE.get() {
                        let _ = s.up.lock().unwrap().send(Up::Message(peer, msg.head.to_string(), msg.blob));
                    }
                }
            }
        }
    });
    1
}

fn serve_fs(node: &Node, peer_id: String, msg: Msg) {
    let Some(s) = STATE.get() else { return };
    let Some(peer) = node.peer(&peer_id) else { return };
    let allowed = node.store().get(&peer_id).map(|r| r.allow.get("files").copied().unwrap_or(true)).unwrap_or(false);
    let server = s.fs.read().unwrap().clone();
    s.rt.spawn(async move {
        if !allowed {
            let _ = peer.send(&msg.reply_err("denied", "File access is switched off on the phone"), Class::ttl(30));
        } else if server.roots.is_empty() {
            let _ = peer.send(&msg.reply_err("permission", "Dragline on the phone has no access to files yet"), Class::ttl(30));
        } else {
            server.handle(&peer, msg).await;
        }
    });
}

/// The one thread that calls into Kotlin.
fn deliver(jvm: JavaVM, cb: GlobalRef, rx: std_mpsc::Receiver<Up>) {
    let Ok(mut env) = jvm.attach_current_thread_permanently() else { return };
    while let Ok(up) = rx.recv() {
        let r = env.with_local_frame(8, |env| -> jni::errors::Result<()> {
            match up {
                Up::Message(peer, head, blob) => {
                    let jp = env.new_string(peer)?;
                    let jh = env.new_string(head)?;
                    let jb: JObject = if blob.is_empty() { JObject::null() } else { env.byte_array_from_slice(&blob)?.into() };
                    env.call_method(cb.as_obj(), "onMessage", "(Ljava/lang/String;Ljava/lang/String;[B)V", &[JValue::Object(&jp), JValue::Object(&jh), JValue::Object(&jb)])?;
                }
                Up::Event(json) => {
                    let j = env.new_string(json)?;
                    env.call_method(cb.as_obj(), "onEvent", "(Ljava/lang/String;)V", &[JValue::Object(&j)])?;
                }
            }
            Ok(())
        });
        if r.is_err() {
            // A Kotlin exception must not kill the delivery thread.
            let _ = env.exception_describe();
            let _ = env.exception_clear();
        }
    }
}

#[no_mangle]
pub extern "system" fn Java_com_twc_dragline_core_Core_send<'l>(mut env: JNIEnv<'l>, _this: JObject<'l>, peer: JString<'l>, class: jint, ttl: jint, head: JString<'l>, blob: JByteArray<'l>) -> jint {
    let Some(s) = STATE.get() else { return -1 };
    let peer = jstr(&mut env, &peer);
    let Ok(head) = serde_json::from_str::<Value>(&jstr(&mut env, &head)) else { return -2 };
    let blob = if blob.is_null() { Vec::new() } else { env.convert_byte_array(&blob).unwrap_or_default() };
    let Some(p) = s.node.peer(&peer) else { return -3 };
    let class = match class {
        1 => Class::Fast,
        2 => Class::Media,
        3 => Class::Bulk,
        _ if ttl > 0 => Class::ttl(ttl as u64),
        _ => Class::RELIABLE,
    };
    let msg = Msg { head, blob: blob.into() };
    // Bulk waits for room: the lane holds only a few fragments at a time, so anything
    // larger than that (a picture, a contact photo) can never be sent without waiting.
    let sent = if class == Class::Bulk { s.rt.block_on(p.send_bulk(&msg)) } else { p.send(&msg, class) };
    match sent {
        Ok(()) => 0,
        Err(dragline_core::session::SendError::Down) => 1,
        Err(dragline_core::session::SendError::Busy) => 2,
        Err(_) => 3,
    }
}

#[no_mangle]
pub extern "system" fn Java_com_twc_dragline_core_Core_request<'l>(mut env: JNIEnv<'l>, _this: JObject<'l>, peer: JString<'l>, head: JString<'l>, blob: JByteArray<'l>, timeout_ms: jint, bulk: jboolean) -> jbyteArray {
    let null = std::ptr::null_mut();
    let Some(s) = STATE.get() else { return null };
    let peer = jstr(&mut env, &peer);
    let Ok(head) = serde_json::from_str::<Value>(&jstr(&mut env, &head)) else { return null };
    let blob = if blob.is_null() { Vec::new() } else { env.convert_byte_array(&blob).unwrap_or_default() };
    let Some(p) = s.node.peer(&peer) else { return null };
    let msg = Msg { head, blob: blob.into() };
    let t = Duration::from_millis(timeout_ms.max(100) as u64);
    let reply = s.rt.block_on(async move { if bulk != 0 { p.request_bulk(msg, t).await } else { p.request(msg, t).await } });
    match reply {
        Ok(m) => env.byte_array_from_slice(&m.encode()).map(|a| a.into_raw()).unwrap_or(null),
        Err(_) => null,
    }
}

#[no_mangle]
pub extern "system" fn Java_com_twc_dragline_core_Core_call<'l>(mut env: JNIEnv<'l>, _this: JObject<'l>, input: JString<'l>) -> jstring {
    let text = jstr(&mut env, &input);
    let out = match serde_json::from_str::<Value>(&text) {
        Ok(v) => call(&v).unwrap_or_else(|e| json!({ "err": format!("{e:#}") })),
        Err(e) => json!({ "err": format!("bad json: {e}") }),
    };
    env.new_string(out.to_string()).map(|s| s.into_raw()).unwrap_or(std::ptr::null_mut())
}

fn call(v: &Value) -> anyhow::Result<Value> {
    let s = STATE.get().ok_or_else(|| anyhow::anyhow!("not started"))?;
    let node = &s.node;
    let str_of = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    Ok(match str_of("op").as_str() {
        "identity" => json!({ "id": node.id(), "name": node.name(), "fingerprint": node.fingerprint(), "port": node.port() }),
        "peers" => json!({ "peers": node.peers() }),
        "peer" => {
            let rec = node.store().get(&str_of("peer")).ok_or_else(|| anyhow::anyhow!("no such device"))?;
            json!({ "allow": rec.allow, "send": rec.send, "manual": rec.manual, "relays": rec.relays, "addrs": rec.addrs })
        }
        "discovered" => json!({ "found": node.discovered() }),
        "pair" => {
            let rec = s.rt.block_on(node.pair_with(&str_of("host"), &str_of("code")))?;
            json!({ "peer": rec.id, "name": rec.name })
        }
        "unpair" => {
            node.unpair(&str_of("peer"));
            json!({})
        }
        "mode" => {
            node.set_mode(if v.get("idle").and_then(Value::as_bool).unwrap_or(false) { Mode::Idle } else { Mode::Active });
            json!({})
        }
        "net" => {
            // The runtime's reactor is needed for the notifications this triggers.
            let _g = s.rt.enter();
            node.net_changed();
            json!({})
        }
        "allow" => {
            let (key, val) = (str_of("key"), v.get("value").and_then(Value::as_bool).unwrap_or(true));
            node.store().update(&str_of("peer"), |r| {
                r.allow.insert(key, val);
            });
            json!({})
        }
        "sendto" => {
            let (key, val) = (str_of("key"), v.get("value").and_then(Value::as_bool).unwrap_or(true));
            node.store().update(&str_of("peer"), |r| {
                r.send.insert(key, val);
            });
            json!({})
        }
        "manual" => {
            let hosts: Vec<String> = v.get("hosts").and_then(Value::as_array).map(|a| a.iter().filter_map(|h| h.as_str().map(str::to_string)).collect()).unwrap_or_default();
            node.store().update(&str_of("peer"), |r| r.manual = hosts);
            let _g = s.rt.enter();
            node.net_changed();
            json!({})
        }
        "relays" => {
            let relays: Vec<String> = v.get("relays").and_then(Value::as_array).map(|a| a.iter().filter_map(|h| h.as_str().map(str::to_string)).collect()).unwrap_or_default();
            node.store().update(&str_of("peer"), |r| r.relays = relays);
            json!({})
        }
        "fs.roots" => {
            let roots = v
                .get("roots")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|r| Some(Root { name: r.get("name")?.as_str()?.to_string(), path: PathBuf::from(r.get("path")?.as_str()?), writable: r.get("writable").and_then(Value::as_bool).unwrap_or(true) }))
                        .collect()
                })
                .unwrap_or_default();
            s.fs.write().unwrap().roots = roots;
            json!({})
        }
        op @ ("download" | "upload") => {
            let peer = node.peer(&str_of("peer")).ok_or_else(|| anyhow::anyhow!("no such device"))?;
            let (remote, local) = (str_of("remote"), PathBuf::from(str_of("local")));
            let id = s.next_xfer.fetch_add(1, Ordering::Relaxed);
            let down = op == "download";
            let task = s.rt.spawn(async move {
                let mut last = std::time::Instant::now() - Duration::from_secs(1);
                let progress = |done: u64, total: u64| {
                    if last.elapsed() > Duration::from_millis(200) || done == total {
                        last = std::time::Instant::now();
                        emit(json!({ "ev": "xfer", "id": id, "state": "run", "done": done, "total": total }));
                    }
                };
                let r = if down { fs::download(&peer, &remote, &local, progress).await } else { fs::upload(&peer, &local, &remote, progress).await };
                match r {
                    Ok(n) => emit(json!({ "ev": "xfer", "id": id, "state": "done", "done": n, "total": n, "local": local.to_string_lossy(), "remote": remote })),
                    Err(e) => emit(json!({ "ev": "xfer", "id": id, "state": "failed", "detail": format!("{e:#}") })),
                }
                if let Some(s) = STATE.get() {
                    s.xfers.lock().unwrap().remove(&id);
                }
            });
            s.xfers.lock().unwrap().insert(id, task.abort_handle());
            json!({ "id": id })
        }
        "cancel" => {
            let id = v.get("id").and_then(Value::as_u64).unwrap_or(0);
            if let Some(h) = s.xfers.lock().unwrap().remove(&id) {
                h.abort();
                emit(json!({ "ev": "xfer", "id": id, "state": "failed", "detail": "cancelled" }));
            }
            json!({})
        }
        other => anyhow::bail!("unknown op {other}"),
    })
}
