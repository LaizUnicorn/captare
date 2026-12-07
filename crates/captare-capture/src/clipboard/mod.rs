//! System clipboard: images, text and file lists.
//!
//! * Wayland: `wl-clipboard-rs` (`ext-data-control-v1` or `wlr-data-control`: KDE,
//!   wlroots compositors, Hyprland, niri, COSMIC), served from a background thread.
//!   GNOME's Mutter has neither: there the X11 code below is used through Xwayland,
//!   whose selections Mutter shares with Wayland apps.
//! * X11: an in-process selection owner thread (multiple targets, INCR for large data).
//! * Windows / macOS: `arboard` (+ CF_HDROP on Windows for files).
//!
//! Reads are bounded: 256 MiB for images, 16 MiB for text.

use std::path::PathBuf;

use anyhow::Result;

#[cfg(target_os = "linux")]
mod wayland;
#[cfg(target_os = "linux")]
mod x11;
#[cfg(any(windows, target_os = "macos"))]
mod native;

pub const MAX_IMAGE: usize = 256 << 20;
pub const MAX_TEXT: usize = 16 << 20;

#[derive(Debug, Clone, PartialEq)]
pub enum ClipboardContent {
    Empty,
    Text(String),
    /// Encoded image bytes (PNG preferred) and their MIME type.
    Image { data: Vec<u8>, mime: String },
    Files(Vec<PathBuf>),
}

/// Whether this Wayland session's clipboard is reached through Xwayland (no
/// data-control protocol). Probed once.
#[cfg(target_os = "linux")]
fn use_wayland() -> Result<bool> {
    if crate::session_kind() != crate::SessionKind::Wayland {
        return Ok(false);
    }
    static DATA_CONTROL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let dc = *DATA_CONTROL.get_or_init(|| {
        let ok = wayland::data_control_available();
        if !ok {
            log::info!("the compositor has no data-control protocol (GNOME?): using the clipboard through Xwayland");
        }
        ok
    });
    if dc {
        return Ok(true);
    }
    if std::env::var_os("DISPLAY").is_none() {
        anyhow::bail!("this compositor lets no background app use the clipboard (no ext-data-control or wlr-data-control protocol) and Xwayland is not available");
    }
    Ok(false)
}

/// What a short-lived process (the command line) puts on the clipboard with
/// [`serve_blocking`].
#[derive(Debug, Clone, PartialEq)]
pub enum Payload {
    Text(String),
    ImagePng(Vec<u8>),
}

#[cfg(target_os = "linux")]
fn text_entries(text: String) -> Vec<(String, Vec<u8>)> {
    let bytes = text.into_bytes();
    vec![
        ("text/plain;charset=utf-8".to_string(), bytes.clone()),
        ("UTF8_STRING".to_string(), bytes.clone()),
        ("text/plain".to_string(), bytes.clone()),
        ("STRING".to_string(), bytes.clone()),
        ("TEXT".to_string(), bytes),
    ]
}

/// Formats and sizes for log messages, never the contents.
#[cfg(target_os = "linux")]
fn entries_text(entries: &[(String, Vec<u8>)]) -> String {
    entries.iter().map(|(mime, data)| format!("{mime} ({} bytes)", data.len())).collect::<Vec<_>>().join(", ")
}

/// Own the clipboard from the calling thread until another client replaces it, for a
/// process that would otherwise exit right after copying (on Wayland and X11 the data is
/// served by its owner, it is not stored anywhere). `ready` runs once the clipboard is
/// ours. On Windows and macOS the system keeps the data and this returns at once.
pub fn serve_blocking(payload: Payload, ready: impl FnOnce()) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        let entries = match payload {
            Payload::Text(t) => text_entries(t),
            Payload::ImagePng(png) => vec![("image/png".to_string(), png)],
        };
        if use_wayland()? { wayland::serve_blocking(entries, ready) } else { x11::serve_blocking(entries, ready) }
    }
    #[cfg(any(windows, target_os = "macos"))]
    {
        match payload {
            Payload::Text(t) => native::set_text(t)?,
            Payload::ImagePng(png) => native::set_image_png(png)?,
        }
        ready();
        Ok(())
    }
}

