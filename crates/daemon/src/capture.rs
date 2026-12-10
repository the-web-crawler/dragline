//! Screen capture (wlr-screencopy) and H.264 encoding, for casting this screen to the
//! phone.
//!
//! The compositor is asked for a frame only when something on screen changed, so a
//! still desktop costs nothing. The last picture is kept, so a viewer that lost frames
//! can be given a fresh keyframe without waiting for the screen to change.

use crate::wl::{self, Mapping, Waker};
use anyhow::{anyhow, bail, Result};
use openh264::encoder::{Encoder, EncoderConfig, FrameType, RateControlMode, UsageType};
use openh264::formats::YUVSource;
use openh264::OpenH264API;
use std::os::fd::{AsFd, OwnedFd};
use std::sync::mpsc::{self, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_buffer, wl_output, wl_registry, wl_shm, wl_shm_pool};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum};
use wayland_protocols_wlr::screencopy::v1::client::{
    zwlr_screencopy_frame_v1::{self, ZwlrScreencopyFrameV1},
    zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
};

pub struct Frame {
    pub key: bool,
    /// Microseconds since the cast started.
    pub ts: u64,
    pub data: Vec<u8>,
}

enum Cmd {
    Keyframe,
    Stop,
}

pub struct Capture {
    tx: Sender<Cmd>,
    waker: Arc<Waker>,
    pub width: u32,
    pub height: u32,
    pub output: String,
    pub outputs: Vec<String>,
}

