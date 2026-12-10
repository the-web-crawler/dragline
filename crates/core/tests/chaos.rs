//! End-to-end tests of the part that matters most: the session survives links dying,
//! freezing and changing rung, and reliable messages arrive exactly once, in order.

use dragline_core::fs::{self, FsServer, Root};
use dragline_core::node::{Event, Node, NodeConfig};
use dragline_core::session::Mode;
use dragline_core::{Class, Kind, Msg};
use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

/// A TCP proxy that can cut every connection, refuse new ones, or silently stop
/// carrying bytes (the nasty case: a path that is up but dead).
struct Proxy {
    addr: SocketAddr,
    conns: Arc<Mutex<Vec<JoinHandle<()>>>>,
    refuse: Arc<AtomicBool>,
    frozen: Arc<AtomicBool>,
    accepted: Arc<AtomicUsize>,
}

impl Proxy {
    async fn start(upstream: SocketAddr) -> Proxy {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let conns: Arc<Mutex<Vec<JoinHandle<()>>>> = Arc::default();
        let refuse = Arc::new(AtomicBool::new(false));
        let frozen = Arc::new(AtomicBool::new(false));
        let accepted = Arc::new(AtomicUsize::new(0));
        let (c, r, f, a) = (conns.clone(), refuse.clone(), frozen.clone(), accepted.clone());
        tokio::spawn(async move {
            loop {
                let Ok((down, _)) = l.accept().await else { return };
                if r.load(Ordering::Relaxed) {
                    drop(down);
                    continue;
                }
                a.fetch_add(1, Ordering::Relaxed);
                let f = f.clone();
                let h = tokio::spawn(async move {
                    let Ok(up) = TcpStream::connect(upstream).await else { return };
                    let (mut dr, mut dw) = down.into_split();
                    let (mut ur, mut uw) = up.into_split();
                    async fn pipe(r: &mut (impl AsyncReadExt + Unpin), w: &mut (impl AsyncWriteExt + Unpin), frozen: Arc<AtomicBool>) {
                        let mut buf = vec![0u8; 16 * 1024];
                        loop {
                            while frozen.load(Ordering::Relaxed) {
                                tokio::time::sleep(Duration::from_millis(20)).await;
                            }
                            let Ok(n) = r.read(&mut buf).await else { return };
                            if n == 0 {
                                return;
                            }
                            while frozen.load(Ordering::Relaxed) {
                                tokio::time::sleep(Duration::from_millis(20)).await;
                            }
                            if w.write_all(&buf[..n]).await.is_err() {
                                return;
                            }
                        }
                    }
                    tokio::select! {
                        _ = pipe(&mut dr, &mut uw, f.clone()) => {}
                        _ = pipe(&mut ur, &mut dw, f.clone()) => {}
                    }
                });
                c.lock().unwrap().push(h);
            }
        });
        Proxy { addr, conns, refuse, frozen, accepted }
    }
    fn cut(&self) {
        for h in self.conns.lock().unwrap().drain(..) {
            h.abort();
        }
    }
}

struct Side {
    node: Node,
    events: mpsc::Receiver<Event>,
    _dir: tempfile::TempDir,
}

async fn node(name: &str, kind: Kind, relays: Vec<String>) -> Side {
    let dir = tempfile::tempdir().unwrap();
    node_in(dir, name, kind, relays).await
}

async fn node_in(dir: tempfile::TempDir, name: &str, kind: Kind, relays: Vec<String>) -> Side {
    let cfg = NodeConfig { dir: dir.path().to_path_buf(), name: name.into(), kind, port: free_port().await, relays, beacon_always: false, discovery: false, advertise: false };
    let (node, events) = Node::start(cfg).await.unwrap();
    Side { node, events, _dir: dir }
}

async fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap().port()
}

