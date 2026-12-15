//! The command line. Every command is a request to the running daemon's local API,
//! authorised by the token file only this user can read.

use crate::config;
use crate::Cmd;
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::time::Duration;

fn creds() -> Result<(u16, String)> {
    let dir = config::config_dir();
    let cfg = config::Config::load(&dir.join("config.toml"))?;
    let token = std::fs::read_to_string(dir.join("ui-token")).map(|t| t.trim().to_string()).map_err(|_| anyhow!("Dragline has not been started yet. Run `dragline daemon`, or `dragline service install`."))?;
    Ok((cfg.ui_port, token))
}

fn api(method: &str, path: &str, body: Option<&Value>) -> Result<Value> {
    let (port, token) = creds()?;
    api_at(port, &token, method, path, body)
}

/// A small HTTP/1.1 client: one request to 127.0.0.1, read to the end.
pub fn api_at(port: u16, token: &str, method: &str, path: &str, body: Option<&Value>) -> Result<Value> {
    let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).map_err(|_| anyhow!("The Dragline daemon is not running. Start it with `dragline daemon`, or `systemctl --user start dragline`."))?;
    s.set_read_timeout(Some(Duration::from_secs(900)))?;
    let payload = body.map(|b| b.to_string()).unwrap_or_default();
    let req = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}", payload.len());
    s.write_all(req.as_bytes())?;
    let mut raw = Vec::new();
    s.read_to_end(&mut raw)?;
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").ok_or_else(|| anyhow!("bad reply from the daemon"))?;
    let head = String::from_utf8_lossy(&raw[..split]).to_string();
    let mut body = raw[split + 4..].to_vec();
    if head.to_lowercase().contains("transfer-encoding: chunked") {
        body = dechunk(&body);
    }
    let status: u16 = head.split_whitespace().nth(1).and_then(|s| s.parse().ok()).unwrap_or(0);
    let v: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({ "err": String::from_utf8_lossy(&body).to_string() }));
    if status != 200 {
        bail!("{}", v.get("err").and_then(Value::as_str).unwrap_or("request failed"));
    }
    Ok(v)
}

fn dechunk(mut b: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(nl) = b.windows(2).position(|w| w == b"\r\n") {
        let Ok(n) = usize::from_str_radix(String::from_utf8_lossy(&b[..nl]).trim(), 16) else { break };
        if n == 0 || b.len() < nl + 2 + n {
            break;
        }
        out.extend_from_slice(&b[nl + 2..nl + 2 + n]);
        b = &b[(nl + 2 + n + 2).min(b.len())..];
    }
    out
}

/// Picks the device a command means: the one named, or the only one there is.
fn device(state: &Value, want: Option<&str>) -> Result<(String, String)> {
    let peers = state["peers"].as_array().cloned().unwrap_or_default();
    if peers.is_empty() {
        bail!("No phone is paired yet. Run `dragline pair`.");
    }
    let pick = |p: &Value| (p["id"].as_str().unwrap_or("").to_string(), p["name"].as_str().unwrap_or("").to_string());
    match want {
        Some(w) => {
            let w = w.to_lowercase();
            let hits: Vec<&Value> = peers.iter().filter(|p| p["id"].as_str().unwrap_or("").starts_with(&w) || p["name"].as_str().unwrap_or("").to_lowercase().contains(&w)).collect();
            match hits.len() {
                1 => Ok(pick(hits[0])),
                0 => bail!("No paired device matches \"{w}\"."),
                _ => bail!("More than one device matches \"{w}\"; use more of the name."),
            }
        }
        None => {
            let up: Vec<&Value> = peers.iter().filter(|p| p["up"] == true).collect();
            match (peers.len(), up.len()) {
                (1, _) => Ok(pick(&peers[0])),
                (_, 1) => Ok(pick(up[0])),
                _ => bail!("Several devices are paired; name one (see `dragline status`)."),
            }
        }
    }
}

