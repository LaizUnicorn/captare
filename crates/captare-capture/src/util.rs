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

#[cfg(test)]
mod tests {
    use super::*;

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
