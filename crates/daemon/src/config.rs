//! `~/.config/dragline/config.toml`. Everything has a default; the file is only
//! written when a setting is changed from the web UI or the command line.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// The name other devices see.
    pub name: String,
    /// TCP port for device links.
    pub port: u16,
    /// Loopback port for the web UI and the command line.
    pub ui_port: u16,
    /// Relays (`host:port` or `host:port#token`) for when no direct path exists.
    pub relays: Vec<String>,
    /// Announce this computer on the local network.
    pub discovery: bool,
    /// Where files sent from the phone land.
    pub downloads: String,
    /// Folders the phone may browse.
    pub share: Vec<Share>,
    pub keyboard: Keyboard,
    pub screen: Screen,
    pub notifications: Notifications,
    pub messages: Messages,
    /// Open Dragline in its own window (needs a Chromium-family browser) instead of
    /// a tab in the default browser.
    pub window: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Share {
    pub name: String,
    pub path: String,
    #[serde(default = "yes")]
    pub writable: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Keyboard {
    /// XKB layout the phone's key presses are interpreted with.
    pub layout: String,
    pub variant: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Screen {
    /// Which output to cast; empty means the first.
    pub output: String,
    pub fps: u32,
    pub bitrate_kbps: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Notifications {
    /// Show the phone's notifications as desktop notifications.
    pub show: bool,
    /// Android package names never shown here.
    pub muted: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Messages {
    /// Fetch a title and picture for links in text messages. The linked site sees
    /// this computer's address, as it would if the phone previewed the link.
    pub previews: bool,
}
impl Default for Messages {
    fn default() -> Self {
        Messages { previews: true }
    }
}

fn yes() -> bool {
    true
}

impl Default for Keyboard {
    fn default() -> Self {
        Keyboard { layout: std::env::var("XKB_DEFAULT_LAYOUT").ok().and_then(|l| l.split(',').next().map(str::to_string)).filter(|l| !l.is_empty()).unwrap_or_else(|| "us".into()), variant: String::new() }
    }
}
impl Default for Screen {
    fn default() -> Self {
        Screen { output: String::new(), fps: 30, bitrate_kbps: 6000 }
    }
}
impl Default for Notifications {
    fn default() -> Self {
        Notifications { show: true, muted: Vec::new() }
    }
}

impl Default for Config {
    fn default() -> Self {
        // The usual user folders that exist; the whole home directory is not shared
        // unless the user adds it.
        let home = home();
        let mut share = Vec::new();
        for name in ["Downloads", "Documents", "Pictures", "Music", "Videos"] {
            if home.join(name).is_dir() {
                share.push(Share { name: name.to_string(), path: format!("~/{name}"), writable: true });
            }
        }
        Config {
            name: hostname(),
            port: dragline_core::DEFAULT_PORT,
            ui_port: 47130,
            relays: Vec::new(),
            discovery: true,
            downloads: "~/Downloads".into(),
            share,
            keyboard: Keyboard::default(),
            screen: Screen::default(),
            notifications: Notifications::default(),
            messages: Messages::default(),
            window: true,
        }
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Config> {
        match std::fs::read_to_string(path) {
            Ok(text) => toml::from_str(&text).with_context(|| format!("reading {}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let text = toml::to_string_pretty(self)?;
        dragline_core::store::write_private(path, text.as_bytes())
    }

    pub fn roots(&self) -> Vec<dragline_core::fs::Root> {
        self.share.iter().map(|s| dragline_core::fs::Root { name: s.name.clone(), path: expand(&s.path), writable: s.writable }).collect()
    }
}

pub fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

pub fn expand(p: &str) -> PathBuf {
    match p.strip_prefix("~/") {
        Some(rest) => home().join(rest),
        None if p == "~" => home(),
        None => PathBuf::from(p),
    }
}

pub fn config_dir() -> PathBuf {
    if let Ok(d) = std::env::var("DRAGLINE_DIR") {
        return PathBuf::from(d);
    }
    std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".config")).join("dragline")
}

pub fn cache_dir() -> PathBuf {
    if let Ok(d) = std::env::var("DRAGLINE_DIR") {
        return PathBuf::from(d).join("cache");
    }
    std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".cache")).join("dragline")
}

pub fn hostname() -> String {
    std::fs::read_to_string("/etc/hostname").ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).unwrap_or_else(|| "computer".into())
}
