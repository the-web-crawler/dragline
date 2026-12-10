//! Pointer and keyboard input from the phone, injected through the compositor's
//! virtual-pointer and virtual-keyboard protocols (wlroots compositors).
//!
//! Two virtual keyboards are used. One carries the configured layout and receives raw
//! key positions, so a hardware keyboard attached to the phone behaves like one
//! attached here, shortcuts included. The other is for text: its keymap is rewritten
//! on the fly so any Unicode character can be typed whatever the layout.

use crate::wl::{self, Waker};
use anyhow::{anyhow, Result};
use std::collections::{HashMap, HashSet};
use std::os::fd::AsFd;
use std::sync::mpsc::{self, Sender};
use std::sync::Arc;
use std::time::Instant;
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_output, wl_pointer, wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1, zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1};
use wayland_protocols_wlr::virtual_pointer::v1::client::{zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1, zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1};

#[derive(Debug)]
pub enum Input {
    Move { dx: f64, dy: f64 },
    /// 0–1 within `output` (or the whole desktop if `None`).
    Abs { x: f64, y: f64, output: Option<String> },
    Button { b: u8, down: bool },
    Scroll { dx: f64, dy: f64 },
    /// Linux evdev key code.
    Key { code: u32, down: bool },
    Text(String),
    /// Let go of everything still held (the phone disconnected mid-press).
    ReleaseAll,
}

#[derive(Clone)]
pub struct Injector {
    tx: Sender<Input>,
    waker: Arc<Waker>,
}