fn request(peer: &str, msg: Value, timeout_ms: u64) -> Result<Value> {
    let v = api("POST", "/api/request", Some(&json!({ "peer": peer, "msg": msg, "timeout": timeout_ms })))?;
    let m = v["msg"].clone();
    if let Some(e) = m.get("err").and_then(Value::as_str) {
        bail!("{}", m.get("detail").and_then(Value::as_str).filter(|d| !d.is_empty()).unwrap_or(e));
    }
    Ok(m)
}

fn size(n: u64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < 4 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", U[i])
    }
}

fn link_text(p: &Value) -> String {
    if p["up"] != true {
        return "not connected".into();
    }
    let l = &p["link"];
    let via = match l["rung"].as_str().unwrap_or("") {
        "usb" => "USB",
        "lan" => "local network",
        "tailscale" => "Tailscale",
        "public" => "direct address",
        "relay" => "relay",
        other => other,
    };
    match l["rtt_ms"].as_u64() {
        Some(ms) => format!("connected over {via}, {ms} ms"),
        None => format!("connected over {via}"),
    }
}

pub fn run(cmd: Cmd) -> Result<()> {
    match cmd {
        Cmd::Daemon => unreachable!(),
        Cmd::Pair => {
            let v = api("POST", "/api/pair", Some(&json!({ "ttl": 120 })))?;
            let before: Vec<String> = api("GET", "/api/state", None)?["peers"].as_array().map(|a| a.iter().filter_map(|p| p["id"].as_str().map(str::to_string)).collect()).unwrap_or_default();
            println!("On the phone, open Dragline, tap Pair, choose this computer and enter:\n\n    {}\n\nThe code works once and expires in two minutes.", v["code"].as_str().unwrap_or("?"));
            for _ in 0..125 {
                std::thread::sleep(Duration::from_secs(1));
                let st = api("GET", "/api/state", None)?;
                if let Some(p) = st["peers"].as_array().and_then(|a| a.iter().find(|p| !before.iter().any(|b| Some(b.as_str()) == p["id"].as_str()))) {
                    println!("Paired with {}.", p["name"].as_str().unwrap_or("the phone"));
                    return Ok(());
                }
                if st["pairing"].is_null() {
                    bail!("The code expired or a wrong code was entered. Run `dragline pair` for a new one.");
                }
            }
            bail!("The code expired.")
        }
        Cmd::Open => {
            let v = api("POST", "/api/login", Some(&json!({})))?;
            let url = v["url"].as_str().context("no url")?;
            let window = api("GET", "/api/state", None).ok().and_then(|s| s["config"]["window"].as_bool()).unwrap_or(true);
            if !launch(url, window) {
                println!("Open this within a minute:\n{url}");
            }
            Ok(())
        }
        Cmd::Status { json } => {
            let st = api("GET", "/api/state", None)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&st)?);
                return Ok(());
            }
            println!("{} · {} · port {}", st["me"]["name"].as_str().unwrap_or(""), st["me"]["fingerprint"].as_str().unwrap_or(""), st["me"]["port"]);
            let peers = st["peers"].as_array().cloned().unwrap_or_default();
            if peers.is_empty() {
                println!("No phone is paired yet. Run `dragline pair`.");
            }
            for p in peers {
                let battery = p["battery"].as_i64().map(|b| format!(", battery {b}%{}", if p["charging"] == true { " (charging)" } else { "" })).unwrap_or_default();
                let build = p["info"]["build"].as_str().map(|b| format!(", app built {b}")).unwrap_or_default();
                println!("{}: {}{}{}", p["name"].as_str().unwrap_or("?"), link_text(&p), battery, build);
            }
            Ok(())
        }
        Cmd::Unpair { device: d } => {
            let (id, name) = device(&api("GET", "/api/state", None)?, Some(&d))?;
            api("POST", "/api/unpair", Some(&json!({ "peer": id })))?;
            println!("Forgot {name}.");
            Ok(())
        }
        Cmd::Link { url, device: d } => {
            if !(url.starts_with("https://") || url.starts_with("http://")) {
                bail!("Only http and https links can be sent.");
            }
            let (id, name) = device(&api("GET", "/api/state", None)?, d.as_deref())?;
            api("POST", "/api/send", Some(&json!({ "peer": id, "msg": { "t": "share", "url": url }, "ttl": 300 })))?;
            println!("Sent to {name}.");
            Ok(())
        }
        Cmd::Ring { device: d, stop } => {
            let (id, name) = device(&api("GET", "/api/state", None)?, d.as_deref())?;
            api("POST", "/api/send", Some(&json!({ "peer": id, "msg": { "t": "ring", "on": !stop }, "ttl": 30 })))?;
            println!("{}", if stop { format!("Asked {name} to stop ringing.") } else { format!("Ringing {name}. `dragline ring --stop` to stop.") });
            Ok(())
        }
        Cmd::Clip { device: d } => {
            let (id, name) = device(&api("GET", "/api/state", None)?, d.as_deref())?;
            api("POST", "/api/clip", Some(&json!({ "peer": id })))?;
            println!("Clipboard sent to {name}.");
            Ok(())
        }
        Cmd::Sms { number, text, device: d } => {
            if text.is_empty() {
                bail!("Nothing to send: give the message after the number.");
            }
            let (id, name) = device(&api("GET", "/api/state", None)?, d.as_deref())?;
            let cid = format!("cli-{:x}", rand::random::<u64>());
            request(&id, json!({ "t": "sms.send", "to": [number], "body": text.join(" "), "cid": cid }), 60_000)?;
            println!("Handed to {name} to send.");
            Ok(())
        }
        Cmd::Send { files, to, device: d } => {
            if files.is_empty() {
                bail!("Name at least one file.");
            }
            let (id, name) = device(&api("GET", "/api/state", None)?, d.as_deref())?;
            for f in files {
                let abs = std::fs::canonicalize(&f).with_context(|| format!("{} not found", f.display()))?;
                let fname = abs.file_name().context("not a file")?.to_string_lossy().to_string();
                let v = api("POST", "/api/push", Some(&json!({ "peer": id, "local": abs, "remote": format!("{}/{}", to.trim_end_matches('/'), fname) })))?;
                println!("{fname} → {name}:{to} ({})", size(v["size"].as_u64().unwrap_or(0)));
            }
            Ok(())
        }
        Cmd::Get { remote, local, device: d } => {
            let (id, _) = device(&api("GET", "/api/state", None)?, d.as_deref())?;
            let fname = remote.rsplit('/').next().unwrap_or("file").to_string();
            let local = match local {
                Some(l) if l.is_dir() => l.join(&fname),
                Some(l) => l,
                None => std::env::current_dir()?.join(&fname),
            };
            let abs = if local.is_absolute() { local } else { std::env::current_dir()?.join(local) };
            let v = api("POST", "/api/pull", Some(&json!({ "peer": id, "local": abs, "remote": remote })))?;
            println!("{} ({})", abs.display(), size(v["size"].as_u64().unwrap_or(0)));
            Ok(())
        }
        Cmd::Ls { path, device: d } => {
            let (id, _) = device(&api("GET", "/api/state", None)?, d.as_deref())?;
            let m = request(&id, json!({ "t": "fs.list", "path": path }), 20_000)?;
            let mut entries = m["entries"].as_array().cloned().unwrap_or_default();
            entries.sort_by_key(|e| (e["dir"] != true, e["name"].as_str().unwrap_or("").to_lowercase()));
            for e in entries {
                if e["dir"] == true {
                    println!("{:>10}  {}/", "", e["name"].as_str().unwrap_or(""));
                } else {
                    println!("{:>10}  {}", size(e["size"].as_u64().unwrap_or(0)), e["name"].as_str().unwrap_or(""));
                }
            }
            Ok(())
        }
        Cmd::Waybar => {
            // Never fails: a bar module must always get a line.
            let out = match api("GET", "/api/state", None) {
                Err(_) => json!({ "text": "", "class": "stopped", "tooltip": "Dragline is not running" }),
                Ok(st) => {
                    let peers = st["peers"].as_array().cloned().unwrap_or_default();
                    let up: Vec<&Value> = peers.iter().filter(|p| p["up"] == true).collect();
                    let tip: Vec<String> = peers.iter().map(|p| format!("{}: {}{}", p["name"].as_str().unwrap_or("?"), link_text(p), p["battery"].as_i64().map(|b| format!(", {b}%")).unwrap_or_default())).collect();
                    let text = match up.first() {
                        Some(p) => p["battery"].as_i64().map(|b| format!(" {b}%")).unwrap_or_else(|| "".into()),
                        None => "".into(),
                    };
                    let class = if peers.is_empty() { "unpaired" } else if up.is_empty() { "disconnected" } else { up[0]["link"]["rung"].as_str().unwrap_or("connected") };
                    json!({ "text": text, "class": class, "tooltip": if tip.is_empty() { "No phone paired".to_string() } else { tip.join("\n") } })
                }
            };
            println!("{out}");
            Ok(())
        }
        Cmd::Usb => {
            let st = api("GET", "/api/state", None)?;
            let port = st["me"]["port"].as_u64().unwrap_or(dragline_core::DEFAULT_PORT as u64);
            let out = std::process::Command::new("adb").args(["reverse", &format!("tcp:{}", dragline_core::USB_PORT), &format!("tcp:{port}")]).output().map_err(|_| anyhow!("adb was not found. Install Android platform-tools and turn on USB debugging on the phone."))?;
            if !out.status.success() {
                bail!("adb: {}", String::from_utf8_lossy(&out.stderr).trim());
            }
            println!("USB link ready. The phone will prefer it within a few seconds; it lasts until the cable is unplugged.");
            Ok(())
        }
        Cmd::Service { action } => service(&action),
    }
}

