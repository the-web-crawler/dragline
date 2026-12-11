//! Shared plumbing for the Wayland workers (clipboard, input, capture). Each worker
//! owns a connection and a thread; commands reach it through a channel plus a pipe
//! that wakes its poll loop.

use anyhow::{bail, anyhow, Context, Result};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use wayland_client::{Connection, EventQueue};

pub struct Waker {
    rd: OwnedFd,
    wr: OwnedFd,
}

impl Waker {
    pub fn new() -> Result<Waker> {
        let mut fds = [0i32; 2];
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) } != 0 {
            return Err(std::io::Error::last_os_error()).context("pipe");
        }
        Ok(Waker { rd: unsafe { OwnedFd::from_raw_fd(fds[0]) }, wr: unsafe { OwnedFd::from_raw_fd(fds[1]) } })
    }
    pub fn wake(&self) {
        let b = [1u8];
        unsafe { libc::write(self.wr.as_raw_fd(), b.as_ptr().cast(), 1) };
    }
    fn drain(&self) {
        let mut b = [0u8; 64];
        while unsafe { libc::read(self.rd.as_raw_fd(), b.as_mut_ptr().cast(), b.len()) } > 0 {}
    }
}

/// Connects to the compositor named by `DRAGLINE_WAYLAND_DISPLAY`, else the session's.
pub fn connect() -> Result<Connection> {
    if let Ok(name) = std::env::var("DRAGLINE_WAYLAND_DISPLAY") {
        let dir = std::env::var("XDG_RUNTIME_DIR").context("XDG_RUNTIME_DIR is not set")?;
        let path = if name.starts_with('/') { name.into() } else { std::path::Path::new(&dir).join(name) };
        let stream = std::os::unix::net::UnixStream::connect(&path).with_context(|| format!("connecting to {}", path.display()))?;
        return Connection::from_socket(stream).map_err(|e| anyhow!("wayland: {e}"));
    }
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        return Connection::connect_to_env().map_err(|e| anyhow!("no Wayland session: {e}"));
    }
    // Started by the service manager before the compositor exported its socket name:
    // look for the socket instead of giving up.
    let dir = std::env::var("XDG_RUNTIME_DIR").context("XDG_RUNTIME_DIR is not set")?;
    let mut names: Vec<_> = std::fs::read_dir(&dir)?.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.starts_with("wayland-") && !n.ends_with(".lock")).collect();
    names.sort();
    for n in names {
        if let Ok(stream) = std::os::unix::net::UnixStream::connect(std::path::Path::new(&dir).join(&n)) {
            return Connection::from_socket(stream).map_err(|e| anyhow!("wayland: {e}"));
        }
    }
    bail!("no Wayland session")
}

/// Dispatches events and waits. Returns `Ok(true)` when woken by the [`Waker`] or the
/// timeout, `Ok(false)` never; an error means the compositor went away.
pub fn pump<S>(conn: &Connection, queue: &mut EventQueue<S>, state: &mut S, waker: &Waker, timeout_ms: i32) -> Result<bool> {
    queue.dispatch_pending(state).map_err(|e| anyhow!("wayland dispatch: {e}"))?;
    conn.flush().map_err(|e| anyhow!("wayland flush: {e}"))?;
    let Some(guard) = queue.prepare_read() else {
        return Ok(false);
    };
    let wl_fd = guard.connection_fd().as_raw_fd();
    let mut fds = [libc::pollfd { fd: wl_fd, events: libc::POLLIN, revents: 0 }, libc::pollfd { fd: waker.rd.as_raw_fd(), events: libc::POLLIN, revents: 0 }];
    let n = unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout_ms) };
    if n < 0 {
        let e = std::io::Error::last_os_error();
        if e.kind() == std::io::ErrorKind::Interrupted {
            return Ok(false);
        }
        return Err(e).context("poll");
    }
    if fds[0].revents & (libc::POLLERR | libc::POLLHUP) != 0 {
        return Err(anyhow!("the compositor closed the connection"));
    }
    if fds[0].revents & libc::POLLIN != 0 {
        match guard.read() {
            Ok(_) => {}
            Err(wayland_client::backend::WaylandError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(e) => return Err(anyhow!("wayland read: {e}")),
        }
    } else {
        drop(guard);
    }
    queue.dispatch_pending(state).map_err(|e| anyhow!("wayland dispatch: {e}"))?;
    let woke = fds[1].revents & libc::POLLIN != 0;
    if woke {
        waker.drain();
    }
    Ok(woke || n == 0)
}

/// An anonymous in-memory file of `size` bytes.
pub fn memfd(name: &str, size: usize) -> Result<OwnedFd> {
    let cname = std::ffi::CString::new(name).unwrap();
    let fd = unsafe { libc::memfd_create(cname.as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error()).context("memfd_create");
    }
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    if unsafe { libc::ftruncate(fd.as_raw_fd(), size as libc::off_t) } != 0 {
        return Err(std::io::Error::last_os_error()).context("ftruncate");
    }
    Ok(fd)
}

pub fn write_all(fd: BorrowedFd<'_>, mut data: &[u8]) -> std::io::Result<()> {
    while !data.is_empty() {
        let n = unsafe { libc::write(fd.as_raw_fd(), data.as_ptr().cast(), data.len()) };
        if n < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        data = &data[n as usize..];
    }
    Ok(())
}

pub struct Mapping {
    ptr: *mut u8,
    len: usize,
}
unsafe impl Send for Mapping {}

impl Mapping {
    pub fn new(fd: &OwnedFd, len: usize) -> Result<Mapping> {
        let p = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd.as_fd().as_raw_fd(), 0) };
        if p == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error()).context("mmap");
        }
        Ok(Mapping { ptr: p.cast(), len })
    }
    pub fn bytes(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.ptr.cast(), self.len) };
    }
}