struct Globals {
    outputs: Vec<(wl_output::WlOutput, String)>,
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Globals {
    fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<wl_seat::WlSeat, ()> for Globals {
    fn event(_: &mut Self, _: &wl_seat::WlSeat, _: wl_seat::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<wl_output::WlOutput, u32> for Globals {
    fn event(state: &mut Self, out: &wl_output::WlOutput, event: wl_output::Event, _: &u32, _: &Connection, _: &QueueHandle<Self>) {
        if let wl_output::Event::Name { name } = event {
            if let Some(slot) = state.outputs.iter_mut().find(|(o, _)| o.id() == out.id()) {
                slot.1 = name;
            }
        }
    }
}
macro_rules! quiet {
    ($t:ty) => {
        impl Dispatch<$t, ()> for Globals {
            fn event(_: &mut Self, _: &$t, _: <$t as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
    };
}
quiet!(ZwlrVirtualPointerManagerV1);
quiet!(ZwlrVirtualPointerV1);
quiet!(ZwpVirtualKeyboardManagerV1);
quiet!(ZwpVirtualKeyboardV1);

const BTN: [u32; 3] = [0x110, 0x111, 0x112];

// Modifier bits in the standard "pc" keymap.
const SHIFT: u32 = 1;
const LOCK: u32 = 2;
const CTRL: u32 = 4;
const MOD1: u32 = 8;
const MOD2: u32 = 16;
const MOD4: u32 = 64;
const MOD5: u32 = 128;

fn layout_keymap(layout: &str, variant: &str) -> String {
    let sym = if variant.is_empty() { layout.to_string() } else { format!("{layout}({variant})") };
    format!("xkb_keymap {{\n xkb_keycodes {{ include \"evdev+aliases(qwerty)\" }};\n xkb_types {{ include \"complete\" }};\n xkb_compat {{ include \"complete\" }};\n xkb_symbols {{ include \"pc+{sym}+inet(evdev)\" }};\n}};\n")
}

fn keysym_name(c: char) -> String {
    match c {
        '\n' | '\r' => "Return".into(),
        '\t' => "Tab".into(),
        '\u{8}' => "BackSpace".into(),
        '\u{1b}' => "Escape".into(),
        c => format!("U{:04X}", c as u32),
    }
}

/// A keymap in which key `i` (keycode `i + 9`) types `chars[i]`.
fn text_keymap(chars: &[char]) -> String {
    let mut s = String::from("xkb_keymap {\nxkb_keycodes \"dragline\" {\nminimum = 8;\n");
    s.push_str(&format!("maximum = {};\n", chars.len() + 9));
    for i in 0..chars.len() {
        s.push_str(&format!("<K{}> = {};\n", i, i + 9));
    }
    s.push_str("};\nxkb_types \"dragline\" { include \"complete\" };\nxkb_compat \"dragline\" { include \"complete\" };\nxkb_symbols \"dragline\" {\n");
    for (i, c) in chars.iter().enumerate() {
        s.push_str(&format!("key <K{}> {{[{}]}};\n", i, keysym_name(*c)));
    }
    s.push_str("};\n};\n");
    s
}

fn upload(kbd: &ZwpVirtualKeyboardV1, keymap: &str) -> Result<()> {
    let mut bytes = keymap.as_bytes().to_vec();
    bytes.push(0);
    let fd = wl::memfd("dragline-keymap", bytes.len())?;
    wl::write_all(fd.as_fd(), &bytes)?;
    kbd.keymap(1, fd.as_fd(), bytes.len() as u32);
    Ok(())
}

impl Injector {
    /// `layout`/`variant` are XKB names (`us`, `de`, `us` + `colemak`).
    pub fn start(layout: &str, variant: &str) -> Result<Injector> {
        let conn = wl::connect()?;
        let (globals, mut queue) = registry_queue_init::<Globals>(&conn).map_err(|e| anyhow!("wayland registry: {e}"))?;
        let qh = queue.handle();
        let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=1, ()).map_err(|_| anyhow!("the compositor has no seat"))?;
        let ptr_mgr: ZwlrVirtualPointerManagerV1 = globals.bind(&qh, 1..=2, ()).map_err(|_| anyhow!("the compositor does not allow virtual pointers (wlr-virtual-pointer)"))?;
        let kbd_mgr: ZwpVirtualKeyboardManagerV1 = globals.bind(&qh, 1..=1, ()).map_err(|_| anyhow!("the compositor does not allow virtual keyboards"))?;
        let mut state = Globals { outputs: Vec::new() };
        for g in globals.contents().clone_list() {
            if g.interface == "wl_output" && g.version >= 4 {
                let o: wl_output::WlOutput = globals.registry().bind(g.name, 4, &qh, g.name);
                state.outputs.push((o, String::new()));
            }
        }
        queue.roundtrip(&mut state).map_err(|e| anyhow!("wayland: {e}"))?;

        let pointer = ptr_mgr.create_virtual_pointer(Some(&seat), &qh, ());
        let raw = kbd_mgr.create_virtual_keyboard(&seat, &qh, ());
        upload(&raw, &layout_keymap(layout, variant))?;
        let text = kbd_mgr.create_virtual_keyboard(&seat, &qh, ());
        upload(&text, &text_keymap(&['a']))?;
        queue.roundtrip(&mut state).map_err(|e| anyhow!("wayland: {e}"))?;
        // A keymap the compositor cannot compile is a protocol error; surface it now.
        if let Some(e) = conn.protocol_error() {
            return Err(anyhow!("the compositor rejected the keyboard layout {layout:?}: {e}"));
        }

        let altgr = layout != "us" || !variant.is_empty();
        let (tx, rx) = mpsc::channel::<Input>();
        let waker = Arc::new(Waker::new()?);
        let w = waker.clone();
        std::thread::Builder::new().name("dragline-input".into()).spawn(move || {
            let t0 = Instant::now();
            let now = || t0.elapsed().as_millis() as u32;
            let mut held_keys: HashSet<u32> = HashSet::new();
            let mut held_btns: HashSet<u8> = HashSet::new();
            let (mut depressed, mut locked) = (0u32, 0u32);
            let (mut acc_x, mut acc_y) = (0f64, 0f64);
            let mut abs_pointers: HashMap<String, ZwlrVirtualPointerV1> = HashMap::new();
            loop {
                if let Err(e) = wl::pump(&conn, &mut queue, &mut state, &w, -1) {
                    tracing::warn!("input injection stopped: {e:#}");
                    return;
                }
                loop {
                    let cmd = match rx.try_recv() {
                        Ok(c) => c,
                        Err(mpsc::TryRecvError::Empty) => break,
                        Err(mpsc::TryRecvError::Disconnected) => return,
                    };
                    match cmd {
                        Input::Move { dx, dy } => {
                            pointer.motion(now(), dx, dy);
                            pointer.frame();
                        }
                        Input::Abs { x, y, output } => {
                            const EXTENT: u32 = 1_000_000;
                            let (px, py) = ((x.clamp(0.0, 1.0) * EXTENT as f64) as u32, (y.clamp(0.0, 1.0) * EXTENT as f64) as u32);
                            let name = output.unwrap_or_default();
                            let p = match state.outputs.iter().find(|(_, n)| !name.is_empty() && *n == name) {
                                Some((out, _)) if ptr_mgr.version() >= 2 => abs_pointers.entry(name.clone()).or_insert_with(|| ptr_mgr.create_virtual_pointer_with_output(Some(&seat), Some(out), &qh, ())),
                                _ => &pointer,
                            };
                            p.motion_absolute(now(), px, py, EXTENT, EXTENT);
                            p.frame();
                        }
                        Input::Button { b, down } => {
                            let Some(code) = BTN.get(b as usize) else { continue };
                            if down {
                                held_btns.insert(b);
                            } else {
                                held_btns.remove(&b);
                            }
                            pointer.button(now(), *code, if down { wl_pointer::ButtonState::Pressed } else { wl_pointer::ButtonState::Released });
                            pointer.frame();
                        }
                        Input::Scroll { dx, dy } => {
                            acc_x += dx;
                            acc_y += dy;
                            for (acc, axis) in [(&mut acc_y, wl_pointer::Axis::VerticalScroll), (&mut acc_x, wl_pointer::Axis::HorizontalScroll)] {
                                let steps = acc.trunc() as i32;
                                if steps != 0 {
                                    *acc -= steps as f64;
                                    pointer.axis_source(wl_pointer::AxisSource::Wheel);
                                    pointer.axis_discrete(now(), axis, steps as f64 * 15.0, steps);
                                    pointer.frame();
                                }
                            }
                        }
                        Input::Key { code, down } => {
                            if code == 0 || code > 767 {
                                continue;
                            }
                            if down {
                                held_keys.insert(code);
                            } else if !held_keys.remove(&code) {
                                continue; // a release with no press: nothing to undo
                            }
                            raw.key(now(), code, if down { 1 } else { 0 });
                            let bit = match code {
                                42 | 54 => SHIFT,
                                29 | 97 => CTRL,
                                56 => MOD1,
                                100 => {
                                    if altgr {
                                        MOD5
                                    } else {
                                        MOD1
                                    }
                                }
                                125 | 126 => MOD4,
                                _ => 0,
                            };
                            let before = (depressed, locked);
                            if bit != 0 {
                                if down {
                                    depressed |= bit
                                } else {
                                    depressed &= !bit
                                }
                            }
                            if down && code == 58 {
                                locked ^= LOCK;
                            }
                            if down && code == 69 {
                                locked ^= MOD2;
                            }
                            if before != (depressed, locked) {
                                raw.modifiers(depressed, 0, locked, 0);
                            }
                        }
                        Input::Text(s) => {
                            // Up to 200 distinct characters per keymap.
                            let chars: Vec<char> = s.chars().filter(|c| !c.is_control() || matches!(c, '\n' | '\r' | '\t' | '\u{8}' | '\u{1b}')).collect();
                            for chunk in chars.chunks(400) {
                                let mut table: Vec<char> = Vec::new();
                                let mut seq: Vec<usize> = Vec::new();
                                for c in chunk {
                                    let i = match table.iter().position(|x| x == c) {
                                        Some(i) => i,
                                        None => {
                                            table.push(*c);
                                            table.len() - 1
                                        }
                                    };
                                    seq.push(i);
                                    if table.len() >= 200 {
                                        type_seq(&text, &table, &seq, now());
                                        table.clear();
                                        seq.clear();
                                    }
                                }
                                if !seq.is_empty() {
                                    type_seq(&text, &table, &seq, now());
                                }
                            }
                        }
                        Input::ReleaseAll => {
                            for code in held_keys.drain() {
                                raw.key(now(), code, 0);
                            }
                            for b in held_btns.drain() {
                                pointer.button(now(), BTN[b as usize], wl_pointer::ButtonState::Released);
                                pointer.frame();
                            }
                            depressed = 0;
                            raw.modifiers(0, 0, locked, 0);
                        }
                    }
                }
            }
        })?;
        Ok(Injector { tx, waker })
    }

    pub fn send(&self, input: Input) {
        if self.tx.send(input).is_ok() {
            self.waker.wake();
        }
    }
}

fn type_seq(kbd: &ZwpVirtualKeyboardV1, table: &[char], seq: &[usize], time: u32) {
    if upload(kbd, &text_keymap(table)).is_err() {
        return;
    }
    kbd.modifiers(0, 0, 0, 0);
    for i in seq {
        kbd.key(time, *i as u32 + 1, 1);
        kbd.key(time, *i as u32 + 1, 0);
    }
}
