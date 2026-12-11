//! The local web UI and API, on 127.0.0.1 only.
//!
//! Three checks stand between a web page (or another user on this machine) and the
//! phone: the `Host` header must be this server (defeats DNS rebinding), a present
//! `Origin` must be this server (defeats cross-site requests), and the caller must
//! hold the token, as a cookie set through a one-time login link or as a bearer token
//! read from a file only this user can read.

use crate::app::{self, App, UiEvent};
use axum::body::Body;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use bytes::{Bytes, BytesMut};
use dragline_core::fs::{steady, CHUNK};
use dragline_core::{Class, Msg};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

const INDEX: &str = include_str!("../web/index.html");
const APP_JS: &str = include_str!("../web/app.js");
const STYLE: &str = include_str!("../web/style.css");
const ICON: &str = include_str!("../web/icon.svg");

pub struct Ui {
    pub app: Arc<App>,
    pub port: u16,
    /// One-time login codes and when they expire.
    logins: Mutex<HashMap<String, Instant>>,
}

type S = State<Arc<Ui>>;

pub async fn serve(app: Arc<App>, port: u16) -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await.map_err(|e| anyhow::anyhow!("port {port} on 127.0.0.1 is in use ({e}). Is Dragline already running?"))?;
    let ui = Arc::new(Ui { app, port, logins: Mutex::default() });
    let api = Router::new()
        .route("/api/state", get(state))
        .route("/api/login", post(login))
        .route("/api/pair", post(pair))
        .route("/api/pair/cancel", post(pair_cancel))
        .route("/api/unpair", post(unpair))
        .route("/api/send", post(send))
        .route("/api/request", post(request))
        .route("/api/blob", get(blob))
        .route("/api/appicon", get(appicon))
        .route("/api/nicon", get(nicon))
        .route("/api/file", get(file))
        .route("/api/upload", post(upload))
        .route("/api/push", post(push))
        .route("/api/pull", post(pull))
        .route("/api/clip", post(clip))
        .route("/api/allow", post(allow))
        .route("/api/manual", post(manual))
        .route("/api/config", post(config))
        .route("/api/preview", get(preview))
        .route("/api/preview/img", get(preview_img))
        .route("/api/open", post(open_link))
        .route("/ws", get(ws))
        .layer(axum::middleware::from_fn_with_state(ui.clone(), need_token));
    let router = Router::new()
        .route("/", get(index))
        .route("/app.js", get(|| async { ([(header::CONTENT_TYPE, "text/javascript; charset=utf-8")], APP_JS) }))
        .route("/style.css", get(|| async { ([(header::CONTENT_TYPE, "text/css; charset=utf-8")], STYLE) }))
        .route("/icon.svg", get(|| async { ([(header::CONTENT_TYPE, "image/svg+xml")], ICON) }))
        .route("/auth", get(auth))
        .merge(api)
        .layer(axum::middleware::from_fn_with_state(ui.clone(), same_site))
        .layer(axum::extract::DefaultBodyLimit::disable())
        .with_state(ui);
    axum::serve(listener, router).await?;
    Ok(())
}

fn eq_ct(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn cookie_token(headers: &HeaderMap) -> Option<&str> {
    let c = headers.get(header::COOKIE)?.to_str().ok()?;
    c.split(';').map(str::trim).find_map(|kv| kv.strip_prefix("dragline="))
}

fn has_token(ui: &Ui, headers: &HeaderMap) -> bool {
    let bearer = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer "));
    bearer.or_else(|| cookie_token(headers)).map(|t| eq_ct(t, &ui.app.token)).unwrap_or(false)
}

/// Host and Origin must both be this server.
async fn same_site(State(ui): S, req: Request, next: Next) -> Response {
    let ours = [format!("127.0.0.1:{}", ui.port), format!("localhost:{}", ui.port)];
    let host = req.headers().get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or("");
    if !ours.iter().any(|o| o == host) {
        return (StatusCode::FORBIDDEN, "wrong host").into_response();
    }
    if let Some(origin) = req.headers().get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        if !ours.iter().any(|o| origin == format!("http://{o}")) {
            return (StatusCode::FORBIDDEN, "cross-site request refused").into_response();
        }
    }
    let mut res = next.run(req).await;
    let h = res.headers_mut();
    h.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
    h.insert("x-frame-options", HeaderValue::from_static("DENY"));
    h.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    // Nothing is kept by the browser unless a handler says it may be.
    h.entry("cache-control").or_insert(HeaderValue::from_static("no-store"));
    h.insert("content-security-policy", HeaderValue::from_static("default-src 'self'; img-src 'self' data: blob:; media-src 'self' blob:; style-src 'self' 'unsafe-inline'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'"));
    res
}

