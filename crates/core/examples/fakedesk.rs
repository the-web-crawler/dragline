//! A scriptable stand-in for the desktop, for exercising a phone by hand or from a test
//! script. It pairs, prints every message it receives, serves a folder, and can play an
//! H.264 file as if it were a screen.
//!
//!   cargo run -p dragline-core --example fakedesk -- <state-dir> <port> [shared-dir] [video.h264]
//!
//! Commands on stdin, one per line:
//!   pair                      show a pairing code
//!   peers                     list paired devices and their link
//!   send <class> <json>       class: reliable | fast | media
//!   req <json>                send a request, print the reply
//!   save <file> <json>        send a request, write the reply's blob to <file>
//!   blob <file> <json>        send a request whose blob is <file>'s contents
//!   unpair                    forget every device
//!
//! Output lines: `MSG <head> blob=<n>`, `REPLY <head> blob=<n>`, `EVENT ...`, `VIDEO frames=<n> bytes=<n> keys=<n>`.

use dragline_core::fs::{FsServer, Root};
use dragline_core::node::{Event, Node, NodeConfig};
use dragline_core::{Class, Kind, Msg};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};

/// Splits an Annex B stream into access units: parameter sets stay with the slice that follows.
fn access_units(data: &[u8]) -> Vec<(bool, Vec<u8>)> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && (data[i + 2] == 1 || (i + 3 < data.len() && data[i + 2] == 0 && data[i + 3] == 1)) {
            let hdr = if data[i + 2] == 1 { 3 } else { 4 };
            starts.push((i, i + hdr));
            i += hdr;
        } else {
            i += 1;
        }
    }
    let mut out = Vec::new();
    let mut cur = Vec::new();
    let mut key = false;
    for (n, (s, body)) in starts.iter().enumerate() {
        let end = starts.get(n + 1).map(|x| x.0).unwrap_or(data.len());
        let ty = data.get(*body).map(|b| b & 0x1f).unwrap_or(0);
        cur.extend_from_slice(&data[*s..end]);
        if ty == 5 {
            key = true;
        }
        if ty == 1 || ty == 5 {
            out.push((key, std::mem::take(&mut cur)));
            key = false;
        }
    }
    out
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let dir = PathBuf::from(args.next().expect("state dir"));
    let port: u16 = args.next().and_then(|p| p.parse().ok()).unwrap_or(47200);
    let shared = args.next().map(PathBuf::from);
    let video = args.next().map(|p| std::fs::read(p).expect("video file")).map(|d| Arc::new(access_units(&d)));

    let cfg = NodeConfig { dir, name: "fakedesk".into(), kind: Kind::Desktop, port, relays: vec![], beacon_always: false, discovery: false, advertise: true };
    let (node, mut events) = Node::start(cfg).await?;
    println!("READY id={} port={}", node.id(), node.port());
    let fs = FsServer { roots: shared.map(|p| vec![Root { name: "Dragline".into(), path: p, writable: true }]).unwrap_or_default() };
    let frames = Arc::new(AtomicU64::new(0));
    let bytes = Arc::new(AtomicU64::new(0));
    let keys = Arc::new(AtomicU64::new(0));
    let playing = Arc::new(AtomicBool::new(false));
    let dump = std::env::var("FAKEDESK_DUMP").ok();

    let n2 = node.clone();
    let (f2, b2, k2) = (frames.clone(), bytes.clone(), keys.clone());
    tokio::spawn(async move {
        while let Some(ev) = events.recv().await {
            match ev {
                Event::Msg { peer, msg } => {
                    let t = msg.t().to_string();
                    if t == "v" {
                        let n = f2.fetch_add(1, Ordering::Relaxed) + 1;
                        b2.fetch_add(msg.blob.len() as u64, Ordering::Relaxed);
                        if msg.bool("k") == Some(true) {
                            k2.fetch_add(1, Ordering::Relaxed);
                        }
                        if let Some(path) = &dump {
                            use std::io::Write;
                            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
                                let _ = f.write_all(&msg.blob);
                            }
                        }
                        if n % 30 == 1 {
                            println!("VIDEO frames={} bytes={} keys={}", n, b2.load(Ordering::Relaxed), k2.load(Ordering::Relaxed));
                        }
                        continue;
                    }
                    if t.starts_with("fs.") && !t.ends_with(".ok") && !t.ends_with(".err") {
                        println!("MSG {} blob={}", msg.head, msg.blob.len());
                        let (s, p) = (fs.clone(), n2.peer(&peer).unwrap());
                        tokio::spawn(async move { s.handle(&p, msg).await });
                        continue;
                    }
                    if t != "in.move" && t != "in.abs" {
                        println!("MSG {} blob={}", msg.head, msg.blob.len());
                    } else {
                        println!("MSG {}", msg.head);
                    }
                    let p = n2.peer(&peer).unwrap();
                    match t.as_str() {
                        "screen.start" => match &video {
                            Some(aus) => {
                                let _ = p.send(&msg.reply().with("w", 1280).with("h", 720).with("codec", "avc").with("outputs", serde_json::json!(["FAKE-1", "FAKE-2"])), Class::RELIABLE);
                                if !playing.swap(true, Ordering::Relaxed) {
                                    let (aus, playing, p) = (aus.clone(), playing.clone(), p.clone());
                                    tokio::spawn(async move {
                                        let mut ts = 0u64;
                                        let mut need_key = true;
                                        'outer: loop {
                                            for (key, au) in aus.iter() {
                                                if !playing.load(Ordering::Relaxed) {
                                                    break 'outer;
                                                }
                                                if need_key && !key {
                                                    continue;
                                                }
                                                need_key = p.send(&Msg::new("v").with("k", *key).with("ts", ts).with_blob(au.clone()), Class::Media).is_err();
                                                ts += 33_333;
                                                tokio::time::sleep(Duration::from_millis(33)).await;
                                            }
                                        }
                                    });
                                }
                            }
                            None => {
                                let _ = p.send(&msg.reply_err("unsupported", "fakedesk was started without a video file"), Class::RELIABLE);
                            }
                        },
                        "screen.stop" => playing.store(false, Ordering::Relaxed),
                        _ => {}
                    }
                }
                other => println!("EVENT {other:?}"),
            }
        }
    });

    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Some(line) = lines.next_line().await? {
        let line = line.trim();
        let (cmd, rest) = line.split_once(' ').unwrap_or((line, ""));
        let first = node.peers().first().map(|p| p.id.clone());
        match cmd {
            "pair" => println!("CODE {}", node.pair_offer(Duration::from_secs(300))),
            "peers" => println!("PEERS {}", serde_json::to_string(&node.peers())?),
            "unpair" => {
                for p in node.peers() {
                    node.unpair(&p.id);
                }
            }
            "send" | "req" | "save" | "blob" => {
                let Some(peer) = first.and_then(|id| node.peer(&id)) else {
                    println!("ERR no peer");
                    continue;
                };
                let (arg, json) = if cmd == "req" { ("", rest) } else { rest.split_once(' ').unwrap_or((rest, "{}")) };
                let head: serde_json::Value = match serde_json::from_str(json) {
                    Ok(v) => v,
                    Err(e) => {
                        println!("ERR bad json: {e}");
                        continue;
                    }
                };
                let mut msg = Msg::from_head(head);
                if cmd == "blob" {
                    msg = msg.with_blob(std::fs::read(arg).unwrap_or_default());
                }
                if cmd == "send" {
                    let class = match arg {
                        "fast" => Class::Fast,
                        "media" => Class::Media,
                        _ => Class::RELIABLE,
                    };
                    println!("SENT {:?}", peer.send(&msg, class));
                    continue;
                }
                let save = (cmd == "save").then(|| arg.to_string());
                tokio::spawn(async move {
                    match peer.request(msg, Duration::from_secs(90)).await {
                        Ok(r) => {
                            if let Some(path) = save {
                                let _ = std::fs::write(&path, &r.blob);
                            }
                            println!("REPLY {} blob={}", r.head, r.blob.len());
                        }
                        Err(e) => println!("REPLY-ERR {e}"),
                    }
                });
            }
            "" => {}
            other => println!("ERR unknown command {other}"),
        }
    }
    Ok(())
}
