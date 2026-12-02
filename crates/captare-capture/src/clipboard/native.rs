//! Windows / macOS clipboard via `arboard` (CF_DIB/PNG + CF_HDROP on Windows,
//! NSPasteboard on macOS).

use std::borrow::Cow;
use std::path::PathBuf;

use anyhow::{Context, Result};

use super::{ClipboardContent, MAX_IMAGE, MAX_TEXT};

fn cb() -> Result<arboard::Clipboard> {
    arboard::Clipboard::new().context("opening clipboard")
}

pub(super) fn set_image_png(png: Vec<u8>) -> Result<()> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(png)).with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_IMAGE as u64 * 2);
    reader.limits(limits);
    let rgba = reader.decode()?.to_rgba8();
    let (w, h) = rgba.dimensions();
    cb()?.set_image(arboard::ImageData { width: w as usize, height: h as usize, bytes: Cow::Owned(rgba.into_raw()) })?;
    Ok(())
}

pub(super) fn set_text(text: String) -> Result<()> {
    cb()?.set_text(text)?;
    Ok(())
}

pub(super) fn set_files(paths: Vec<PathBuf>) -> Result<()> {
    cb()?.set().file_list(&paths)?;
    Ok(())
}

pub(super) fn get() -> Result<ClipboardContent> {
    let mut c = cb()?;
    if let Ok(files) = c.get().file_list() {
        if !files.is_empty() {
            return Ok(ClipboardContent::Files(files));
        }
    }
    if let Ok(img) = c.get_image() {
        if img.bytes.len() <= MAX_IMAGE {
            if let Some(buf) = image::RgbaImage::from_raw(img.width as u32, img.height as u32, img.bytes.into_owned()) {
                let mut png = Vec::new();
                buf.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)?;
                return Ok(ClipboardContent::Image { data: png, mime: "image/png".into() });
            }
        }
    }
    if let Ok(t) = c.get_text() {
        if t.len() <= MAX_TEXT {
            return Ok(ClipboardContent::Text(t));
        }
    }
    Ok(ClipboardContent::Empty)
}
