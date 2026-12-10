//! The file service. Both ends run the same code: each exposes named roots, and each
//! can list, fetch, send, rename and delete inside the other's roots.
//!
//! Transfers are pull-based and resumable. The receiver of a download asks for one
//! chunk at a time by offset; if the link drops it waits for the session to come back
//! and asks for the same offset again, on whatever rung that turns out to be.

use crate::msg::{Class, Msg};
use crate::session::{Peer, SendError};
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

pub const CHUNK: usize = 1024 * 1024;
const PART: &str = ".dragline-part";

#[derive(Clone, Debug)]
pub struct Root {
    pub name: String,
    pub path: PathBuf,
    pub writable: bool,
}

#[derive(Clone, Default)]
pub struct FsServer {
    pub roots: Vec<Root>,
}

struct Resolved {
    path: PathBuf,
    writable: bool,
}

impl FsServer {
    /// Maps `/RootName/a/b` to a real path, refusing anything that leaves the root,
    /// whether by `..` or through a symlink.
    fn resolve(&self, vpath: &str) -> Result<Resolved> {
        let mut parts = vpath.split('/').filter(|p| !p.is_empty());
        let root_name = parts.next().ok_or_else(|| anyhow!("no folder named"))?;
        let root = self.roots.iter().find(|r| r.name == root_name).ok_or_else(|| anyhow!("no such folder: {root_name}"))?;
        let mut path = root.path.clone();
        for p in parts {
            match Path::new(p).components().next() {
                Some(Component::Normal(_)) if !p.contains('\0') => path.push(p),
                _ => bail!("bad path"),
            }
        }
        let base = root.path.canonicalize().with_context(|| format!("{} is missing", root.path.display()))?;
        // The deepest ancestor that exists must still be inside the root.
        let mut probe = path.as_path();
        let real = loop {
            match probe.canonicalize() {
                Ok(c) => break c,
                Err(_) => probe = probe.parent().ok_or_else(|| anyhow!("bad path"))?,
            }
        };
        if !real.starts_with(&base) {
            bail!("path leaves the shared folder");
        }
        Ok(Resolved { path, writable: root.writable })
    }

    /// Handles one `fs.*` request and sends the reply itself.
    pub async fn handle(&self, peer: &Peer, msg: Msg) {
        let reply = match self.dispatch(&msg).await {
            Ok(r) => r,
            Err(e) => msg.reply_err("fs", format!("{e:#}")),
        };
        if msg.t() == "fs.read" && reply.err().is_none() {
            let _ = peer.send_bulk(&reply).await;
        } else {
            let _ = peer.send(&reply, Class::ttl(30));
        }
    }