async fn need_token(State(ui): S, req: Request, next: Next) -> Response {
    if !has_token(&ui, req.headers()) {
        return (StatusCode::UNAUTHORIZED, "not signed in: run `dragline open`").into_response();
    }
    next.run(req).await
}

async fn index(State(ui): S, headers: HeaderMap) -> Response {
    if has_token(&ui, &headers) {
        ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], INDEX).into_response()
    } else {
        ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], "<!doctype html><meta charset=utf-8><title>Dragline</title><body style=\"font:16px system-ui;max-width:32rem;margin:20vh auto;padding:0 1.5rem;color:#888\"><h1 style=\"color:inherit;font-size:1.3rem\">Dragline</h1><p>This page only opens for the person who runs it. In a terminal, run <code>dragline open</code>.").into_response()
    }
}

#[derive(Deserialize)]
struct AuthQ {
    c: String,
    #[serde(default)]
    to: String,
}

/// Trades a one-time code (from `dragline open`) for the session cookie.
async fn auth(State(ui): S, Query(q): Query<AuthQ>) -> Response {
    let ok = {
        let mut g = ui.logins.lock().unwrap();
        g.retain(|_, until| *until > Instant::now());
        g.remove(&q.c).is_some()
    };
    if !ok {
        return (StatusCode::UNAUTHORIZED, "This link has expired. Run `dragline open` again.").into_response();
    }
    let cookie = format!("dragline={}; Path=/; HttpOnly; SameSite=Strict; Max-Age=31536000", ui.app.token);
    ([(header::SET_COOKIE, cookie)], Redirect::to(&if q.to.chars().all(|c| c.is_ascii_lowercase()) && !q.to.is_empty() { format!("/#{}", q.to) } else { "/".to_string() })).into_response()
}

async fn login(State(ui): S, body: Option<Json<Value>>) -> Json<Value> {
    let code = hex::encode(rand::random::<[u8; 16]>());
    ui.logins.lock().unwrap().insert(code.clone(), Instant::now() + Duration::from_secs(60));
    // An optional section to land on; letters only, so it cannot smuggle anything.
    let to = body.as_ref().and_then(|b| b.get("to")).and_then(Value::as_str).filter(|t| !t.is_empty() && t.chars().all(|c| c.is_ascii_lowercase())).map(|t| format!("&to={t}")).unwrap_or_default();
    Json(json!({ "url": format!("http://127.0.0.1:{}/auth?c={}{}", ui.port, code, to) }))
}

async fn state(State(ui): S) -> Json<Value> {
    Json(ui.app.snapshot())
}

fn bad(detail: impl std::fmt::Display) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({ "err": detail.to_string() }))).into_response()
}

async fn pair(State(ui): S, Json(v): Json<Value>) -> Json<Value> {
    let ttl = v.get("ttl").and_then(Value::as_u64).unwrap_or(120).clamp(30, 600);
    let code = ui.app.node.pair_offer(Duration::from_secs(ttl));
    ui.app.emit_peers();
    Json(json!({ "code": code, "secs": ttl }))
}

