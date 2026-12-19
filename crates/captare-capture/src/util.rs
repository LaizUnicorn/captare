//! Small shared helpers.
#![allow(dead_code)]

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// Private runtime directory (created 0700 on first use).
pub(crate) fn runtime_dir() -> Result<PathBuf> {
    let d = captare_core::paths::runtime_dir();
    captare_core::fsutil::ensure_private_dir(&d).context("creating runtime dir")?;
    Ok(d)
}

/// Percent-encode a path into a `file://` URI (RFC 8089 / RFC 3986 unreserved set + `/`).
pub fn file_uri(path: &Path) -> String {
    #[cfg(unix)]
    let bytes: Vec<u8> = {
        use std::os::unix::ffi::OsStrExt;
        path.as_os_str().as_bytes().to_vec()
    };
    #[cfg(not(unix))]
    let bytes: Vec<u8> = path.to_string_lossy().replace('\\', "/").into_bytes();
    let mut out = String::from("file://");
    // `C:/x` becomes `file:///C:/x`; a path that already starts with `/` keeps one slash.
    #[cfg(not(unix))]
    if !bytes.starts_with(b"/") {
        out.push('/');
    }
    for b in bytes {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => out.push(b as char),
            #[cfg(not(unix))]
            b':' => out.push(':'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Decode a `file://` URI back into a path. Returns `None` for non-file URIs or remote
/// hosts.
pub fn path_from_file_uri(uri: &str) -> Option<PathBuf> {
    let rest = uri.trim().strip_prefix("file://")?;
    // Accept empty host or "localhost".
    let rest = if let Some(r) = rest.strip_prefix("localhost") { r } else { rest };
    if !rest.starts_with('/') {
        return None;
    }
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let h = std::str::from_utf8(&bytes[i + 1..i + 3]).ok()?;
            out.push(u8::from_str_radix(h, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    if out.contains(&0) {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Some(PathBuf::from(std::ffi::OsString::from_vec(out)))
    }
    #[cfg(not(unix))]
    {
        let s = String::from_utf8(out).ok()?;
        // `/C:/x` (from `file:///C:/x`) is the drive path `C:/x`; other paths keep
        // their leading slash.
        let b = s.as_bytes();
        let drive = b.len() >= 3 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b':';
        Some(PathBuf::from(if drive { &s[1..] } else { s.as_str() }))
    }
}

/// Convert premultiplied/straight BGRA rows with `stride` into a straight RGBA image.
pub fn bgra_to_rgba(data: &[u8], width: u32, height: u32, stride: usize, premultiplied: bool, has_alpha: bool) -> Option<image::RgbaImage> {
    // Sizes come from the compositor: use checked arithmetic so they cannot overflow.
    let row = (width as usize).checked_mul(4)?;
    let need = stride.checked_mul((height as usize).saturating_sub(1))?.checked_add(row)?;
    if stride < row || data.len() < need {
        return None;
    }
    let mut out = Vec::with_capacity(row.checked_mul(height as usize)?);
    for y in 0..height as usize {
        let line = &data[y * stride..y * stride + row];
        for px in line.as_chunks::<4>().0 {
            let (b, g, r, a) = (px[0], px[1], px[2], if has_alpha { px[3] } else { 255 });
            if premultiplied && a != 0 && a != 255 {
                let un = |c: u8| ((c as u32 * 255 + a as u32 / 2) / a as u32).min(255) as u8;
                out.extend_from_slice(&[un(r), un(g), un(b), a]);
            } else {
                out.extend_from_slice(&[r, g, b, a]);
            }
        }
    }
    image::RgbaImage::from_raw(width, height, out)
}

/// Convert rows of 10-bit pixels (`X:R:G:B`, or `X:B:G:R` with `bgr`, in 2, 10, 10 and 10
/// bits of a little-endian word) into an opaque 8-bit RGBA image.
pub fn rgb10_to_rgba(data: &[u8], width: u32, height: u32, stride: usize, bgr: bool) -> Option<image::RgbaImage> {
    let row = (width as usize).checked_mul(4)?;
    if row == 0 || stride < row {
        return None;
    }
    let mut out = Vec::with_capacity(row.checked_mul(height as usize)?);
    for y in 0..height as usize {
        let start = y.checked_mul(stride)?;
        for px in data.get(start..start.checked_add(row)?)?.as_chunks::<4>().0 {
            let v = u32::from_le_bytes(*px);
            // The upper 8 of each 10 bits.
            let (high, mid, low) = ((v >> 22) as u8, (v >> 12) as u8, (v >> 2) as u8);
            out.extend_from_slice(&if bgr { [low, mid, high, 255] } else { [high, mid, low, 255] });
        }
    }
    image::RgbaImage::from_raw(width, height, out)
}

/// The pixel `p` of the monitor at `physical` (`unit` pixels per logical unit) in logical
/// coordinates, always inside the monitor's `logical` rectangle: rounded to the nearest unit,
/// its last pixel would be on the next monitor.
pub(crate) fn point_to_logical(p: (i32, i32), physical: captare_core::Rect, logical: captare_core::Rect, unit: f64) -> (i32, i32) {
    let f = |p: i32, len: i32| ((p as f64 / unit).floor() as i32).min(len - 1).max(0);
    (logical.x + f(p.0 - physical.x, logical.w), logical.y + f(p.1 - physical.y, logical.h))
}

/// `r` for log messages.
pub(crate) fn rect_text(r: &captare_core::Rect) -> String {
    format!("{}x{} at {},{}", r.w, r.h, r.x, r.y)
}

/// The command line of `c` for log messages (only for programs run without secrets).
pub(crate) fn command_text(c: &std::process::Command) -> String {
    let quoted = |s: &std::ffi::OsStr| {
        let s = s.to_string_lossy();
        if s.is_empty() || s.contains(' ') { format!("\"{s}\"") } else { s.into_owned() }
    };
    std::iter::once(c.get_program()).chain(c.get_args()).map(quoted).collect::<Vec<_>>().join(" ")
}

/// The last lines of a program's messages, on one line.
pub(crate) fn last_lines(text: &str) -> String {
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    lines[lines.len().saturating_sub(5)..].join(" | ")
}

/// Wait up to `timeout_ms` for `fd` to become readable.
#[cfg(unix)]
pub(crate) fn poll_readable(fd: std::os::fd::RawFd, timeout_ms: i32) -> bool {
    let mut p = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
    // SAFETY: one valid pollfd struct.
    unsafe { libc::poll(&mut p, 1, timeout_ms) > 0 }
}

/// Wakes a thread that sleeps in [`WakePipe::wait`] until its file descriptor (an X11
/// connection) has something or another thread calls [`WakePipe::wake`]: no timeout to
/// poll a channel with.
#[cfg(unix)]
pub struct WakePipe {
    read: std::os::fd::OwnedFd,
    write: std::os::fd::OwnedFd,
}

#[cfg(unix)]
impl WakePipe {
    pub fn new() -> std::io::Result<WakePipe> {
        use std::os::fd::FromRawFd;
        let mut fds = [0; 2];
        // SAFETY: `fds` has room for the two descriptors pipe() writes.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: both were just opened and are owned here only.
        let (read, write) = unsafe { (std::os::fd::OwnedFd::from_raw_fd(fds[0]), std::os::fd::OwnedFd::from_raw_fd(fds[1])) };
        for fd in fds {
            // SAFETY: plain flag changes on descriptors owned above.
            unsafe {
                libc::fcntl(fd, libc::F_SETFL, libc::fcntl(fd, libc::F_GETFL) | libc::O_NONBLOCK);
                libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            }
        }
        Ok(WakePipe { read, write })
    }

    /// Wake the waiting thread (a full pipe is awake already).
    pub fn wake(&self) {
        use std::os::fd::AsRawFd;
        // SAFETY: one byte from a valid buffer to a descriptor owned by self.
        unsafe { libc::write(self.write.as_raw_fd(), [1u8].as_ptr().cast(), 1) };
    }

    /// Sleep until `fd` is readable or [`Self::wake`] was called (since the last wait).
    /// Returns whether a wake came.
    pub fn wait(&self, fd: std::os::fd::RawFd) -> bool {
        use std::os::fd::AsRawFd;
        let mut p = [libc::pollfd { fd, events: libc::POLLIN, revents: 0 }, libc::pollfd { fd: self.read.as_raw_fd(), events: libc::POLLIN, revents: 0 }];
        // SAFETY: two valid pollfd structs; no timeout.
        unsafe { libc::poll(p.as_mut_ptr(), 2, -1) };
        let woken = p[1].revents != 0;
        if woken {
            let mut buf = [0u8; 64];
            // SAFETY: reads into a valid buffer until the (non-blocking) pipe is empty.
            while unsafe { libc::read(self.read.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) } > 0 {}
        }
        woken
    }
}

/// Locate a program in `PATH` (no shell involved).
/// Relative `PATH` entries (`""`, `.`) are ignored so a program in the current
/// directory is never picked up, and only executable files count.
pub fn which(program: &str) -> Option<PathBuf> {
    fn executable(p: &Path) -> bool {
        let Ok(m) = std::fs::metadata(p) else { return false };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            m.is_file() && m.permissions().mode() & 0o111 != 0
        }
        #[cfg(not(unix))]
        {
            m.is_file()
        }
    }
    if program.contains('/') {
        let p = PathBuf::from(program);
        return executable(&p).then_some(p);
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).filter(|d| d.is_absolute()).map(|d| d.join(program)).find(|p| executable(p))
}

/// Whether `r`, the inside of `window`, is worth offering next to the whole window: up to 8 px
/// is a border (1 px at up to 400 %), not a title bar, and windows that draw their own title
/// bar would otherwise always snap to the inside.
#[cfg(any(windows, target_os = "linux"))]
pub(crate) fn is_content_area(r: captare_core::Rect, window: captare_core::Rect) -> bool {
    const TOL: i32 = 8;
    let same = r.x - window.x <= TOL && r.y - window.y <= TOL && window.right() - r.right() <= TOL && window.bottom() - r.bottom() <= TOL;
    !r.is_empty() && !same
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_wake_ends_the_wait_and_is_used_up() {
        use std::os::fd::AsRawFd;
        let w = std::sync::Arc::new(WakePipe::new().unwrap());
        // A descriptor that never has anything: only the wake can end the wait.
        let quiet = WakePipe::new().unwrap();
        let w2 = w.clone();
        let t = std::thread::spawn(move || w2.wake());
        assert!(w.wait(quiet.read.as_raw_fd()));
        t.join().unwrap();
        // Something to read on the descriptor: no wake.
        w.wake();
        w.wait(quiet.read.as_raw_fd());
        quiet.wake();
        assert!(!w.wait(quiet.read.as_raw_fd()));
    }

    #[test]
    fn ten_bit_pixels() {
        // R 1023, G 512, B 4.
        let px = |a: u32, b: u32, c: u32| (3u32 << 30 | a << 20 | b << 10 | c).to_le_bytes();
        for (data, bgr) in [(px(1023, 512, 4), false), (px(4, 512, 1023), true)] {
            assert_eq!(rgb10_to_rgba(&data, 1, 1, 4, bgr).unwrap().get_pixel(0, 0).0, [255, 128, 1, 255]);
        }
        // Rows with padding, and too little data.
        let mut rows = [0u8; 12];
        rows[8..].copy_from_slice(&px(1023, 0, 0));
        assert_eq!(rgb10_to_rgba(&rows, 1, 2, 8, false).unwrap().get_pixel(0, 1).0, [255, 0, 0, 255]);
        assert!(rgb10_to_rgba(&rows, 1, 3, 8, false).is_none());
        assert!(rgb10_to_rgba(&rows, 2, 1, 4, false).is_none());
    }

    #[test]
    fn uri_round_trip() {
        let p = Path::new("/home/u/My Shots/a#b%c ü.png");
        let u = file_uri(p);
        assert_eq!(u, "file:///home/u/My%20Shots/a%23b%25c%20%C3%BC.png");
        assert_eq!(path_from_file_uri(&u).unwrap(), p);
        assert_eq!(path_from_file_uri("file://localhost/x").unwrap(), Path::new("/x"));
        assert!(path_from_file_uri("https://x/y").is_none());
        assert!(path_from_file_uri("file://evil.host/x").is_none());
        assert!(path_from_file_uri("file:///a%00b").is_none());
    }

    #[test]
    fn bgra() {
        let data = [10u8, 20, 30, 255, 0, 0, 0, 0, /* pad */ 9, 9, 9, 9];
        let img = bgra_to_rgba(&data, 2, 1, 12, true, true).unwrap();
        assert_eq!(img.get_pixel(0, 0).0, [30, 20, 10, 255]);
        let img = bgra_to_rgba(&[0, 0, 128, 128], 1, 1, 4, true, true).unwrap();
        assert_eq!(img.get_pixel(0, 0).0, [255, 0, 0, 128]);
        assert!(bgra_to_rgba(&data, 4, 1, 12, false, true).is_none());
    }
}