    async fn dispatch(&self, msg: &Msg) -> Result<Msg> {
        let path = msg.str("path").unwrap_or("/");
        match msg.t() {
            "fs.list" => {
                if path.trim_matches('/').is_empty() {
                    let entries: Vec<Value> = self.roots.iter().map(|r| json!({ "name": r.name, "dir": true, "size": 0, "mtime": 0, "root": true, "ro": !r.writable })).collect();
                    return Ok(msg.reply().with("path", "/").with("entries", entries).with("writable", false));
                }
                let r = self.resolve(path)?;
                let mut rd = tokio::fs::read_dir(&r.path).await.with_context(|| format!("opening {path}"))?;
                let mut entries = Vec::new();
                while let Some(e) = rd.next_entry().await? {
                    let name = e.file_name().to_string_lossy().to_string();
                    if name.ends_with(PART) {
                        continue;
                    }
                    // Follow links so a linked folder opens as a folder; a dangling one still shows.
                    let meta = match tokio::fs::metadata(e.path()).await {
                        Ok(m) => m,
                        Err(_) => match e.metadata().await {
                            Ok(m) => m,
                            Err(_) => continue,
                        },
                    };
                    entries.push(json!({ "name": name, "dir": meta.is_dir(), "size": meta.len(), "mtime": mtime(&meta) }));
                    if entries.len() >= 20_000 {
                        break;
                    }
                }
                Ok(msg.reply().with("path", path).with("entries", entries).with("writable", r.writable))
            }
            "fs.stat" => {
                let r = self.resolve(path)?;
                let meta = tokio::fs::metadata(&r.path).await.with_context(|| format!("{path} not found"))?;
                Ok(msg.reply().with("dir", meta.is_dir()).with("size", meta.len()).with("mtime", mtime(&meta)))
            }
            "fs.read" => {
                let r = self.resolve(path)?;
                let off = msg.u64("off").unwrap_or(0);
                let len = (msg.u64("len").unwrap_or(CHUNK as u64) as usize).min(CHUNK);
                let mut f = tokio::fs::File::open(&r.path).await.with_context(|| format!("opening {path}"))?;
                let meta = f.metadata().await?;
                if meta.is_dir() {
                    bail!("{path} is a folder");
                }
                f.seek(std::io::SeekFrom::Start(off)).await?;
                let mut buf = vec![0u8; len];
                let mut n = 0;
                while n < len {
                    let k = f.read(&mut buf[n..]).await?;
                    if k == 0 {
                        break;
                    }
                    n += k;
                }
                buf.truncate(n);
                Ok(msg.reply().with("off", off).with("size", meta.len()).with("mtime", mtime(&meta)).with("eof", off + n as u64 >= meta.len()).with_blob(buf))
            }
            "fs.write" => {
                let r = self.resolve(path)?;
                if !r.writable {
                    bail!("this folder is read-only");
                }
                let off = msg.u64("off").unwrap_or(0);
                let part = part_path(&r.path);
                let mut opts = tokio::fs::OpenOptions::new();
                opts.write(true).create(true);
                if off == 0 {
                    opts.truncate(true);
                }
                let mut f = opts.open(&part).await.with_context(|| format!("creating {path}"))?;
                f.seek(std::io::SeekFrom::Start(off)).await?;
                f.write_all(&msg.blob).await?;
                if msg.bool("last").unwrap_or(false) {
                    f.set_len(off + msg.blob.len() as u64).await?;
                    f.sync_all().await?;
                    drop(f);
                    if let Some(mt) = msg.u64("mtime") {
                        let _ = set_mtime(&part, mt);
                    }
                    tokio::fs::rename(&part, &r.path).await?;
                } else {
                    f.flush().await?;
                }
                Ok(msg.reply().with("off", off + msg.blob.len() as u64))
            }
            "fs.mkdir" => {
                let r = self.resolve(path)?;
                if !r.writable {
                    bail!("this folder is read-only");
                }
                tokio::fs::create_dir_all(&r.path).await?;
                Ok(msg.reply())
            }
            "fs.remove" => {
                let r = self.resolve(path)?;
                if !r.writable {
                    bail!("this folder is read-only");
                }
                if path.trim_matches('/').split('/').count() < 2 {
                    bail!("a shared folder itself cannot be deleted");
                }
                let meta = tokio::fs::symlink_metadata(&r.path).await?;
                if meta.is_dir() {
                    tokio::fs::remove_dir_all(&r.path).await?;
                } else {
                    tokio::fs::remove_file(&r.path).await?;
                }
                Ok(msg.reply())
            }
            "fs.rename" => {
                let from = self.resolve(path)?;
                let to = self.resolve(msg.str("to").ok_or_else(|| anyhow!("missing destination"))?)?;
                if !from.writable || !to.writable {
                    bail!("this folder is read-only");
                }
                if tokio::fs::symlink_metadata(&to.path).await.is_ok() {
                    bail!("something with that name already exists");
                }
                tokio::fs::rename(&from.path, &to.path).await?;
                Ok(msg.reply())
            }
            other => bail!("unknown request {other}"),
        }
    }
}

fn part_path(p: &Path) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(PART);
    PathBuf::from(s)
}

fn mtime(meta: &std::fs::Metadata) -> u64 {
    meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0)
}

fn set_mtime(path: &Path, secs: u64) -> std::io::Result<()> {
    let f = std::fs::OpenOptions::new().write(true).open(path)?;
    f.set_modified(UNIX_EPOCH + Duration::from_secs(secs))
}

