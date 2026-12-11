//! A scripted stand-in for the phone, for exercising the desktop daemon without one.
//!
//!     cargo run -p dragline-core --example fakephone -- <dir> <host:port> [code]
//!
//! With a code it pairs first. Then it answers the desktop's requests with canned
//! data, posts a notification, and (with `DEMO=1`) drives the pointer, types, copies
//! and watches the desktop's screen cast, printing what it sees.

use dragline_core::node::{Event, Node, NodeConfig};
use dragline_core::{Class, Kind, Msg};
use serde_json::json;
use std::time::Duration;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let dir = std::path::PathBuf::from(args.get(1).expect("dir"));
    let host = args.get(2).expect("host:port").clone();
    let (node, mut events) = Node::start(NodeConfig { dir, name: "Pixel (fake)".into(), kind: Kind::Phone, port: 0, relays: vec![], beacon_always: false, discovery: false, advertise: false }).await?;
    if let Some(code) = args.get(3) {
        let rec = node.pair_with(&host, code).await?;
        println!("paired with {}", rec.name);
    }
    let now = || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
    let phone = |n: &str, t: u64, l: &str| json!({"number": n, "type": t, "custom": "", "label": l});
    let mut people = vec![
        json!({"id": 1, "name": "Maya Lindqvist", "photo": "7", "starred": true, "numbers": ["+4915123456789"], "phones": [phone("+49 151 23456789", 2, "Mobile")], "emails": [{"address": "maya@example.org", "type": 1, "custom": "", "label": "Home"}]}),
        json!({"id": 2, "name": "Dr. Okafor", "photo": "", "starred": false, "numbers": ["+491512345678", "+493055512345"], "phones": [phone("+49 151 2345678", 2, "Mobile"), phone("+49 30 55512345", 3, "Work")], "emails": []}),
        json!({"id": 3, "name": "Jonas Weber", "photo": "", "starred": false, "numbers": ["+4917098765"], "phones": [phone("+4917098765", 2, "Mobile")], "emails": []}),
    ];
    let mut next_person = 10u64;
    let mut frames = 0u64;
    let mut bytes = 0usize;
    while let Some(ev) = events.recv().await {
        match ev {
            Event::PeerUp(id) => {
                println!("up: {:?}", node.peer(&id).unwrap().status().rung);
                let p = node.peer(&id).unwrap();
                p.send(&Msg::new("info").with("name", "Pixel (fake)").with("kind", "phone").with("battery", 82).with("charging", true).with("perms", json!({"sms": "ok", "calls": "ok", "notifications": "ok", "control": "needs-permission"})), Class::RELIABLE)?;
                p.send(&Msg::new("notif.sync").with("keys", json!(["k1", "k2"])), Class::RELIABLE)?;
                p.send(&Msg::new("notif.post").with("key", "k1").with("pkg", "org.signal").with("app", "Signal").with("title", "Maya").with("text", "Are we still on for 7? <b>bring the charger</b>").with("time", now()).with("actions", json!([{"title": "Reply", "reply": true}, {"title": "Mark read", "reply": false}])), Class::RELIABLE)?;
                p.send(&Msg::new("notif.post").with("key", "k2").with("pkg", "com.bank").with("app", "Bank").with("title", "Card payment").with("text", "€12.40 at Bäckerei Schmidt").with("time", now() - 600_000).with("actions", json!([])), Class::RELIABLE)?;
                if std::env::var("DEMO").is_ok() {
                    let p2 = p.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        p2.send(&Msg::new("clip.set").with("text", "copied on the phone ☎"), Class::ttl(60)).ok();
                        p2.send(&Msg::new("in.text").with("text", "typed from phone: ünïcödé\n"), Class::ttl(5)).ok();
                        for _ in 0..20 {
                            p2.send(&Msg::new("in.move").with("dx", 6.0).with("dy", 3.0), Class::Fast).ok();
                            tokio::time::sleep(Duration::from_millis(15)).await;
                        }
                        p2.send(&Msg::new("in.btn").with("b", 0).with("down", true), Class::ttl(3)).ok();
                        p2.send(&Msg::new("in.btn").with("b", 0).with("down", false), Class::ttl(3)).ok();
                        p2.send(&Msg::new("in.scroll").with("dx", 0.0).with("dy", 2.0), Class::Fast).ok();
                        let r = p2.request(Msg::new("screen.start").with("max", 1280).with("fps", 30).with("codecs", json!(["avc"])), Duration::from_secs(20)).await;
                        println!("screen.start -> {:?}", r.map(|m| m.head));
                        let l = p2.request(Msg::new("fs.list").with("path", "/"), Duration::from_secs(5)).await;
                        println!("fs.list / -> {:?}", l.map(|m| m.head["entries"].as_array().map(|a| a.iter().map(|e| e["name"].clone()).collect::<Vec<_>>())));
                        p2.send(&Msg::new("call.state").with("state", "ringing").with("number", "+49 151 2345678").with("name", "Dr. Okafor"), Class::RELIABLE).ok();
                        tokio::time::sleep(Duration::from_secs(4)).await;
                        p2.send(&Msg::new("call.state").with("state", "idle"), Class::RELIABLE).ok();
                    });
                }
            }
            Event::PeerDown(_) => println!("down"),
            Event::Msg { peer, msg } => {
                let p = node.peer(&peer).unwrap();
                let t = msg.t().to_string();
                match t.as_str() {
                    "v" => {
                        frames += 1;
                        bytes += msg.blob.len();
                        if frames % 30 == 1 {
                            println!("video: {frames} frames, {bytes} bytes, key={}", msg.bool("k").unwrap_or(false));
                        }
                    }
                    "clip.set" => println!("clipboard from desktop: {:?}", msg.str("text")),
                    "sms.threads" => {
                        p.send(&msg.reply().with("threads", json!([
                            {"id": 1, "addrs": ["+4915123456789"], "names": ["Maya Lindqvist"], "snippet": "Are we still on for 7?", "date": now() - 120_000, "read": false, "count": 14},
                            {"id": 2, "addrs": ["+14155550137"], "names": [null], "snippet": "Your parcel is out for delivery", "date": now() - 7_200_000, "read": true, "count": 3},
                            {"id": 3, "addrs": ["+4917098765", "+4916011122"], "names": ["Jonas", "Ana"], "snippet": "Ana: photos from Saturday!", "date": now() - 90_000_000, "read": true, "count": 52}
                        ])), Class::ttl(30))?;
                    }
                    "sms.messages" => {
                        let th = msg.u64("thread").unwrap_or(1);
                        let base = now() - 3_600_000;
                        let list = if msg.u64("before").is_some() { json!([]) } else { json!([
                            {"id": 10, "kind": "sms", "thread": th, "from": "+4915123456789", "out": false, "body": "Hey! Did you get the tickets?", "date": base, "read": true},
                            {"id": 11, "kind": "sms", "thread": th, "from": "", "out": true, "body": "Yes, two for Friday. Row 12.", "date": base + 60_000, "read": true, "status": "sent"},
                            {"id": 12, "kind": "sms", "thread": th, "from": "+4915123456789", "out": false, "body": "Perfect 🎉\nAre we still on for 7?", "date": base + 3_300_000, "read": false},
                            {"id": 13, "kind": "mms", "thread": th, "from": "+4915123456789", "out": false, "body": "The view from the balcony", "date": base + 3_350_000, "read": false, "parts": [{"id": "1", "mime": "image/bmp", "name": "balcony.bmp"}, {"id": "2", "mime": "text/x-vcard", "name": "Venue.vcf"}, {"id": "3", "mime": "audio/amr", "name": ""}]},
                            {"id": 14, "kind": "sms", "thread": th, "from": "+4915123456789", "out": false, "body": std::env::var("LINK_TEXT").unwrap_or_else(|_| "Directions are here: https://example.org/venue (door code 4412).".into()), "date": base + 3_400_000, "read": false}
                        ]) };
                        p.send(&msg.reply().with("messages", list), Class::ttl(30))?;
                    }
                    "sms.send" => {
                        println!("sms.send to {} body {:?}", msg.head["to"], msg.str("body"));
                        p.send(&msg.reply(), Class::ttl(30))?;
                        let (p2, cid, body, to) = (p.clone(), msg.str("cid").unwrap_or("").to_string(), msg.str("body").unwrap_or("").to_string(), msg.head["to"][0].clone());
                        tokio::spawn(async move {
                            tokio::time::sleep(Duration::from_millis(900)).await;
                            p2.send(&Msg::new("sms.status").with("cid", cid).with("status", "sent"), Class::RELIABLE).ok();
                            let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
                            p2.send(&Msg::new("sms.event").with("message", json!({"id": t, "kind": "sms", "thread": 1, "from": "", "to": to, "out": true, "body": body, "date": t, "read": true, "status": "sent"})), Class::RELIABLE).ok();
                        });
                    }
                    "contacts.list" => p.send(&msg.reply().with("contacts", json!(people)).with("editable", true), Class::ttl(30))?,
                    "contacts.photo" if msg.u64("contact") == Some(1) => p.send(&msg.reply().with("mime", "image/bmp").with_blob(bmp(96, 96, 3)), Class::ttl(30))?,
                    "contacts.photo" => p.send(&msg.reply_err("failed", "No photo"), Class::ttl(30))?,
                    "contacts.save" => {
                        println!("contacts.save {}", msg.head);
                        let id = msg.u64("contact").unwrap_or_else(|| { next_person += 1; next_person });
                        let label = |t: u64| match t { 1 => "Home", 2 => "Mobile", 3 => "Work", _ => "Other" };
                        let phones: Vec<_> = msg.head["phones"].as_array().cloned().unwrap_or_default().into_iter().map(|mut p| { p["label"] = json!(label(p["type"].as_u64().unwrap_or(7))); p }).collect();
                        let emails: Vec<_> = msg.head["emails"].as_array().cloned().unwrap_or_default().into_iter().map(|mut p| { p["label"] = json!(label(p["type"].as_u64().unwrap_or(3))); p }).collect();
                        let numbers: Vec<_> = phones.iter().map(|p| json!(p["number"].as_str().unwrap_or("").replace(' ', ""))).collect();
                        let person = json!({"id": id, "name": msg.str("name").unwrap_or(""), "photo": "", "starred": false, "numbers": numbers, "phones": phones, "emails": emails});
                        people.retain(|c| c["id"].as_u64() != Some(id));
                        people.push(person);
                        people.sort_by_key(|c| c["name"].as_str().unwrap_or("").to_lowercase());
                        p.send(&msg.reply().with("contact", id), Class::ttl(30))?;
                    }
                    "contacts.delete" => {
                        println!("contacts.delete {}", msg.head);
                        people.retain(|c| c["id"].as_u64() != msg.u64("contact"));
                        p.send(&msg.reply(), Class::ttl(30))?;
                    }
                    "sms.part" => match msg.str("part") {
                        Some("1") => p.send(&msg.reply().with("mime", "image/bmp").with_blob(bmp(320, 200, 1)), Class::ttl(30))?,
                        Some("2") => p.send(&msg.reply().with("mime", "text/x-vcard").with_blob(b"BEGIN:VCARD\nVERSION:3.0\nFN:Venue\nTEL:+493055500\nEND:VCARD\n".to_vec()), Class::ttl(30))?,
                        _ => p.send(&msg.reply().with("mime", "audio/amr").with_blob(b"#!AMR\n".to_vec()), Class::ttl(30))?,
                    },
                    "call.log" => p.send(&msg.reply().with("calls", json!([
                        {"number": "+49 151 2345678", "name": "Dr. Okafor", "type": "missed", "date": now() - 1_800_000, "duration": 0},
                        {"number": "+4915123456789", "name": "Maya Lindqvist", "type": "out", "date": now() - 86_400_000, "duration": 754},
                        {"number": "+14155550137", "name": "", "type": "in", "date": now() - 190_000_000, "duration": 62}
                    ])), Class::ttl(30))?,
                    "fs.list" => p.send(&msg.reply().with("path", msg.str("path").unwrap_or("/")).with("writable", msg.str("path") != Some("/")).with("entries", if msg.str("path") == Some("/") { json!([{"name": "Phone", "dir": true, "size": 0, "mtime": 0, "root": true}]) } else { json!([{"name": "DCIM", "dir": true, "size": 0, "mtime": 1780000000}, {"name": "Download", "dir": true, "size": 0, "mtime": 1780000000}, {"name": "boarding-pass.pdf", "dir": false, "size": 184_233, "mtime": 1781000000}, {"name": "voice memo 12.m4a", "dir": false, "size": 2_400_112, "mtime": 1781500000}]) }), Class::ttl(30))?,
                    "notif.icon" => p.send(&msg.reply_err("failed", "no icon"), Class::ttl(30))?,
                    _ if msg.head.get("id").is_some() && !t.ends_with(".ok") && !t.ends_with(".err") => {
                        println!("request {}", msg.head);
                        p.send(&msg.reply(), Class::ttl(30))?;
                    }
                    _ => println!("msg {}", msg.head),
                }
            }
            other => println!("{other:?}"),
        }
    }
    Ok(())
}

/// A small picture made of arithmetic, as an uncompressed BMP.
fn bmp(w: u32, h: u32, tint: u32) -> Vec<u8> {
    let row = (w * 3).div_ceil(4) * 4;
    let size = 54 + row * h;
    let mut out = Vec::with_capacity(size as usize);
    out.extend_from_slice(b"BM");
    for v in [size, 0, 54, 40, w, h] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out.extend_from_slice(&[1, 0, 24, 0]);
    for v in [0u32, row * h, 2835, 2835, 0, 0] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    for y in 0..h {
        for x in 0..w {
            let sky = (255 * y / h) as u8;
            let sun = ((x as i32 - w as i32 / 2).pow(2) + (y as i32 - h as i32 * 2 / 3).pow(2)) < (h as i32 / 5).pow(2);
            out.extend_from_slice(&if sun { [90, 200, 250] } else { [(200 / tint) as u8 + sky / 5, 90 + sky / 2, 40 + sky / 3] });
        }
        out.extend(std::iter::repeat_n(0u8, (row - w * 3) as usize));
    }
    out
}