impl Capture {
    pub fn keyframe(&self) {
        if self.tx.send(Cmd::Keyframe).is_ok() {
            self.waker.wake();
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.tx.send(Cmd::Stop);
        self.waker.wake();
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct BufSpec {
    format: wl_shm::Format,
    width: u32,
    height: u32,
    stride: u32,
}

struct Shm {
    spec: BufSpec,
    _fd: OwnedFd,
    map: Mapping,
    pool: wl_shm_pool::WlShmPool,
    buffer: wl_buffer::WlBuffer,
}

#[derive(Default)]
struct State {
    outputs: Vec<(wl_output::WlOutput, String)>,
    offered: Option<BufSpec>,
    buffer_done: bool,
    y_invert: bool,
    ready: bool,
    failed: bool,
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<wl_output::WlOutput, u32> for State {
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
        impl Dispatch<$t, ()> for State {
            fn event(_: &mut Self, _: &$t, _: <$t as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
    };
}
quiet!(wl_shm::WlShm);
quiet!(wl_shm_pool::WlShmPool);
quiet!(wl_buffer::WlBuffer);
quiet!(ZwlrScreencopyManagerV1);

impl Dispatch<ZwlrScreencopyFrameV1, ()> for State {
    fn event(state: &mut Self, _: &ZwlrScreencopyFrameV1, event: zwlr_screencopy_frame_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        use zwlr_screencopy_frame_v1::Event;
        match event {
            Event::Buffer { format: WEnum::Value(format), width, height, stride } => {
                // Prefer a format we can read; the compositor may offer several.
                let usable = matches!(format, wl_shm::Format::Xrgb8888 | wl_shm::Format::Argb8888 | wl_shm::Format::Xbgr8888 | wl_shm::Format::Abgr8888);
                if usable || state.offered.is_none() {
                    state.offered = Some(BufSpec { format, width, height, stride });
                }
            }
            Event::BufferDone => state.buffer_done = true,
            Event::Flags { flags: WEnum::Value(f) } => state.y_invert = f.contains(zwlr_screencopy_frame_v1::Flags::YInvert),
            Event::Ready { .. } => state.ready = true,
            Event::Failed => state.failed = true,
            _ => {}
        }
    }
}

/// The picture handed to the encoder.
struct Yuv {
    w: usize,
    h: usize,
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
}

impl YUVSource for Yuv {
    fn dimensions(&self) -> (usize, usize) {
        (self.w, self.h)
    }
    fn strides(&self) -> (usize, usize, usize) {
        (self.w, self.w / 2, self.w / 2)
    }
    fn y(&self) -> &[u8] {
        &self.y
    }
    fn u(&self) -> &[u8] {
        &self.u
    }
    fn v(&self) -> &[u8] {
        &self.v
    }
}

impl Yuv {
    fn new(w: usize, h: usize) -> Yuv {
        Yuv { w, h, y: vec![0; w * h], u: vec![128; w * h / 4], v: vec![128; w * h / 4] }
    }

    /// Converts (and scales, nearest-neighbour) a 32-bit shm picture into I420,
    /// BT.601 limited range.
    fn fill(&mut self, src: &[u8], spec: BufSpec, y_invert: bool) {
        let (sw, sh, stride) = (spec.width as usize, spec.height as usize, spec.stride as usize);
        // Byte offsets of red and blue within a pixel.
        let (ro, bo) = match spec.format {
            wl_shm::Format::Xbgr8888 | wl_shm::Format::Abgr8888 => (0usize, 2usize),
            _ => (2, 0),
        };
        let xmap: Vec<usize> = (0..self.w).map(|x| (x * sw / self.w) * 4).collect();
        for dy in 0..self.h {
            let mut sy = dy * sh / self.h;
            if y_invert {
                sy = sh - 1 - sy;
            }
            let row = &src[sy * stride..sy * stride + sw * 4];
            let yrow = &mut self.y[dy * self.w..(dy + 1) * self.w];
            if dy % 2 == 0 {
                let c = dy / 2 * (self.w / 2);
                let (urow, vrow) = (&mut self.u[c..c + self.w / 2], &mut self.v[c..c + self.w / 2]);
                for dx in 0..self.w {
                    let p = xmap[dx];
                    let (r, g, b) = (row[p + ro] as i32, row[p + 1] as i32, row[p + bo] as i32);
                    yrow[dx] = (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16) as u8;
                    if dx % 2 == 0 {
                        urow[dx / 2] = (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128) as u8;
                        vrow[dx / 2] = (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128) as u8;
                    }
                }
            } else {
                for dx in 0..self.w {
                    let p = xmap[dx];
                    let (r, g, b) = (row[p + ro] as i32, row[p + 1] as i32, row[p + bo] as i32);
                    yrow[dx] = (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16) as u8;
                }
            }
        }
    }
}

/// The size to encode at: the longest side at most `max`, both sides even.
pub fn fit(w: u32, h: u32, max: u32) -> (u32, u32) {
    let longest = w.max(h).max(1);
    let (mut tw, mut th) = if longest > max { ((w as u64 * max as u64 / longest as u64) as u32, (h as u64 * max as u64 / longest as u64) as u32) } else { (w, h) };
    tw = (tw & !1).max(2);
    th = (th & !1).max(2);
    (tw, th)
}

pub struct Options {
    pub output: Option<String>,
    pub max: u32,
    pub fps: u32,
    pub bitrate: u32,
}

fn bind_outputs(globals: &wayland_client::globals::GlobalList, qh: &QueueHandle<State>, state: &mut State) {
    for g in globals.contents().clone_list() {
        if g.interface == "wl_output" {
            let o: wl_output::WlOutput = globals.registry().bind(g.name, g.version.min(4), qh, g.name);
            state.outputs.push((o, format!("output-{}", g.name)));
        }
    }
}

/// Starts casting. `sink` gets each encoded frame and says whether it was sent; a
/// refused frame makes the next one a keyframe. Returns once the first frame's size is
/// known.
pub fn start(opts: Options, mut sink: impl FnMut(Frame) -> bool + Send + 'static) -> Result<Capture> {
    let conn = wl::connect()?;
    let (globals, mut queue) = registry_queue_init::<State>(&conn).map_err(|e| anyhow!("wayland registry: {e}"))?;
    let qh = queue.handle();
    let shm: wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).map_err(|_| anyhow!("the compositor has no wl_shm"))?;
    let manager: ZwlrScreencopyManagerV1 = globals.bind(&qh, 1..=3, ()).map_err(|_| anyhow!("the compositor does not offer screen capture (wlr-screencopy)"))?;
    let mut state = State::default();
    bind_outputs(&globals, &qh, &mut state);
    queue.roundtrip(&mut state).map_err(|e| anyhow!("wayland: {e}"))?;
    if state.outputs.is_empty() {
        bail!("no screens to cast");
    }
    let names: Vec<String> = state.outputs.iter().map(|(_, n)| n.clone()).collect();
    let (output, output_name) = match &opts.output {
        Some(want) if !want.is_empty() => state.outputs.iter().find(|(_, n)| n == want).cloned().ok_or_else(|| anyhow!("no screen named {want}"))?,
        _ => state.outputs[0].clone(),
    };

    let (tx, rx) = mpsc::channel::<Cmd>();
    let (first_tx, first_rx) = mpsc::channel::<Result<(u32, u32)>>();
    let waker = Arc::new(Waker::new()?);
    let w = waker.clone();
    let fps = opts.fps.clamp(1, 60);
    let damage_ok = manager.version() >= 2;
    std::thread::Builder::new().name("dragline-cast".into()).spawn(move || {
        let mut first_tx = Some(first_tx);
        let fail = |e: anyhow::Error, first_tx: &mut Option<Sender<Result<(u32, u32)>>>| match first_tx.take() {
            Some(t) => {
                let _ = t.send(Err(e));
            }
            None => tracing::warn!("screen cast stopped: {e:#}"),
        };
        let cfg = EncoderConfig::new()
            .set_bitrate_bps(opts.bitrate)
            .max_frame_rate(fps as f32)
            .enable_skip_frame(true)
            .usage_type(UsageType::ScreenContentRealTime)
            .rate_control_mode(RateControlMode::Bitrate);
        let mut encoder = match Encoder::with_api_config(OpenH264API::from_source(), cfg) {
            Ok(e) => e,
            Err(e) => return fail(anyhow!("starting the H.264 encoder: {e}"), &mut first_tx),
        };
        let t0 = Instant::now();
        let frame_gap = Duration::from_micros(1_000_000 / fps as u64);
        let mut shm_buf: Option<Shm> = None;
        let mut yuv: Option<Yuv> = None;
        let mut want_key = true;
        let mut have_picture = false;
        let mut last_capture = Instant::now() - frame_gap;
        let mut failures = 0u32;

        'outer: loop {
            // Pace captures to the frame rate.
            let since = last_capture.elapsed();
            if since < frame_gap {
                std::thread::sleep(frame_gap - since);
            }
            last_capture = Instant::now();
            state.offered = None;
            state.buffer_done = false;
            state.ready = false;
            state.failed = false;
            let frame = manager.capture_output(1, &output, &qh, ());
            let mut copied = false;
            loop {
                let woke = match wl::pump(&conn, &mut queue, &mut state, &w, 1000) {
                    Ok(wk) => wk,
                    Err(e) => return fail(e, &mut first_tx),
                };
                if woke {
                    loop {
                        match rx.try_recv() {
                            Ok(Cmd::Keyframe) => want_key = true,
                            Ok(Cmd::Stop) | Err(mpsc::TryRecvError::Disconnected) => {
                                frame.destroy();
                                let _ = conn.flush();
                                break 'outer;
                            }
                            Err(mpsc::TryRecvError::Empty) => break,
                        }
                    }
                    // A keyframe was asked for while the screen is still: re-encode
                    // the picture we have.
                    if want_key && have_picture && copied {
                        if let Some(y) = &yuv {
                            encoder.force_intra_frame();
                            want_key = !emit(&mut encoder, y, t0, &mut sink, true);
                        }
                    }
                }
                // Version 1 has no buffer_done; the single buffer event is the cue.
                if !copied && state.offered.is_some() && (state.buffer_done || manager.version() < 3) {
                    let spec = state.offered.unwrap();
                    if !matches!(spec.format, wl_shm::Format::Xrgb8888 | wl_shm::Format::Argb8888 | wl_shm::Format::Xbgr8888 | wl_shm::Format::Abgr8888) {
                        frame.destroy();
                        return fail(anyhow!("the screen uses a pixel format Dragline cannot read yet ({:?})", spec.format), &mut first_tx);
                    }
                    if shm_buf.as_ref().map(|s| s.spec) != Some(spec) {
                        if let Some(old) = shm_buf.take() {
                            old.buffer.destroy();
                            old.pool.destroy();
                        }
                        let size = (spec.stride * spec.height) as usize;
                        let made = (|| -> Result<Shm> {
                            let fd = wl::memfd("dragline-cast", size)?;
                            let map = Mapping::new(&fd, size)?;
                            let pool = shm.create_pool(fd.as_fd(), size as i32, &qh, ());
                            let buffer = pool.create_buffer(0, spec.width as i32, spec.height as i32, spec.stride as i32, spec.format, &qh, ());
                            Ok(Shm { spec, _fd: fd, map, pool, buffer })
                        })();
                        match made {
                            Ok(s) => shm_buf = Some(s),
                            Err(e) => return fail(e, &mut first_tx),
                        }
                        have_picture = false;
                    }
                    let buf = &shm_buf.as_ref().unwrap().buffer;
                    // Wait for a change once we have a picture; take the first at once.
                    if have_picture && damage_ok {
                        frame.copy_with_damage(buf);
                    } else {
                        frame.copy(buf);
                    }
                    copied = true;
                }
                if state.failed {
                    frame.destroy();
                    failures += 1;
                    if failures > 20 {
                        return fail(anyhow!("the compositor keeps refusing to capture the screen"), &mut first_tx);
                    }
                    std::thread::sleep(Duration::from_millis(200));
                    continue 'outer;
                }
                if state.ready {
                    break;
                }
            }
            failures = 0;
            frame.destroy();
            let s = shm_buf.as_ref().unwrap();
            let (tw, th) = fit(s.spec.width, s.spec.height, opts.max.max(320));
            if yuv.as_ref().map(|y| (y.w, y.h)) != Some((tw as usize, th as usize)) {
                yuv = Some(Yuv::new(tw as usize, th as usize));
                want_key = true;
            }
            let y = yuv.as_mut().unwrap();
            y.fill(s.map.bytes(), s.spec, state.y_invert);
            have_picture = true;
            if let Some(t) = first_tx.take() {
                let _ = t.send(Ok((tw, th)));
            }
            if want_key {
                encoder.force_intra_frame();
            }
            let sent = emit(&mut encoder, y, t0, &mut sink, want_key);
            want_key = !sent;
        }
    })?;

    let (width, height) = first_rx.recv_timeout(Duration::from_secs(10)).map_err(|_| anyhow!("the compositor did not deliver a frame"))??;
    Ok(Capture { tx, waker, width, height, output: output_name, outputs: names })
}

/// Encodes and hands over one frame. Returns whether the viewer is still in sync.
fn emit(encoder: &mut Encoder, yuv: &Yuv, t0: Instant, sink: &mut impl FnMut(Frame) -> bool, forced: bool) -> bool {
    match encoder.encode(yuv) {
        Ok(bits) => {
            let ft = bits.frame_type();
            if matches!(ft, FrameType::Skip | FrameType::Invalid) {
                return !forced;
            }
            let data = bits.to_vec();
            if data.is_empty() {
                return !forced;
            }
            sink(Frame { key: matches!(ft, FrameType::IDR | FrameType::I), ts: t0.elapsed().as_micros() as u64, data })
        }
        Err(e) => {
            tracing::warn!("encoding a frame: {e}");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_keeps_shape_and_evenness() {
        assert_eq!(fit(1920, 1080, 1920), (1920, 1080));
        assert_eq!(fit(3840, 2160, 1920), (1920, 1080));
        assert_eq!(fit(1081, 2401, 1200), (540, 1200));
        assert_eq!(fit(1366, 768, 4000), (1366, 768));
    }

    #[test]
    fn colours_convert() {
        let spec = BufSpec { format: wl_shm::Format::Xrgb8888, width: 2, height: 2, stride: 8 };
        // XRGB little-endian bytes are B, G, R, X. Pure red everywhere.
        let src = [0u8, 0, 255, 0].repeat(4);
        let mut y = Yuv::new(2, 2);
        y.fill(&src, spec, false);
        assert_eq!(y.y, vec![82; 4]);
        assert_eq!((y.u[0], y.v[0]), (90, 240));
    }
}