/// How long a transfer waits for a dropped session to return before giving up.
const STALL_LIMIT: Duration = Duration::from_secs(600);

/// One request, retried across reconnects until `STALL_LIMIT` passes without progress.
pub async fn steady(peer: &Peer, msg: &Msg, bulk: bool) -> Result<Msg> {
    let started = std::time::Instant::now();
    loop {
        let r = if bulk { peer.request_bulk(msg.clone(), Duration::from_secs(30)).await } else { peer.request(msg.clone(), Duration::from_secs(30)).await };
        match r {
            Ok(m) => {
                if let Some(_e) = m.err() {
                    bail!("{}", m.str("detail").unwrap_or("refused"));
                }
                return Ok(m);
            }
            Err(SendError::Closed) => bail!("device is no longer paired"),
            Err(SendError::TooLarge) => bail!("chunk too large"),
            Err(_) => {
                if started.elapsed() > STALL_LIMIT {
                    bail!("connection did not come back");
                }
                // Wait for the session, then ask again from the same offset.
                let mut w = peer.watch();
                let _ = tokio::time::timeout(Duration::from_secs(20), async {
                    while !w.borrow().up {
                        if w.changed().await.is_err() {
                            break;
                        }
                    }
                })
                .await;
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    }
}

/// Fetches `remote` (a path in the peer's roots) into `local`. Returns the size.
pub async fn download(peer: &Peer, remote: &str, local: &Path, mut progress: impl FnMut(u64, u64)) -> Result<u64> {
    let part = part_path(local);
    if let Some(dir) = local.parent() {
        tokio::fs::create_dir_all(dir).await.ok();
    }
    let mut f = tokio::fs::File::create(&part).await.with_context(|| format!("creating {}", part.display()))?;
    let mut off = 0u64;
    let mut stamp: Option<(u64, u64)> = None;
    let result: Result<u64> = async {
        loop {
            let m = steady(peer, &Msg::new("fs.read").with("path", remote).with("off", off).with("len", CHUNK as u64), false).await?;
            let size = m.u64("size").unwrap_or(0);
            let mt = m.u64("mtime").unwrap_or(0);
            match stamp {
                None => stamp = Some((size, mt)),
                Some(s) if s != (size, mt) => bail!("the file changed while it was being copied"),
                _ => {}
            }
            f.write_all(&m.blob).await?;
            off += m.blob.len() as u64;
            progress(off, size);
            if m.bool("eof").unwrap_or(true) || m.blob.is_empty() {
                f.sync_all().await?;
                if mt > 0 {
                    let _ = set_mtime(&part, mt);
                }
                return Ok(off);
            }
        }
    }
    .await;
    drop(f);
    match result {
        Ok(n) => {
            tokio::fs::rename(&part, local).await?;
            Ok(n)
        }
        Err(e) => {
            let _ = tokio::fs::remove_file(&part).await;
            Err(e)
        }
    }
}

/// Sends `local` to `remote` (a path in the peer's writable roots). Returns the size.
pub async fn upload(peer: &Peer, local: &Path, remote: &str, mut progress: impl FnMut(u64, u64)) -> Result<u64> {
    let mut f = tokio::fs::File::open(local).await.with_context(|| format!("opening {}", local.display()))?;
    let meta = f.metadata().await?;
    let size = meta.len();
    let mt = mtime(&meta);
    let mut off = 0u64;
    let mut buf = vec![0u8; CHUNK];
    loop {
        let mut n = 0;
        while n < CHUNK {
            let k = f.read(&mut buf[n..]).await?;
            if k == 0 {
                break;
            }
            n += k;
        }
        let last = off + n as u64 >= size || n == 0;
        let msg = Msg::new("fs.write").with("path", remote).with("off", off).with("last", last).with("mtime", mt).with_blob(buf[..n].to_vec());
        steady(peer, &msg, true).await?;
        off += n as u64;
        progress(off, size);
        if last {
            return Ok(off);
        }
    }
}