/// Pairs `phone` with `desk`, then points the phone's only route at `via`.
async fn pair(desk: &Side, phone: &Side, via: Option<SocketAddr>) -> (String, String) {
    let code = desk.node.pair_offer(Duration::from_secs(30));
    let rec = phone.node.pair_with(&format!("127.0.0.1:{}", desk.node.port()), &code).await.unwrap();
    assert_eq!(rec.id, desk.node.id());
    if let Some(via) = via {
        phone.node.store().update(&rec.id, |r| {
            r.addrs.clear();
            r.manual = vec![via.to_string()];
        });
    } else {
        phone.node.store().update(&rec.id, |r| r.addrs.clear());
    }
    (desk.node.id(), phone.node.id())
}

async fn wait_up(node: &Node, id: &str, secs: u64) {
    let peer = node.peer(id).expect("peer");
    tokio::time::timeout(Duration::from_secs(secs), async {
        let mut w = peer.watch();
        while !w.borrow().up {
            w.changed().await.unwrap();
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{} never connected to {id}", node.name()));
}

async fn wait_down(node: &Node, id: &str, secs: u64) {
    let peer = node.peer(id).expect("peer");
    tokio::time::timeout(Duration::from_secs(secs), async {
        let mut w = peer.watch();
        while w.borrow().up {
            w.changed().await.unwrap();
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{} never noticed {id} was gone", node.name()));
}

/// Collects the `n` field of every `seq` message until `count` have arrived.
async fn collect(events: &mut mpsc::Receiver<Event>, count: usize, secs: u64) -> Vec<u64> {
    let mut got = Vec::new();
    let r = tokio::time::timeout(Duration::from_secs(secs), async {
        while got.len() < count {
            match events.recv().await {
                Some(Event::Msg { msg, .. }) if msg.t() == "seq" => got.push(msg.u64("n").unwrap()),
                Some(_) => {}
                None => break,
            }
        }
    })
    .await;
    if r.is_err() {
        panic!("only {} of {count} messages arrived", got.len());
    }
    got
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pair_talk_and_request() {
    let mut desk = node("desk", Kind::Desktop, vec![]).await;
    let mut phone = node("phone", Kind::Phone, vec![]).await;
    let proxy = Proxy::start(format!("127.0.0.1:{}", desk.node.port()).parse().unwrap()).await;
    let (did, pid) = pair(&desk, &phone, Some(proxy.addr)).await;
    wait_up(&phone.node, &did, 10).await;
    wait_up(&desk.node, &pid, 10).await;

    phone.node.peer(&did).unwrap().send(&Msg::new("seq").with("n", 7u64).with_blob(vec![1u8; 200_000]), Class::RELIABLE).unwrap();
    loop {
        if let Some(Event::Msg { msg, peer }) = desk.events.recv().await {
            if msg.t() == "seq" {
                assert_eq!(peer, pid);
                assert_eq!(msg.blob.len(), 200_000);
                break;
            }
        }
    }

    // A request and its reply.
    let dp = desk.node.peer(&pid).unwrap();
    let ask = tokio::spawn(async move { dp.request(Msg::new("ask").with("q", 2), Duration::from_secs(5)).await });
    loop {
        if let Some(Event::Msg { msg, .. }) = phone.events.recv().await {
            if msg.t() == "ask" {
                phone.node.peer(&did).unwrap().send(&msg.reply().with("a", 4), Class::RELIABLE).unwrap();
                break;
            }
        }
    }
    let reply = ask.await.unwrap().unwrap();
    assert_eq!(reply.t(), "ask.ok");
    assert_eq!(reply.u64("a"), Some(4));

    // Fast and media classes arrive too.
    let pp = phone.node.peer(&did).unwrap();
    pp.send(&Msg::new("seq").with("n", 1u64), Class::Fast).unwrap();
    pp.send(&Msg::new("seq").with("n", 2u64).with_blob(vec![0u8; 300_000]), Class::Media).unwrap();
    let mut got = collect(&mut desk.events, 2, 5).await;
    got.sort();
    assert_eq!(got, vec![1, 2]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wrong_code_burns_the_offer() {
    let desk = node("desk", Kind::Desktop, vec![]).await;
    let phone = node("phone", Kind::Phone, vec![]).await;
    let code = desk.node.pair_offer(Duration::from_secs(30));
    let target = format!("127.0.0.1:{}", desk.node.port());
    let wrong = if code == "0000-0000" { "1111-1111" } else { "0000-0000" };
    assert!(phone.node.pair_with(&target, wrong).await.is_err());
    // The right code no longer works either: one guess per code.
    assert!(phone.node.pair_with(&target, &code).await.is_err());
    assert!(desk.node.peers().is_empty() && phone.node.peers().is_empty());
    // A fresh code does.
    let code = desk.node.pair_offer(Duration::from_secs(30));
    phone.node.pair_with(&target, &code).await.unwrap();
    assert_eq!(desk.node.peers().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn strangers_are_refused() {
    let desk = node("desk", Kind::Desktop, vec![]).await;
    let phone = node("phone", Kind::Phone, vec![]).await;
    let stranger = node("stranger", Kind::Phone, vec![]).await;
    let (did, _) = pair(&desk, &phone, None).await;
    // The stranger copies the phone's record of the desktop but has its own key.
    let mut rec = phone.node.store().get(&did).unwrap();
    rec.manual = vec![format!("127.0.0.1:{}", desk.node.port())];
    stranger.node.store().put(rec);
    drop(stranger);
    let dir = tempfile::tempdir().unwrap();
    let s2 = node_in(dir, "stranger", Kind::Phone, vec![]).await;
    let mut rec = phone.node.store().get(&did).unwrap();
    rec.manual = vec![format!("127.0.0.1:{}", desk.node.port())];
    // Adopt through the store and restart so a dialer runs for it.
    let dir2 = tempfile::tempdir().unwrap();
    std::fs::write(dir2.path().join("peers.json"), serde_json::to_vec(&vec![rec]).unwrap()).unwrap();
    let mut s3 = node_in(dir2, "stranger", Kind::Phone, vec![]).await;
    drop(s2);
    // The desktop says "unpaired"; the stranger drops the record and never connects.
    let r = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Some(Event::Unpaired(id)) = s3.events.recv().await {
                return id;
            }
        }
    })
    .await
    .expect("stranger was not told it is unpaired");
    assert_eq!(r, did);
    assert_eq!(desk.node.peers().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn exactly_once_in_order_through_constant_link_loss() {
    let mut desk = node("desk", Kind::Desktop, vec![]).await;
    let mut phone = node("phone", Kind::Phone, vec![]).await;
    let proxy = Proxy::start(format!("127.0.0.1:{}", desk.node.port()).parse().unwrap()).await;
    let (did, pid) = pair(&desk, &phone, Some(proxy.addr)).await;
    wait_up(&phone.node, &did, 10).await;

    const N: u64 = 3000;
    let pp = phone.node.peer(&did).unwrap();
    let dp = desk.node.peer(&pid).unwrap();
    let send = |peer: dragline_core::session::Peer| {
        tokio::spawn(async move {
            for n in 0..N {
                // Mixed sizes, so messages span several fragments and several links.
                let blob = vec![(n % 251) as u8; if n % 50 == 0 { 150_000 } else { 64 }];
                peer.send(&Msg::new("seq").with("n", n).with_blob(blob), Class::RELIABLE).unwrap();
                if n % 20 == 0 {
                    tokio::time::sleep(Duration::from_millis(15)).await;
                }
            }
        })
    };
    let s1 = send(pp);
    let s2 = send(dp);
    let cutter = {
        let conns = proxy.conns.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(350)).await;
                for h in conns.lock().unwrap().drain(..) {
                    h.abort();
                }
            }
        })
    };
    let (a, b) = tokio::join!(collect(&mut desk.events, N as usize, 120), collect(&mut phone.events, N as usize, 120));
    cutter.abort();
    s1.await.unwrap();
    s2.await.unwrap();
    let want: Vec<u64> = (0..N).collect();
    assert_eq!(a, want, "desktop saw loss, duplication or reordering");
    assert_eq!(b, want, "phone saw loss, duplication or reordering");
    assert!(proxy.accepted.load(Ordering::Relaxed) > 5, "the test did not actually break any links");
    // Nothing extra trails in.
    tokio::time::sleep(Duration::from_millis(500)).await;
    while let Ok(ev) = desk.events.try_recv() {
        if let Event::Msg { msg, .. } = ev {
            assert_ne!(msg.t(), "seq", "duplicate delivered late");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_silent_dead_path_is_noticed_and_recovered() {
    let mut desk = node("desk", Kind::Desktop, vec![]).await;
    let phone = node("phone", Kind::Phone, vec![]).await;
    let proxy = Proxy::start(format!("127.0.0.1:{}", desk.node.port()).parse().unwrap()).await;
    let (did, pid) = pair(&desk, &phone, Some(proxy.addr)).await;
    wait_up(&phone.node, &did, 10).await;
    wait_up(&desk.node, &pid, 10).await;

    // The path stops carrying bytes without closing anything.
    proxy.frozen.store(true, Ordering::Relaxed);
    let pp = phone.node.peer(&did).unwrap();
    for n in 0..5u64 {
        pp.send(&Msg::new("seq").with("n", n), Class::RELIABLE).unwrap();
    }
    // A message that is only worth sending promptly is dropped, not replayed later.
    pp.send(&Msg::new("seq").with("n", 99u64), Class::ttl(2)).unwrap();
    let t0 = std::time::Instant::now();
    wait_down(&phone.node, &did, 12).await;
    assert!(t0.elapsed() < Duration::from_secs(11), "took {:?} to notice", t0.elapsed());
    wait_down(&desk.node, &pid, 12).await;

    // It heals: the session returns by itself and the queue drains, in order.
    proxy.cut();
    proxy.frozen.store(false, Ordering::Relaxed);
    wait_up(&phone.node, &did, 40).await;
    let got = collect(&mut desk.events, 5, 20).await;
    assert_eq!(got, vec![0, 1, 2, 3, 4]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn waking_checks_links_at_once() {
    let desk = node("desk", Kind::Desktop, vec![]).await;
    let phone = node("phone", Kind::Phone, vec![]).await;
    let proxy = Proxy::start(format!("127.0.0.1:{}", desk.node.port()).parse().unwrap()).await;
    let (did, pid) = pair(&desk, &phone, Some(proxy.addr)).await;
    wait_up(&phone.node, &did, 10).await;
    wait_up(&desk.node, &pid, 10).await;
    // Resting: nobody pings, so a frozen path goes unnoticed...
    phone.node.set_mode(Mode::Idle);
    tokio::time::sleep(Duration::from_millis(500)).await;
    proxy.frozen.store(true, Ordering::Relaxed);
    tokio::time::sleep(Duration::from_secs(8)).await;
    assert!(phone.node.peer(&did).unwrap().is_up(), "an idle session should not be pinging");
    // ...until the device wakes, when it is found within a few seconds.
    let t0 = std::time::Instant::now();
    phone.node.net_changed();
    wait_down(&phone.node, &did, 6).await;
    assert!(t0.elapsed() < Duration::from_secs(5));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn falls_back_to_the_relay_and_climbs_back() {
    // A relay both can reach.
    let rl = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let relay_addr = rl.local_addr().unwrap().to_string();
    tokio::spawn(dragline_core::relay::serve(rl, dragline_core::relay::RelayOptions { token: Some("s3cret".into()), max_waiting: 0 }));
    let relay = format!("{relay_addr}#s3cret");

    let mut desk = node("desk", Kind::Desktop, vec![relay.clone()]).await;
    let phone = node("phone", Kind::Phone, vec![]).await;
    let proxy = Proxy::start(format!("127.0.0.1:{}", desk.node.port()).parse().unwrap()).await;
    let (did, pid) = pair(&desk, &phone, Some(proxy.addr)).await;
    // The phone learned the relay while pairing.
    assert_eq!(phone.node.store().get(&did).unwrap().relays, vec![relay.clone()]);
    wait_up(&phone.node, &did, 10).await;
    let pp = phone.node.peer(&did).unwrap();
    assert_eq!(pp.status().rung.unwrap().label(), "public");

    // The direct path disappears: the session drops to the relay by itself.
    proxy.refuse.store(true, Ordering::Relaxed);
    proxy.cut();
    tokio::time::timeout(Duration::from_secs(30), async {
        let mut w = pp.watch();
        loop {
            if w.borrow().rung.map(|r| r.label()) == Some("relay") {
                break;
            }
            w.changed().await.unwrap();
        }
    })
    .await
    .expect("never fell back to the relay");
    wait_up(&desk.node, &pid, 10).await;
    pp.send(&Msg::new("seq").with("n", 1u64), Class::RELIABLE).unwrap();
    assert_eq!(collect(&mut desk.events, 1, 10).await, vec![1]);

    // The direct path returns: the session climbs back up without being told twice.
    proxy.refuse.store(false, Ordering::Relaxed);
    phone.node.net_changed();
    tokio::time::timeout(Duration::from_secs(30), async {
        let mut w = pp.watch();
        loop {
            if w.borrow().rung.map(|r| r.label()) == Some("public") {
                break;
            }
            w.changed().await.unwrap();
        }
    })
    .await
    .expect("never climbed back to the direct path");
    pp.send(&Msg::new("seq").with("n", 2u64), Class::RELIABLE).unwrap();
    assert_eq!(collect(&mut desk.events, 1, 10).await, vec![2]);

    // A relay with the wrong token is no use.
    let room = [7u8; 32];
    assert!(dragline_core::relay::join(&format!("{relay_addr}#nope"), &room, Some(Duration::from_secs(2))).await.is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restarted_peer_still_gets_what_was_queued() {
    let desk = node("desk", Kind::Desktop, vec![]).await;
    let phone = node("phone", Kind::Phone, vec![]).await;
    let proxy = Proxy::start(format!("127.0.0.1:{}", desk.node.port()).parse().unwrap()).await;
    let (did, pid) = pair(&desk, &phone, Some(proxy.addr)).await;
    wait_up(&phone.node, &did, 10).await;
    wait_up(&desk.node, &pid, 10).await;
    let pp = phone.node.peer(&did).unwrap();
    // Some traffic so the stream is well past zero.
    for n in 0..50u64 {
        pp.send(&Msg::new("warm").with("n", n), Class::RELIABLE).unwrap();
    }
    tokio::time::sleep(Duration::from_millis(500)).await;

    // The desktop "reboots": same identity and pairings, no session memory.
    let port = desk.node.port();
    let dir = desk._dir;
    drop(desk.events);
    drop(desk.node);
    proxy.cut();
    proxy.refuse.store(true, Ordering::Relaxed);
    wait_down(&phone.node, &did, 15).await;
    for n in 0..20u64 {
        pp.send(&Msg::new("seq").with("n", n), Class::RELIABLE).unwrap();
    }
    // Give the old node's listener time to go away, then start the new one on its port.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let cfg = NodeConfig { dir: dir.path().to_path_buf(), name: "desk".into(), kind: Kind::Desktop, port: 0, relays: vec![], beacon_always: false, discovery: false, advertise: false };
    let (node2, mut events2) = Node::start(cfg).await.unwrap();
    let proxy2 = Proxy::start(format!("127.0.0.1:{}", node2.port()).parse().unwrap()).await;
    let _ = port;
    phone.node.store().update(&did, |r| r.manual = vec![proxy2.addr.to_string()]);
    phone.node.net_changed();
    let got = collect(&mut events2, 20, 40).await;
    assert_eq!(got, (0..20).collect::<Vec<u64>>());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn files_survive_link_loss() {
    let mut desk = node("desk", Kind::Desktop, vec![]).await;
    let mut phone = node("phone", Kind::Phone, vec![]).await;
    let proxy = Proxy::start(format!("127.0.0.1:{}", desk.node.port()).parse().unwrap()).await;
    let (did, pid) = pair(&desk, &phone, Some(proxy.addr)).await;
    wait_up(&phone.node, &did, 10).await;

    let shared = tempfile::tempdir().unwrap();
    let local = tempfile::tempdir().unwrap();
    let data: Vec<u8> = (0..9_500_000u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
    std::fs::write(shared.path().join("big.bin"), &data).unwrap();
    std::fs::create_dir(shared.path().join("sub")).unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("secret"), b"no").unwrap();
    std::os::unix::fs::symlink(outside.path(), shared.path().join("escape")).unwrap();

    // The desktop serves; the phone asks.
    let server = FsServer { roots: vec![Root { name: "Home".into(), path: shared.path().to_path_buf(), writable: true }, Root { name: "RO".into(), path: shared.path().to_path_buf(), writable: false }] };
    let dnode = desk.node.clone();
    tokio::spawn(async move {
        while let Some(ev) = desk.events.recv().await {
            if let Event::Msg { peer, msg } = ev {
                if msg.t().starts_with("fs.") {
                    let (s, p) = (server.clone(), dnode.peer(&peer).unwrap());
                    tokio::spawn(async move { s.handle(&p, msg).await });
                }
            }
        }
    });
    tokio::spawn(async move { while phone.events.recv().await.is_some() {} });
    let _ = pid;

    let pp = phone.node.peer(&did).unwrap();
    let list = pp.request(Msg::new("fs.list").with("path", "/Home"), Duration::from_secs(5)).await.unwrap();
    let names: Vec<&str> = list.head["entries"].as_array().unwrap().iter().map(|e| e["name"].as_str().unwrap()).collect();
    assert!(names.contains(&"big.bin") && names.contains(&"sub"));

    // Cut the link repeatedly during both transfers.
    let cutter = {
        let conns = proxy.conns.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(400)).await;
                for h in conns.lock().unwrap().drain(..) {
                    h.abort();
                }
            }
        })
    };
    let dst = local.path().join("big.bin");
    let n = tokio::time::timeout(Duration::from_secs(120), fs::download(&pp, "/Home/big.bin", &dst, |_, _| {})).await.unwrap().unwrap();
    assert_eq!(n as usize, data.len());
    assert!(std::fs::read(&dst).unwrap() == data, "downloaded file differs");

    tokio::time::timeout(Duration::from_secs(120), fs::upload(&pp, &dst, "/Home/sub/copy.bin", |_, _| {})).await.unwrap().unwrap();
    cutter.abort();
    assert!(std::fs::read(shared.path().join("sub/copy.bin")).unwrap() == data, "uploaded file differs");
    assert!(!shared.path().join("sub/copy.bin.dragline-part").exists());

    // The sandbox holds.
    let ask = |m: Msg| {
        let pp = pp.clone();
        async move { pp.request(m, Duration::from_secs(15)).await.unwrap() }
    };
    for bad in ["/Home/../x", "/Home/escape/secret", "/Nope/x", "/Home/sub/../../../etc/passwd"] {
        let r = ask(Msg::new("fs.read").with("path", bad)).await;
        assert!(r.err().is_some(), "{bad} should be refused");
    }
    let r = ask(Msg::new("fs.write").with("path", "/RO/x").with("last", true).with_blob(vec![1u8])).await;
    assert!(r.err().is_some(), "read-only root accepted a write");
    let r = ask(Msg::new("fs.remove").with("path", "/Home")).await;
    assert!(r.err().is_some(), "a root must not be deletable");
    let r = ask(Msg::new("fs.rename").with("path", "/Home/sub/copy.bin").with("to", "/Home/renamed.bin")).await;
    assert!(r.err().is_none());
    assert!(Path::new(&shared.path().join("renamed.bin")).exists());
}