/// Put a PNG image on the clipboard.
pub fn set_image_png(png: Vec<u8>) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        let entries = vec![("image/png".to_string(), png)];
        if use_wayland()? { wayland::set(entries) } else { x11::set(entries) }
    }
    #[cfg(any(windows, target_os = "macos"))]
    {
        native::set_image_png(png)
    }
}

pub fn set_text(text: String) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        let entries = text_entries(text);
        if use_wayland()? { wayland::set(entries) } else { x11::set(entries) }
    }
    #[cfg(any(windows, target_os = "macos"))]
    {
        native::set_text(text)
    }
}

/// Put a list of files on the clipboard (paste into file managers / chat apps).
pub fn set_files(paths: Vec<PathBuf>) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        let (uri_list, gnome) = file_list_payloads(&paths);
        let entries = vec![
            ("text/uri-list".to_string(), uri_list.clone().into_bytes()),
            ("x-special/gnome-copied-files".to_string(), gnome.into_bytes()),
            ("application/x-kde-cutselection".to_string(), b"0".to_vec()),
            ("text/plain;charset=utf-8".to_string(), uri_list.into_bytes()),
        ];
        if use_wayland()? { wayland::set(entries) } else { x11::set(entries) }
    }
    #[cfg(any(windows, target_os = "macos"))]
    {
        native::set_files(paths)
    }
}

/// Read the clipboard, preferring files, then images, then text.
pub fn get() -> Result<ClipboardContent> {
    #[cfg(target_os = "linux")]
    {
        #[allow(clippy::type_complexity)]
        let reader: &dyn Fn(&[&str], usize) -> Result<Option<(String, Vec<u8>)>> =
            if use_wayland()? { &wayland::get } else { &x11::get };
        if let Some((_, data)) = reader(&["text/uri-list"], MAX_TEXT)? {
            let files = parse_uri_list(&String::from_utf8_lossy(&data));
            if !files.is_empty() {
                log::debug!("clipboard: read {} file(s)", files.len());
                return Ok(ClipboardContent::Files(files));
            }
        }
        if let Some((mime, data)) =
            reader(&["image/png", "image/jpeg", "image/webp", "image/bmp", "image/gif", "image/tiff"], MAX_IMAGE)?
        {
            log::debug!("clipboard: read {mime}, {} bytes", data.len());
            return Ok(ClipboardContent::Image { data, mime });
        }
        if let Some((mime, data)) = reader(&["text/plain;charset=utf-8", "UTF8_STRING", "text/plain", "STRING"], MAX_TEXT)? {
            log::debug!("clipboard: read {mime}, {} bytes", data.len());
            return Ok(ClipboardContent::Text(String::from_utf8_lossy(&data).into_owned()));
        }
        log::debug!("clipboard: nothing in it that can be used");
        Ok(ClipboardContent::Empty)
    }
    #[cfg(any(windows, target_os = "macos"))]
    {
        native::get()
    }
}

/// `text/uri-list` (CRLF separated) and GNOME's `copy\n<uris>` payloads.
pub fn file_list_payloads(paths: &[PathBuf]) -> (String, String) {
    let uris: Vec<String> = paths.iter().map(|p| crate::util::file_uri(p)).collect();
    let uri_list = uris.iter().map(|u| format!("{u}\r\n")).collect::<String>();
    let gnome = format!("copy\n{}", uris.join("\n"));
    (uri_list, gnome)
}

/// Parse a `text/uri-list`, keeping only local `file://` entries.
pub fn parse_uri_list(s: &str) -> Vec<PathBuf> {
    s.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(crate::util::path_from_file_uri)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_list() {
        let paths = vec![PathBuf::from("/tmp/a b.png"), PathBuf::from("/x/y")];
        let (list, gnome) = file_list_payloads(&paths);
        assert_eq!(list, "file:///tmp/a%20b.png\r\nfile:///x/y\r\n");
        assert_eq!(gnome, "copy\nfile:///tmp/a%20b.png\nfile:///x/y");
        assert_eq!(parse_uri_list(&list), paths);
        assert_eq!(parse_uri_list("# comment\nhttp://x\nfile:///z\n"), vec![PathBuf::from("/z")]);
    }
}
