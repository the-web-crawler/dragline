//! Terminals a phone opens on this computer.
//!
//! Each one is a shell on a pseudo-terminal, run as the user the daemon runs as. That
//! is everything this account can do, so it is off unless the user turns it on for a
//! particular phone, and every opening is announced on this desktop.
//!
//! Output is sent in order on the reliable lane, so nothing is lost when the link
//! changes. The phone acknowledges what it has drawn; a command that prints without
//! end is paused at [`WINDOW`] unacknowledged bytes instead of filling memory.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use dragline_core::msg::{Class, Msg};
use dragline_core::session::Peer;
use portable_pty::{native_pty_system, CommandBuilder, MasterPty, PtySize};

/// Unacknowledged output a terminal may have on its way to the phone.
const WINDOW: u64 = 1024 * 1024;
/// A terminal nobody has drawn, typed into or kept for this long is closed.
const IDLE: Duration = Duration::from_secs(30 * 60);
const PER_PEER: usize = 8;

struct Flow {
    acked: Mutex<u64>,
    moved: Condvar,
    closed: AtomicBool,
}

struct Term {
    master: Box<dyn MasterPty + Send>,
    input: mpsc::Sender<Vec<u8>>,
    killer: Box<dyn portable_pty::ChildKiller + Send + Sync>,
    flow: Arc<Flow>,
    last: Instant,
}

impl Term {
    fn end(mut self) {
        self.flow.closed.store(true, Ordering::Relaxed);
        self.flow.moved.notify_all();
        let _ = self.killer.kill();
    }
}

#[derive(Default)]
pub struct Terms {
    open: Mutex<HashMap<(String, u64), Term>>,
    next: AtomicU64,
}

fn size(msg: &Msg) -> PtySize {
    PtySize { cols: msg.u64("cols").unwrap_or(80).clamp(2, 1000) as u16, rows: msg.u64("rows").unwrap_or(24).clamp(2, 1000) as u16, pixel_width: 0, pixel_height: 0 }
}

impl Terms {
    /// How many terminals this phone has open.
    pub fn count(&self, peer: &str) -> usize {
        self.open.lock().unwrap().keys().filter(|k| k.0 == peer).count()
    }

    /// Starts a shell for `peer` and returns the terminal's number.
    pub fn open(self: &Arc<Self>, peer_id: &str, peer: Peer, msg: &Msg) -> Result<u64, String> {
        if self.count(peer_id) >= PER_PEER {
            return Err(format!("This phone already has {PER_PEER} terminals open here. Close one first."));
        }
        let pair = native_pty_system().openpty(size(msg)).map_err(|e| format!("This computer could not make a terminal: {e}"))?;
        let shell = std::env::var("SHELL").ok().filter(|s| std::path::Path::new(s).exists()).unwrap_or_else(|| "/bin/sh".into());
        let mut cmd = CommandBuilder::new(&shell);
        // A login shell: the daemon's own environment (a systemd user service) is bare.
        cmd.arg("-l");
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        cmd.env("DRAGLINE_TERMINAL", "1");
        if let Some(home) = std::env::var_os("HOME") {
            cmd.cwd(home);
        }
        let mut child = pair.slave.spawn_command(cmd).map_err(|e| format!("This computer could not start {shell}: {e}"))?;
        drop(pair.slave);
        let killer = child.clone_killer();
        let mut reader = pair.master.try_clone_reader().map_err(|e| e.to_string())?;
        let mut writer = pair.master.take_writer().map_err(|e| e.to_string())?;
        let term = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let flow = Arc::new(Flow { acked: Mutex::new(0), moved: Condvar::new(), closed: AtomicBool::new(false) });

        // Keystrokes: a shell that is not reading must not hold up the rest of the daemon.
        let (input, keys) = mpsc::channel::<Vec<u8>>();
        std::thread::spawn(move || {
            while let Ok(bytes) = keys.recv() {
                if writer.write_all(&bytes).and_then(|_| writer.flush()).is_err() {
                    break;
                }
            }
        });

        // Output, and the end of the shell.
        let (me, key, f) = (self.clone(), (peer_id.to_string(), term), flow.clone());
        std::thread::spawn(move || {
            let mut buf = vec![0u8; 16 * 1024];
            let mut sent = 0u64;
            loop {
                let n = match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => n,
                };
                sent += n as u64;
                if peer.send(&Msg::new("term.out").with("term", term).with("n", sent).with_blob(buf[..n].to_vec()), Class::RELIABLE).is_err() {
                    break;
                }
                let mut acked = f.acked.lock().unwrap();
                while sent.saturating_sub(*acked) > WINDOW && !f.closed.load(Ordering::Relaxed) {
                    acked = f.moved.wait_timeout(acked, Duration::from_secs(5)).unwrap().0;
                }
                if f.closed.load(Ordering::Relaxed) {
                    break;
                }
            }
            let code = child.wait().ok().map(|s| s.exit_code());
            // Only a terminal that ended by itself is news; one the phone closed is already gone.
            if let Some(t) = me.open.lock().unwrap().remove(&key) {
                let _ = peer.send(&Msg::new("term.end").with("term", term).with("code", code), Class::ttl(600));
                t.end();
            }
        });

