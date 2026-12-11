//! The paired-device list, kept in `peers.json` and rewritten atomically.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Desktop,
    Phone,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SeenAddr {
    pub ip: String,
    pub port: u16,
    /// Unix seconds when the peer last reported it.
    #[serde(default)]
    pub seen: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PeerRecord {
    pub id: String,
    pub name: String,
    pub kind: Kind,
    /// Hex X25519 public key. This, not the name or address, is who the peer is.
    pub key: String,
    /// Addresses the peer said it has, newest first.
    #[serde(default)]
    pub addrs: Vec<SeenAddr>,
    /// `host:port` entries the user typed (a port forward, a DNS name).
    #[serde(default)]
    pub manual: Vec<String>,
    /// Relays the peer waits on.
    #[serde(default)]
    pub relays: Vec<String>,
    #[serde(default)]
    pub paired_at: u64,
    /// What this device lets the peer do. Missing keys mean the feature's default.
    #[serde(default)]
    pub allow: BTreeMap<String, bool>,
    /// What this device will do towards the peer, by feature; absent means the
    /// feature's default. The other half of every direction: something flows A → B
    /// only when A's `send` and B's `allow` both say so.
    #[serde(default)]
    pub send: BTreeMap<String, bool>,
}

impl PeerRecord {
    pub fn public(&self) -> Option<[u8; 32]> {
        let raw = hex::decode(&self.key).ok()?;
        raw.try_into().ok()
    }
}

pub struct Store {
    path: PathBuf,
    peers: Mutex<Vec<PeerRecord>>,
}

impl Store {
    pub fn open(dir: &Path) -> Result<Store> {
        let path = dir.join("peers.json");
        let peers = match std::fs::read(&path) {
            Ok(raw) => serde_json::from_slice(&raw).unwrap_or_else(|e| {
                // Keep the unreadable file for inspection rather than overwrite it.
                let _ = std::fs::rename(&path, dir.join("peers.json.corrupt"));
                tracing::error!("peers.json unreadable ({e}); moved aside");
                Vec::new()
            }),
            Err(_) => Vec::new(),
        };
        Ok(Store { path, peers: Mutex::new(peers) })
    }

    pub fn all(&self) -> Vec<PeerRecord> {
        self.peers.lock().unwrap().clone()
    }

    pub fn get(&self, id: &str) -> Option<PeerRecord> {
        self.peers.lock().unwrap().iter().find(|p| p.id == id).cloned()
    }

    pub fn by_key(&self, key: &[u8]) -> Option<PeerRecord> {
        let k = hex::encode(key);
        self.peers.lock().unwrap().iter().find(|p| p.key == k).cloned()
    }

    pub fn put(&self, rec: PeerRecord) {
        let mut g = self.peers.lock().unwrap();
        match g.iter_mut().find(|p| p.id == rec.id) {
            Some(slot) => *slot = rec,
            None => g.push(rec),
        }
        self.save(&g);
    }

    pub fn update(&self, id: &str, f: impl FnOnce(&mut PeerRecord)) -> Option<PeerRecord> {
        let mut g = self.peers.lock().unwrap();
        let rec = g.iter_mut().find(|p| p.id == id)?;
        f(rec);
        let out = rec.clone();
        self.save(&g);
        Some(out)
    }

    pub fn remove(&self, id: &str) -> bool {
        let mut g = self.peers.lock().unwrap();
        let n = g.len();
        g.retain(|p| p.id != id);
        let changed = g.len() != n;
        if changed {
            self.save(&g);
        }
        changed
    }

    fn save(&self, peers: &[PeerRecord]) {
        match serde_json::to_vec_pretty(peers) {
            Ok(raw) => {
                if let Err(e) = write_private(&self.path, &raw) {
                    tracing::error!("saving peers.json: {e}");
                }
            }
            Err(e) => tracing::error!("encoding peers.json: {e}"),
        }
    }
}

/// Writes a file readable only by its owner, via a temp file and rename so a crash
/// never leaves half a file.
pub fn write_private(path: &Path, data: &[u8]) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

pub fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}