fn service(action: &str) -> Result<()> {
    let exe = std::env::current_exe()?;
    // Started with the login session rather than the graphical one: plenty of
    // compositors (sway, Hyprland) never announce a graphical session to systemd.
    // The daemon waits for the compositor by itself.
    let unit = format!("[Unit]\nDescription=Dragline: phone and computer, connected\nAfter=network-online.target\n\n[Service]\nExecStart={} daemon\nRestart=on-failure\nRestartSec=2\n\n[Install]\nWantedBy=default.target\n", exe.display());
    let desktop = format!("[Desktop Entry]\nType=Application\nName=Dragline\nGenericName=Phone link\nComment=Messages, calls, notifications, files and screen of your phone\nExec={} open\nIcon=dragline\nTerminal=false\nCategories=Network;Utility;\nKeywords=phone;android;sms;clipboard;notifications;\nStartupNotify=false\n", exe.display());
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from).context("HOME is not set")?;
    let data = std::env::var_os("XDG_DATA_HOME").map(std::path::PathBuf::from).unwrap_or_else(|| home.join(".local/share"));
    let path = std::env::var_os("XDG_CONFIG_HOME").map(std::path::PathBuf::from).unwrap_or_else(|| home.join(".config")).join("systemd/user/dragline.service");
    let entry = data.join("applications/dragline.desktop");
    let icon = data.join("icons/hicolor/scalable/apps/dragline.svg");
    let systemctl = |args: &[&str]| std::process::Command::new("systemctl").arg("--user").args(args).status().map(|s| s.success()).unwrap_or(false);
    // The .deb brings its own unit, launcher entry and icon; only the unit needs enabling.
    let packaged = exe == std::path::Path::new("/usr/bin/dragline") && std::path::Path::new("/usr/lib/systemd/user/dragline.service").exists();
    match action {
        "print" => print!("{unit}"),
        "install" if packaged => {
            // Copies left by an earlier install from source would win over the package's.
            for p in [&path, &entry, &icon] {
                let _ = std::fs::remove_file(p);
            }
            systemctl(&["daemon-reload"]);
            systemctl(&["reenable", "dragline.service"]);
            if systemctl(&["restart", "dragline.service"]) {
                println!("Started. Dragline now starts when you log in and shows in the tray.\nLogs: journalctl --user -u dragline -f");
            } else {
                println!("Could not start it. Try: systemctl --user enable --now dragline");
            }
        }
        "install" => {
            for (p, text) in [(&path, unit.as_str()), (&entry, desktop.as_str()), (&icon, include_str!("../web/icon.svg"))] {
                std::fs::create_dir_all(p.parent().unwrap())?;
                std::fs::write(p, text)?;
            }
            let _ = std::process::Command::new("update-desktop-database").arg(entry.parent().unwrap()).status();
            systemctl(&["daemon-reload"]);
            // `reenable` moves an older install to the new start-up target.
            systemctl(&["reenable", "dragline.service"]);
            if systemctl(&["restart", "dragline.service"]) {
                println!("Installed and started. Dragline now starts when you log in, shows in the tray, and is in your app launcher.\nLogs: journalctl --user -u dragline -f");
            } else {
                println!("Wrote {}. Start it with: systemctl --user enable --now dragline", path.display());
            }
        }
        _ => {
            systemctl(&["disable", "--now", "dragline.service"]);
            for p in [&path, &entry, &icon] {
                let _ = std::fs::remove_file(p);
            }
            systemctl(&["daemon-reload"]);
            println!("Removed the service and launcher entry. Pairings and settings are kept in {}.", config::config_dir().display());
        }
    }
    Ok(())
}

