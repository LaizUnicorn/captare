//! Windows / macOS clipboard via `arboard` (CF_DIB/PNG + CF_HDROP on Windows,
//! NSPasteboard on macOS).

use std::borrow::Cow;
use std::path::PathBuf;

use anyhow::{Context, Result};

use super::{ClipboardContent, MAX_IMAGE, MAX_TEXT};

fn cb() -> Result<arboard::Clipboard> {
    arboard::Clipboard::new().context("opening clipboard")
}

/// Log why a format could not be read, unless the clipboard just doesn't have it.
fn note_unread(what: &str, e: &arboard::Error) {
    if !matches!(e, arboard::Error::ContentNotAvailable) {
        log::warn!("clipboard: reading {what} failed: {e}");
    }
}

pub(super) fn set_image_png(png: Vec<u8>) -> Result<()> {
    let t = std::time::Instant::now();
    let size = png.len();
    let mut reader = image::ImageReader::new(std::io::Cursor::new(png)).with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_IMAGE as u64 * 2);
    reader.limits(limits);
    let rgba = reader.decode()?.to_rgba8();
    let (w, h) = rgba.dimensions();
    cb()?.set_image(arboard::ImageData { width: w as usize, height: h as usize, bytes: Cow::Owned(rgba.into_raw()) })?;
    log::debug!("clipboard: {w}x{h} image set (PNG of {size} bytes, {} ms)", t.elapsed().as_millis());
    Ok(())
}

pub(super) fn set_text(text: String) -> Result<()> {
    let size = text.len();
    cb()?.set_text(text)?;
    log::debug!("clipboard: text of {size} bytes set");
    Ok(())
}

pub(super) fn set_files(paths: Vec<PathBuf>) -> Result<()> {
    cb()?.set().file_list(&paths)?;
    log::debug!("clipboard: {} file(s) set", paths.len());
    Ok(())
}

pub(super) fn get() -> Result<ClipboardContent> {
    let mut c = cb()?;
    match c.get().file_list() {
        Ok(files) if !files.is_empty() => {
            log::debug!("clipboard: read {} file(s)", files.len());
            return Ok(ClipboardContent::Files(files));
        }
        Ok(_) => {}
        Err(e) => note_unread("files", &e),
    }
    match c.get_image() {
        Ok(img) if img.bytes.len() <= MAX_IMAGE => {
            let (w, h) = (img.width, img.height);
            if let Some(buf) = image::RgbaImage::from_raw(w as u32, h as u32, img.bytes.into_owned()) {
                let mut png = Vec::new();
                buf.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)?;
                log::debug!("clipboard: read a {w}x{h} image");
                return Ok(ClipboardContent::Image { data: png, mime: "image/png".into() });
            }
            log::warn!("clipboard: the {w}x{h} image is incomplete");
        }
        Ok(img) => log::warn!("clipboard: the {}x{} image is too large", img.width, img.height),
        Err(e) => note_unread("an image", &e),
    }
    match c.get_text() {
        Ok(t) if t.len() <= MAX_TEXT => {
            log::debug!("clipboard: read text of {} bytes", t.len());
            return Ok(ClipboardContent::Text(t));
        }
        Ok(t) => log::warn!("clipboard: the text is too large ({} bytes)", t.len()),
        Err(e) => note_unread("text", &e),
    }
    log::debug!("clipboard: nothing in it that can be used");
    Ok(ClipboardContent::Empty)
}