async fn pair_cancel(State(ui): S) -> Json<Value> {
    ui.app.node.pair_cancel();
    ui.app.emit_peers();
    Json(json!({}))
}

async fn unpair(State(ui): S, Json(v): Json<Value>) -> Response {
    let Some(peer) = v.get("peer").and_then(Value::as_str) else { return bad("missing peer") };
    ui.app.node.unpair(peer);
    Json(json!({})).into_response()
}

fn class_of(v: &Value) -> Class {
    match v.get("class").and_then(Value::as_str) {
        Some("fast") => Class::Fast,
        _ => match v.get("ttl").and_then(Value::as_u64) {
            Some(t) => Class::ttl(t),
            None => Class::RELIABLE,
        },
    }
}

async fn send(State(ui): S, Json(v): Json<Value>) -> Response {
    let (Some(peer), Some(msg)) = (v.get("peer").and_then(Value::as_str), v.get("msg")) else { return bad("missing peer or msg") };
    let Some(p) = ui.app.node.peer(peer) else { return bad("no such device") };
    if let Err(e) = ui.app.gate(peer, msg.get("t").and_then(Value::as_str).unwrap_or("")) {
        return bad(e);
    }
    match p.send(&Msg::from_head(msg.clone()), class_of(&v)) {
        Ok(()) => Json(json!({})).into_response(),
        Err(e) => bad(e),
    }
}

async fn do_request(ui: &Ui, v: &Value) -> Result<Msg, String> {
    let (Some(peer), Some(msg)) = (v.get("peer").and_then(Value::as_str), v.get("msg")) else { return Err("missing peer or msg".into()) };
    let p = ui.app.node.peer(peer).ok_or("no such device")?;
    let t = msg.get("t").and_then(Value::as_str).unwrap_or("");
    ui.app.gate(peer, t)?;
    let timeout = Duration::from_millis(v.get("timeout").and_then(Value::as_u64).unwrap_or(15_000).clamp(500, 120_000));
    let answer = p.request(Msg::from_head(msg.clone()), timeout).await.map_err(|e| e.to_string());
    if matches!(t, "contacts.save" | "contacts.delete") {
        // Names may have changed everywhere they are shown.
        ui.app.answers.lock().unwrap().retain(|k, _| k.0 != peer);
    }
    answer
}

async fn request(State(ui): S, Json(v): Json<Value>) -> Response {
    match do_request(&ui, &v).await {
        Ok(m) => Json(json!({ "msg": m.head })).into_response(),
        Err(e) => bad(e),
    }
}

#[derive(Deserialize)]
struct BlobQ {
    peer: String,
    msg: String,
}

/// A request whose answer is binary (an MMS picture, a contact photo).
async fn blob(State(ui): S, Query(q): Query<BlobQ>) -> Response {
    let Ok(msg) = serde_json::from_str::<Value>(&q.msg) else { return bad("bad msg") };
    match do_request(&ui, &json!({ "peer": q.peer, "msg": msg, "timeout": 30_000 })).await {
        Ok(m) if m.err().is_none() => {
            // Only ever served as an image or a download, never as a page.
            let mime = m.str("mime").unwrap_or("application/octet-stream");
            let safe = if mime.starts_with("image/") && mime != "image/svg+xml" || mime.starts_with("video/") || mime.starts_with("audio/") { mime } else { "application/octet-stream" };
            // A message attachment never changes, and a contact photo's address
            // changes when the photo does: the browser may keep both.
            let keep = matches!(msg.get("t").and_then(Value::as_str), Some("sms.part" | "contacts.photo"));
            ([(header::CONTENT_TYPE, safe.to_string()), (header::CACHE_CONTROL, if keep { "private, max-age=2592000, immutable" } else { "no-store" }.to_string())], m.blob).into_response()
        }
        Ok(m) => (StatusCode::NOT_FOUND, m.str("detail").unwrap_or("not available").to_string()).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, e).into_response(),
    }
}

#[derive(Deserialize)]
struct LinkQ {
    url: String,
}