/// The desktop session's variables that this process lacks. The daemon is usually
/// started by the service manager before the compositor is up, so it has no display of
/// its own to hand to a window it opens; the session publishes them to the service
/// manager later, and failing that the compositor's socket can be found by looking.
fn session_env() -> Vec<(String, String)> {
    const NAMES: [&str; 6] = ["WAYLAND_DISPLAY", "DISPLAY", "XAUTHORITY", "SWAYSOCK", "XDG_CURRENT_DESKTOP", "XDG_SESSION_TYPE"];
    let missing: Vec<&str> = NAMES.iter().copied().filter(|n| std::env::var_os(n).is_none()).collect();
    let mut found: Vec<(String, String)> = Vec::new();
    if missing.is_empty() {
        return found;
    }
    if let Ok(out) = std::process::Command::new("systemctl").args(["--user", "show-environment"]).output() {
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            match line.split_once('=') {
                // Values with unusual characters come shell-quoted; none of these should be.
                Some((k, v)) if missing.contains(&k) && !v.is_empty() && !v.starts_with("$'") => found.push((k.into(), v.into())),
                _ => {}
            }
        }
    }
    if missing.contains(&"WAYLAND_DISPLAY") && !found.iter().any(|(k, _)| k == "WAYLAND_DISPLAY") {
        if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR") {
            let mut names: Vec<String> = std::fs::read_dir(&dir).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.starts_with("wayland-") && !n.ends_with(".lock")).collect();
            names.sort();
            if let Some(n) = names.into_iter().find(|n| std::os::unix::net::UnixStream::connect(std::path::Path::new(&dir).join(n)).is_ok()) {
                found.push(("WAYLAND_DISPLAY".into(), n));
            }
        }
    }
    found
}

/// Opens `url` in Dragline's own window when a Chromium-family browser is installed
/// (and `window` is on), otherwise in the default browser. The window has its own
/// browser profile under the config directory, so it keeps its login and nothing else.
pub fn launch(url: &str, window: bool) -> bool {
    use std::process::{Command, Stdio};
    let session = session_env();
    let quiet = |c: &mut Command| c.envs(session.iter().map(|(k, v)| (k, v))).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().is_ok();
    if window {
        let profile = config::config_dir().join("window");
        for bin in ["google-chrome-stable", "google-chrome", "chromium", "chromium-browser", "brave-browser", "microsoft-edge-stable", "vivaldi-stable"] {
            let found = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).any(|d| d.join(bin).is_file())).unwrap_or(false);
            if found && quiet(Command::new(bin).arg(format!("--app={url}")).arg(format!("--user-data-dir={}", profile.display())).args(["--class=dragline", "--no-first-run", "--no-default-browser-check"])) {
                return true;
            }
        }
    }
    quiet(Command::new("xdg-open").arg(url))
}