        self.open.lock().unwrap().insert((peer_id.to_string(), term), Term { master: pair.master, input, killer, flow, last: Instant::now() });
        Ok(term)
    }

    /// Everything about a terminal after it was opened. Returns the terminals the
    /// message was about that are not open (this daemon was restarted, say), so the
    /// phone can be told instead of typing into nothing.
    pub fn handle(&self, peer_id: &str, msg: &Msg) -> Vec<u64> {
        let mut g = self.open.lock().unwrap();
        if msg.t() == "term.keep" {
            let ids: Vec<u64> = msg.head["terms"].as_array().map(|a| a.iter().filter_map(|v| v.as_u64()).collect()).unwrap_or_default();
            let mut gone = Vec::new();
            for id in ids {
                match g.get_mut(&(peer_id.to_string(), id)) {
                    Some(t) => t.last = Instant::now(),
                    None => gone.push(id),
                }
            }
            return gone;
        }
        let Some(term) = msg.u64("term") else { return Vec::new() };
        let key = (peer_id.to_string(), term);
        if msg.t() == "term.close" {
            if let Some(t) = g.remove(&key) {
                t.end();
            }
            return Vec::new();
        }
        let Some(t) = g.get_mut(&key) else { return vec![term] };
        t.last = Instant::now();
        match msg.t() {
            "term.in" => {
                let _ = t.input.send(msg.blob.to_vec());
            }
            "term.size" => {
                let _ = t.master.resize(size(msg));
            }
            "term.ack" => {
                let mut a = t.flow.acked.lock().unwrap();
                *a = (*a).max(msg.u64("n").unwrap_or(0));
                t.flow.moved.notify_all();
            }
            _ => {}
        }
        Vec::new()
    }

    /// Ends every terminal of one phone (it was unpaired, or the switch was turned off).
    pub fn close_all(&self, peer_id: &str, tell: Option<&Peer>) {
        let mut g = self.open.lock().unwrap();
        let keys: Vec<(String, u64)> = g.keys().filter(|k| k.0 == peer_id).cloned().collect();
        for k in keys {
            if let Some(t) = g.remove(&k) {
                if let Some(p) = tell {
                    let _ = p.send(&Msg::new("term.end").with("term", k.1).with("why", "The terminal was switched off on the computer."), Class::ttl(600));
                }
                t.end();
            }
        }
    }

    /// Closes terminals nobody is using any more (the phone's app was killed, say).
    pub fn reap(&self) {
        let mut g = self.open.lock().unwrap();
        let old: Vec<(String, u64)> = g.iter().filter(|(_, t)| t.last.elapsed() > IDLE).map(|(k, _)| k.clone()).collect();
        for k in old {
            if let Some(t) = g.remove(&k) {
                tracing::info!("terminal {} of {} closed after {} minutes unused", k.1, k.0, IDLE.as_secs() / 60);
                t.end();
            }
        }
    }
}
