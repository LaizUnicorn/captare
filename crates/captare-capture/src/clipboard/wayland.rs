use std::io::Read;

use anyhow::{Context, Result};
use wl_clipboard_rs::copy::{self, MimeSource, Source};
use wl_clipboard_rs::paste::{self, ClipboardType, Seat};

/// Whether the compositor offers a data-control protocol (wl-clipboard-rs reports a
/// missing protocol before touching any clipboard data).
pub(super) fn data_control_available() -> bool {
    !matches!(paste::get_mime_types(ClipboardType::Regular, Seat::Unspecified), Err(paste::Error::MissingProtocol { .. }))
}

pub(super) fn set(entries: Vec<(String, Vec<u8>)>) -> Result<()> {
    log::debug!("clipboard (Wayland): offering {}", super::entries_text(&entries));
    let sources = entries
        .into_iter()
        .map(|(mime, data)| MimeSource { source: Source::Bytes(data.into_boxed_slice()), mime_type: copy::MimeType::Specific(mime) })
        .collect();
    let mut opts = copy::Options::new();
    // Serve from a background thread until another client takes the selection.
    opts.foreground(false);
    opts.omit_additional_text_mime_types(true);
    opts.copy_multi(sources).context("setting Wayland clipboard")
}

pub(super) fn serve_blocking(entries: Vec<(String, Vec<u8>)>, ready: impl FnOnce()) -> Result<()> {
    log::debug!("clipboard (Wayland): offering until it is replaced: {}", super::entries_text(&entries));
    let sources = entries
        .into_iter()
        .map(|(mime, data)| MimeSource { source: Source::Bytes(data.into_boxed_slice()), mime_type: copy::MimeType::Specific(mime) })
        .collect();
    let mut opts = copy::Options::new();
    opts.foreground(true);
    opts.omit_additional_text_mime_types(true);
    let prepared = opts.prepare_copy_multi(sources).context("setting Wayland clipboard")?;
    ready();
    prepared.serve().context("serving the Wayland clipboard")
}

pub(super) fn get(mimes: &[&str], limit: usize) -> Result<Option<(String, Vec<u8>)>> {
    let available = match paste::get_mime_types(ClipboardType::Regular, Seat::Unspecified) {
        Ok(m) => m,
        Err(paste::Error::ClipboardEmpty) | Err(paste::Error::NoSeats) => return Ok(None),
        Err(e) => return Err(e).context("reading Wayland clipboard"),
    };
    log::debug!("clipboard (Wayland): {} format(s) offered", available.len());
    let Some(mime) = mimes.iter().find(|m| available.contains(**m)) else { return Ok(None) };
    let (pipe, mime) = match paste::get_contents(ClipboardType::Regular, Seat::Unspecified, paste::MimeType::Specific(mime)) {
        Ok(v) => v,
        Err(paste::Error::ClipboardEmpty) | Err(paste::Error::NoMimeType) => return Ok(None),
        Err(e) => return Err(e).context("reading Wayland clipboard"),
    };
    // A clipboard owner that never closes its end must not hang us: read with a deadline.
    use std::os::fd::AsRawFd;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let fd = pipe.as_raw_fd();
    let mut pipe = pipe;
    let mut buf = Vec::new();
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now()).as_millis() as i32;
        if left <= 0 || !crate::util::poll_readable(fd, left) {
            anyhow::bail!("timed out reading the Wayland clipboard");
        }
        match pipe.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.len() > limit {
                    break;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
    if buf.len() > limit {
        anyhow::bail!("clipboard content exceeds {limit} bytes");
    }
    Ok(Some((mime, buf)))
}