fn previews_on(ui: &Ui) -> bool {
    ui.app.cfg.read().unwrap().messages.previews
}

/// What a link in a text message says about itself.
async fn preview(State(ui): S, Query(q): Query<LinkQ>) -> Response {
    if !previews_on(&ui) {
        return Json(json!({ "none": true })).into_response();
    }
    ([(header::CACHE_CONTROL, "private, max-age=3600")], Json(crate::preview::preview(&q.url).await)).into_response()
}

async fn preview_img(State(ui): S, Query(q): Query<LinkQ>) -> Response {
    if !previews_on(&ui) {
        return StatusCode::NOT_FOUND.into_response();
    }
    match crate::preview::image(&q.url).await {
        Ok((mime, body)) => ([(header::CONTENT_TYPE, mime), (header::CACHE_CONTROL, "private, max-age=86400".to_string())], body).into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

/// Opens a link from a message in the user's own browser.
async fn open_link(Json(v): Json<Value>) -> Response {
    let url = v.get("url").and_then(Value::as_str).unwrap_or("");
    let ok = url.len() < 4000 && !url.chars().any(char::is_control) && ["http://", "https://", "mailto:"].iter().any(|p| url.len() > p.len() && url[..p.len()].eq_ignore_ascii_case(p));
    if !ok {
        return bad("not a link that can be opened");
    }
    match std::process::Command::new("xdg-open").arg(url).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn() {
        Ok(_) => Json(json!({})).into_response(),
        Err(e) => bad(e),
    }
}

async fn png(path: std::path::PathBuf) -> Response {
    match tokio::fs::read(path).await {
        Ok(b) => ([(header::CONTENT_TYPE, "image/png")], b).into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn appicon(Query(q): Query<HashMap<String, String>>) -> Response {
    png(app::app_icon_path(q.get("pkg").map(String::as_str).unwrap_or(""))).await
}

async fn nicon(Query(q): Query<HashMap<String, String>>) -> Response {
    png(app::large_icon_path(q.get("peer").map(String::as_str).unwrap_or(""), q.get("key").map(String::as_str).unwrap_or(""))).await
}

#[derive(Deserialize)]
struct FileQ {
    peer: String,
    path: String,
    #[serde(default)]
    inline: bool,
}

fn disposition(name: &str, inline: bool) -> String {
    let mut enc = String::new();
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            enc.push(b as char);
        } else {
            enc.push_str(&format!("%{b:02X}"));
        }
    }
    format!("{}; filename*=UTF-8''{}", if inline { "inline" } else { "attachment" }, enc)
}

/// Streams a file from the phone to the browser.
async fn file(State(ui): S, Query(q): Query<FileQ>) -> Response {
    let Some(peer) = ui.app.node.peer(&q.peer) else { return bad("no such device") };
    if let Err(e) = ui.app.gate(&q.peer, "fs.") {
        return bad(e);
    }
    let first = match steady(&peer, &Msg::new("fs.read").with("path", q.path.clone()).with("off", 0u64).with("len", CHUNK as u64), false).await {
        Ok(m) => m,
        Err(e) => return (StatusCode::NOT_FOUND, format!("{e:#}")).into_response(),
    };
    let size = first.u64("size").unwrap_or(0);
    let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(2);
    let path = q.path.clone();
    tokio::spawn(async move {
        let mut off = first.blob.len() as u64;
        let mut done = first.bool("eof").unwrap_or(true) || first.blob.is_empty();
        if tx.send(Ok(first.blob)).await.is_err() {
            return;
        }
        while !done {
            match steady(&peer, &Msg::new("fs.read").with("path", path.clone()).with("off", off).with("len", CHUNK as u64), false).await {
                Ok(m) => {
                    off += m.blob.len() as u64;
                    done = m.bool("eof").unwrap_or(true) || m.blob.is_empty();
                    if tx.send(Ok(m.blob)).await.is_err() {
                        return;
                    }
                }
                Err(e) => {
                    let _ = tx.send(Err(std::io::Error::other(format!("{e:#}")))).await;
                    return;
                }
            }
        }
    });
    let name = q.path.rsplit('/').next().unwrap_or("file").to_string();
    // Inline viewing is for pictures and media only; anything else downloads, so a
    // file from the phone can never run as a page on this origin.
    let lower = name.to_lowercase();
    let media = [("jpg", "image/jpeg"), ("jpeg", "image/jpeg"), ("png", "image/png"), ("gif", "image/gif"), ("webp", "image/webp"), ("mp4", "video/mp4"), ("webm", "video/webm"), ("mp3", "audio/mpeg"), ("m4a", "audio/mp4"), ("ogg", "audio/ogg"), ("pdf", "application/pdf")];
    let mime = lower.rsplit_once('.').and_then(|(_, ext)| media.iter().find(|(e, _)| *e == ext)).map(|(_, m)| *m);
    let inline = q.inline && mime.is_some();
    Response::builder()
        .header(header::CONTENT_TYPE, if inline { mime.unwrap() } else { "application/octet-stream" })
        .header(header::CONTENT_LENGTH, size)
        .header(header::CONTENT_DISPOSITION, disposition(&name, inline))
        .body(Body::from_stream(tokio_stream::wrappers::ReceiverStream::new(rx)))
        .unwrap()
}

/// Streams a browser upload to the phone, a chunk at a time.
async fn upload(State(ui): S, Query(q): Query<FileQ>, body: Body) -> Response {
    let Some(peer) = ui.app.node.peer(&q.peer) else { return bad("no such device") };
    if let Err(e) = ui.app.gate(&q.peer, "fs.") {
        return bad(e);
    }
    let mut stream = body.into_data_stream();
    let mut buf = BytesMut::new();
    let mut off = 0u64;
    let mtime = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let mut ended = false;
    loop {
        while buf.len() < CHUNK && !ended {
            match stream.next().await {
                Some(Ok(b)) => buf.extend_from_slice(&b),
                Some(Err(e)) => return bad(format!("upload interrupted: {e}")),
                None => ended = true,
            }
        }
        let take = buf.len().min(CHUNK);
        let chunk = buf.split_to(take).freeze();
        let last = ended && buf.is_empty();
        let msg = Msg::new("fs.write").with("path", q.path.clone()).with("off", off).with("last", last).with("mtime", mtime).with_blob(chunk);
        if let Err(e) = steady(&peer, &msg, true).await {
            return bad(format!("{e:#}"));
        }
        off += take as u64;
        if last {
            return Json(json!({ "size": off })).into_response();
        }
    }
}

/// Command line: send a local file to the phone.
async fn push(State(ui): S, Json(v): Json<Value>) -> Response {
    let (Some(peer), Some(local), Some(remote)) = (v.get("peer").and_then(Value::as_str), v.get("local").and_then(Value::as_str), v.get("remote").and_then(Value::as_str)) else { return bad("missing peer, local or remote") };
    let Some(p) = ui.app.node.peer(peer) else { return bad("no such device") };
    if let Err(e) = ui.app.gate(peer, "fs.") {
        return bad(e);
    }
    match dragline_core::fs::upload(&p, std::path::Path::new(local), remote, |_, _| {}).await {
        Ok(n) => Json(json!({ "size": n })).into_response(),
        Err(e) => bad(format!("{e:#}")),
    }
}

/// Command line: fetch a file from the phone.
async fn pull(State(ui): S, Json(v): Json<Value>) -> Response {
    let (Some(peer), Some(local), Some(remote)) = (v.get("peer").and_then(Value::as_str), v.get("local").and_then(Value::as_str), v.get("remote").and_then(Value::as_str)) else { return bad("missing peer, local or remote") };
    let Some(p) = ui.app.node.peer(peer) else { return bad("no such device") };
    if let Err(e) = ui.app.gate(peer, "fs.") {
        return bad(e);
    }
    match dragline_core::fs::download(&p, remote, std::path::Path::new(local), |_, _| {}).await {
        Ok(n) => Json(json!({ "size": n })).into_response(),
        Err(e) => bad(format!("{e:#}")),
    }
}

async fn clip(State(ui): S, Json(v): Json<Value>) -> Response {
    let Some(peer) = v.get("peer").and_then(Value::as_str) else { return bad("missing peer") };
    match ui.app.push_clipboard(peer) {
        Ok(()) => Json(json!({})).into_response(),
        Err(e) => bad(e),
    }
}

async fn allow(State(ui): S, Json(v): Json<Value>) -> Response {
    let (Some(peer), Some(feature), Some(value)) = (v.get("peer").and_then(Value::as_str), v.get("feature").and_then(Value::as_str), v.get("value").and_then(Value::as_bool)) else { return bad("missing peer, feature or value") };
    // `dir` picks the half: what the phone may do here ("allow", the default) or what
    // this computer does towards the phone ("send").
    let send = v.get("dir").and_then(Value::as_str) == Some("send");
    if !(if send { &app::SENDS[..] } else { &app::FEATURES[..] }).contains(&feature) {
        return bad("unknown feature");
    }
    ui.app.node.store().update(peer, |r| {
        if send { &mut r.send } else { &mut r.allow }.insert(feature.to_string(), value);
    });
    if !send && feature == "terminal" && !value {
        // Off means off now, not at the next command.
        ui.app.terms.close_all(peer, ui.app.node.peer(peer).as_ref());
    }
    ui.app.tell_info(peer);
    ui.app.emit_peers();
    Json(json!({})).into_response()
}

async fn manual(State(ui): S, Json(v): Json<Value>) -> Response {
    let Some(peer) = v.get("peer").and_then(Value::as_str) else { return bad("missing peer") };
    let hosts: Vec<String> = v.get("hosts").and_then(Value::as_array).map(|a| a.iter().filter_map(|h| h.as_str().map(|s| s.trim().to_string())).filter(|s| !s.is_empty()).collect()).unwrap_or_default();
    ui.app.node.store().update(peer, |r| r.manual = hosts);
    ui.app.node.net_changed();
    ui.app.emit_peers();
    Json(json!({})).into_response()
}

/// Changes settings. Only the keys present are touched.
async fn config(State(ui): S, Json(v): Json<Value>) -> Response {
    {
        let mut cfg = ui.app.cfg.write().unwrap();
        let mut merged = serde_json::to_value(&*cfg).unwrap_or_default();
        merge(&mut merged, &v);
        match serde_json::from_value::<crate::config::Config>(merged) {
            Ok(new) => {
                for s in &new.share {
                    if s.name.is_empty() || s.name.contains('/') || s.name.starts_with('.') {
                        return bad("a shared folder needs a plain name");
                    }
                }
                *cfg = new;
            }
            Err(e) => return bad(e),
        }
    }
    ui.app.save_config();
    ui.app.emit_peers();
    Json(json!({})).into_response()
}

fn merge(into: &mut Value, from: &Value) {
    match (into, from) {
        (Value::Object(a), Value::Object(b)) => {
            for (k, v) in b {
                merge(a.entry(k.clone()).or_insert(Value::Null), v);
            }
        }
        (slot, v) => *slot = v.clone(),
    }
}

async fn ws(State(ui): S, up: WebSocketUpgrade) -> Response {
    up.max_message_size(8 * 1024 * 1024).on_upgrade(move |sock| socket(ui, sock))
}

async fn socket(ui: Arc<Ui>, sock: WebSocket) {
    let (mut tx, mut rx) = sock.split();
    let mut events = ui.app.ui.subscribe();
    let (out_tx, mut out_rx) = mpsc::channel::<Message>(256);
    let _ = out_tx.send(Message::Text(json!({ "ev": "state", "state": ui.app.snapshot() }).to_string().into())).await;

    let writer = tokio::spawn(async move {
        loop {
            let m = tokio::select! {
                m = out_rx.recv() => match m { Some(m) => m, None => break },
                e = events.recv() => match e {
                    Ok(UiEvent::Json(s)) => Message::Text(s.to_string().into()),
                    Ok(UiEvent::Video(b)) => Message::Binary(b),
                    // Fell behind (a stalled tab): skip ahead rather than buffer forever.
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => break,
                },
            };
            if tx.send(m).await.is_err() {
                break;
            }
        }
    });

    // A window that has just been opened by a click on a notification goes to it.
    let wanted = ui.app.focus.lock().unwrap().take().filter(|f| f.2.elapsed() < Duration::from_secs(20));
    if let Some((peer, key, _)) = wanted {
        let _ = out_tx.send(Message::Text(json!({ "ev": "focus", "peer": peer, "notif": key }).to_string().into())).await;
    }
    let mut visible = false;
    let seen = |now: bool, was: &mut bool| {
        use std::sync::atomic::Ordering::Relaxed;
        if now && !*was {
            ui.app.visible.fetch_add(1, Relaxed);
        } else if !now && *was {
            ui.app.visible.fetch_sub(1, Relaxed);
        }
        *was = now;
    };

    while let Some(Ok(m)) = rx.next().await {
        let Message::Text(text) = m else { continue };
        let Ok(v) = serde_json::from_str::<Value>(&text) else { continue };
        match v.get("op").and_then(Value::as_str) {
            Some("vis") => {
                seen(v.get("visible").and_then(Value::as_bool).unwrap_or(false), &mut visible);
                if visible {
                    ui.app.focus.lock().unwrap().take();
                }
            }
            Some("send") => {
                if let (Some(peer), Some(msg)) = (v.get("peer").and_then(Value::as_str), v.get("msg")) {
                    if let (Some(p), Ok(())) = (ui.app.node.peer(peer), ui.app.gate(peer, msg.get("t").and_then(Value::as_str).unwrap_or(""))) {
                        let _ = p.send(&Msg::from_head(msg.clone()), class_of(&v));
                    }
                }
            }
            Some("req") => {
                let (ui, out) = (ui.clone(), out_tx.clone());
                tokio::spawn(async move {
                    let n = v.get("n").cloned().unwrap_or(Value::Null);
                    // A remembered answer goes out at once; the real one follows as
                    // "fresh" if it turns out different.
                    let key = match (v.get("peer").and_then(Value::as_str), v.get("msg")) {
                        (Some(peer), Some(msg)) if app::cacheable(msg) => Some((peer.to_string(), msg.to_string())),
                        _ => None,
                    };
                    let had = key.as_ref().and_then(|k| ui.app.answers.lock().unwrap().get(k).cloned());
                    if let Some(old) = &had {
                        let _ = out.send(Message::Text(json!({ "ev": "reply", "n": n, "msg": old, "cached": true }).to_string().into())).await;
                    }
                    let reply = match do_request(&ui, &v).await {
                        Ok(m) => {
                            let ok = m.head.get("err").is_none();
                            let head = app::strip(m.head);
                            if let (Some(k), true) = (&key, ok) {
                                ui.app.answers.lock().unwrap().insert(k.clone(), head.clone());
                            }
                            match &had {
                                Some(old) if *old == head || !ok => return,
                                Some(_) => json!({ "ev": "fresh", "n": n, "msg": head }),
                                None => json!({ "ev": "reply", "n": n, "msg": head }),
                            }
                        }
                        // The remembered answer stands when the phone cannot be asked.
                        Err(_) if had.is_some() => return,
                        Err(e) => json!({ "ev": "reply", "n": n, "err": e }),
                    };
                    let _ = out.send(Message::Text(reply.to_string().into())).await;
                });
            }
            _ => {}
        }
    }
    seen(false, &mut visible);
    writer.abort();
}
