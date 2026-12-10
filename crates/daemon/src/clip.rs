//! The desktop clipboard, through the compositor's data-control protocol (wlroots
//! compositors such as sway, Hyprland, river and labwc, and KDE Plasma).
//!
//! Changes are pushed by the compositor, never polled. Selections that a password
//! manager marks as secret are not read at all.

use crate::wl::{self, Waker};
use anyhow::{anyhow, Result};
use std::collections::HashMap;
use std::io::Read;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use wayland_client::backend::ObjectId;
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_registry, wl_seat};
use wayland_client::{event_created_child, Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols_wlr::data_control::v1::client::{
    zwlr_data_control_device_v1::{self, ZwlrDataControlDeviceV1},
    zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
    zwlr_data_control_offer_v1::{self, ZwlrDataControlOfferV1},
    zwlr_data_control_source_v1::{self, ZwlrDataControlSourceV1},
};

const TEXT_MIMES: [&str; 5] = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain", "TEXT", "STRING"];
const SECRET_HINT: &str = "x-kde-passwordManagerHint";
/// Larger clipboards are not synced.
pub const MAX_TEXT: usize = 1024 * 1024;

enum Cmd {
    Set(String),
}

#[derive(Clone)]
pub struct Clipboard {
    tx: Sender<Cmd>,
    waker: Arc<Waker>,
    current: Arc<Mutex<Option<String>>>,
}

struct State {
    device: Option<ZwlrDataControlDeviceV1>,
    offers: HashMap<ObjectId, Vec<String>>,
    source: Option<ZwlrDataControlSourceV1>,
    source_text: Arc<String>,
    /// The first selection event describes what was already there, not a new copy.
    primed: bool,
    current: Arc<Mutex<Option<String>>>,
    on_change: Arc<dyn Fn(String) + Send + Sync>,
}

impl Clipboard {
    /// Starts watching. `on_change` runs on a worker thread whenever another program
    /// copies text.
    pub fn start(on_change: impl Fn(String) + Send + Sync + 'static) -> Result<Clipboard> {
        let conn = wl::connect()?;
        let (globals, mut queue) = registry_queue_init::<State>(&conn).map_err(|e| anyhow!("wayland registry: {e}"))?;
        let qh = queue.handle();
        let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=1, ()).map_err(|_| anyhow!("the compositor has no seat"))?;
        let manager: ZwlrDataControlManagerV1 = globals.bind(&qh, 1..=2, ()).map_err(|_| anyhow!("the compositor does not offer clipboard control (wlr-data-control)"))?;
        let current: Arc<Mutex<Option<String>>> = Arc::default();
        let mut state = State { device: None, offers: HashMap::new(), source: None, source_text: Arc::new(String::new()), primed: false, current: current.clone(), on_change: Arc::new(on_change) };
        state.device = Some(manager.get_data_device(&seat, &qh, ()));
        let (tx, rx): (Sender<Cmd>, Receiver<Cmd>) = mpsc::channel();
        let waker = Arc::new(Waker::new()?);
        let w = waker.clone();
        std::thread::Builder::new().name("dragline-clip".into()).spawn(move || {
            loop {
                match wl::pump(&conn, &mut queue, &mut state, &w, -1) {
                    Ok(_) => {}
                    Err(e) => {
                        tracing::warn!("clipboard sync stopped: {e:#}");
                        return;
                    }
                }
                loop {
                    match rx.try_recv() {
                        Ok(Cmd::Set(text)) => {
                            *state.current.lock().unwrap() = Some(text.clone());
                            state.source_text = Arc::new(text);
                            let src = manager.create_data_source(&qh, ());
                            for m in TEXT_MIMES {
                                src.offer(m.to_string());
                            }
                            if let Some(dev) = &state.device {
                                dev.set_selection(Some(&src));
                            }
                            if let Some(old) = state.source.replace(src) {
                                old.destroy();
                            }
                        }
                        Err(mpsc::TryRecvError::Empty) => break,
                        Err(mpsc::TryRecvError::Disconnected) => return,
                    }
                }
            }
        })?;
        Ok(Clipboard { tx, waker, current })
    }

    /// Puts text on the clipboard as if a program here had copied it.
    pub fn set(&self, text: String) {
        if self.tx.send(Cmd::Set(text)).is_ok() {
            self.waker.wake();
        }
    }

    /// The last text seen on the clipboard.
    pub fn current(&self) -> Option<String> {
        self.current.lock().unwrap().clone()
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<wl_seat::WlSeat, ()> for State {
    fn event(_: &mut Self, _: &wl_seat::WlSeat, _: wl_seat::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<ZwlrDataControlManagerV1, ()> for State {
    fn event(_: &mut Self, _: &ZwlrDataControlManagerV1, _: <ZwlrDataControlManagerV1 as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<ZwlrDataControlOfferV1, ()> for State {
    fn event(state: &mut Self, offer: &ZwlrDataControlOfferV1, event: zwlr_data_control_offer_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let zwlr_data_control_offer_v1::Event::Offer { mime_type } = event {
            state.offers.entry(offer.id()).or_default().push(mime_type);
        }
    }
}

impl Dispatch<ZwlrDataControlDeviceV1, ()> for State {
    fn event(state: &mut Self, _: &ZwlrDataControlDeviceV1, event: zwlr_data_control_device_v1::Event, _: &(), conn: &Connection, _: &QueueHandle<Self>) {
        use zwlr_data_control_device_v1::Event;
        match event {
            Event::DataOffer { id } => {
                state.offers.entry(id.id()).or_default();
            }
            Event::Selection { id } => {
                let announce = std::mem::replace(&mut state.primed, true);
                let Some(offer) = id else { return };
                let mimes = state.offers.remove(&offer.id()).unwrap_or_default();
                let secret = mimes.iter().any(|m| m == SECRET_HINT);
                let mime = TEXT_MIMES.iter().find(|m| mimes.iter().any(|x| x == *m));
                if let (Some(mime), false) = (mime, secret) {
                    let mut fds = [0i32; 2];
                    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } == 0 {
                        let (rd, wr) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
                        offer.receive(mime.to_string(), wr.as_fd());
                        let _ = conn.flush();
                        drop(wr);
                        let current = state.current.clone();
                        let on_change = state.on_change.clone();
                        // Read off-thread: the owner may be slow, or may be us.
                        std::thread::spawn(move || {
                            // Our own selection comes back here too; it reads as the
                            // text we already hold and stops at the comparison.
                            if let Some(text) = read_text(rd) {
                                let mut g = current.lock().unwrap();
                                if g.as_deref() != Some(text.as_str()) {
                                    *g = Some(text.clone());
                                    drop(g);
                                    if announce {
                                        on_change(text);
                                    }
                                }
                            }
                        });
                    }
                }
                offer.destroy();
            }
            Event::PrimarySelection { id } => {
                if let Some(offer) = id {
                    state.offers.remove(&offer.id());
                    offer.destroy();
                }
            }
            Event::Finished => {
                state.device = None;
            }
            _ => {}
        }
    }

    event_created_child!(State, ZwlrDataControlDeviceV1, [
        zwlr_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ZwlrDataControlOfferV1, ()),
    ]);
}

impl Dispatch<ZwlrDataControlSourceV1, ()> for State {
    fn event(state: &mut Self, src: &ZwlrDataControlSourceV1, event: zwlr_data_control_source_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match event {
            zwlr_data_control_source_v1::Event::Send { fd, .. } => {
                let text = state.source_text.clone();
                // A reader that never reads must not stall the event loop.
                std::thread::spawn(move || {
                    let _ = wl::write_all(fd.as_fd(), text.as_bytes());
                });
            }
            zwlr_data_control_source_v1::Event::Cancelled => {
                if state.source.as_ref().map(|s| s.id()) == Some(src.id()) {
                    state.source = None;
                }
                src.destroy();
            }
            _ => {}
        }
    }
}

/// Reads the whole pipe, giving up after three seconds or [`MAX_TEXT`] bytes.
fn read_text(rd: OwnedFd) -> Option<String> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    let mut f = std::fs::File::from(rd);
    let mut out = Vec::new();
    let mut buf = [0u8; 16 * 1024];
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now()).as_millis() as i32;
        if left <= 0 {
            return None;
        }
        let mut p = [libc::pollfd { fd: f.as_raw_fd(), events: libc::POLLIN, revents: 0 }];
        if unsafe { libc::poll(p.as_mut_ptr(), 1, left) } <= 0 {
            return None;
        }
        match f.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                out.extend_from_slice(&buf[..n]);
                if out.len() > MAX_TEXT {
                    return None;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
    let text = String::from_utf8(out).ok()?;
    (!text.is_empty()).then_some(text)
}
