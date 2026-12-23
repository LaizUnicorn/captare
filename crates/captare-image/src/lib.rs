//! Image processing for Captare: the annotation document model and renderer, image
//! effects, encoding/decoding with safety limits, and image tools (combine, split,
//! scrolling-capture stitching, …).
//!
//! All raster work uses straight-alpha [`image::RgbaImage`] at the API boundary and
//! premultiplied [`tiny_skia::Pixmap`] internally for anti-aliased vector drawing.

// Fixed-size `chunks_exact(4)` reads clearer than `as_chunks` for RGBA pixels here.
#![allow(clippy::chunks_exact_to_as_chunks)]

pub mod annotate;
pub mod effects;
pub mod encode;
pub mod ops;
pub mod sheet;
pub mod metadata;
pub mod text;
pub mod tools;

pub use captare_core::effects::{
    Anchor, BorderType, CanvasMarginMode, DashStyle, EffectPreset, Gradient, ImageEffect, ImageSizeMode, ParamInfo, ParamKind,
    ProportionsMethod, ResizeMode, Rgba,
};
pub use image::RgbaImage;

/// Largest width or height we will ever allocate or decode.
pub const MAX_DIMENSION: u32 = 32_768;
/// Largest pixel count we will ever allocate or decode (512 megapixels).
pub const MAX_PIXELS: u64 = 512 * 1024 * 1024;

/// Whether a `w`×`h` image is within the allocation limits.
pub fn size_ok(w: u32, h: u32) -> bool {
    w <= MAX_DIMENSION && h <= MAX_DIMENSION && (w as u64) * (h as u64) <= MAX_PIXELS
}

/// Clamp requested output dimensions into the allowed range (at least 1×1).
pub(crate) fn clamp_size(w: u64, h: u64) -> (u32, u32) {
    let asked = (w, h);
    let mut w = w.clamp(1, MAX_DIMENSION as u64);
    let mut h = h.clamp(1, MAX_DIMENSION as u64);
    while w * h > MAX_PIXELS {
        w = (w / 2).max(1);
        h = (h / 2).max(1);
    }
    if w < asked.0 || h < asked.1 {
        log::debug!("an image of {}×{} would be too large; limited to {w}×{h}", asked.0, asked.1);
    }
    (w as u32, h as u32)
}

pub(crate) fn skia_color(c: Rgba) -> tiny_skia::Color {
    let [r, g, b, a] = c.0;
    tiny_skia::Color::from_rgba8(r, g, b, a)
}

/// Convert a straight-alpha image into a premultiplied pixmap. Returns `None` for 0-sized
/// images.
pub fn to_pixmap(img: &RgbaImage) -> Option<tiny_skia::Pixmap> {
    let mut pm = tiny_skia::Pixmap::new(img.width(), img.height())?;
    for (dst, src) in pm.data_mut().chunks_exact_mut(4).zip(img.as_raw().chunks_exact(4)) {
        let a = src[3] as u16;
        if a == 255 {
            dst.copy_from_slice(src);
        } else {
            dst[0] = premul(src[0], a);
            dst[1] = premul(src[1], a);
            dst[2] = premul(src[2], a);
            dst[3] = src[3];
        }
    }
    Some(pm)
}

/// Convert a premultiplied pixmap back to a straight-alpha image.
pub fn from_pixmap(pm: &tiny_skia::Pixmap) -> RgbaImage {
    let mut out = Vec::with_capacity(pm.data().len());
    for px in pm.data().chunks_exact(4) {
        let a = px[3];
        match a {
            255 => out.extend_from_slice(px),
            0 => out.extend_from_slice(&[0, 0, 0, 0]),
            _ => {
                let un = |c: u8| ((c as u32 * 255 + a as u32 / 2) / a as u32).min(255) as u8;
                out.extend_from_slice(&[un(px[0]), un(px[1]), un(px[2]), a]);
            }
        }
    }
    RgbaImage::from_raw(pm.width(), pm.height(), out).expect("pixmap size matches")
}

#[inline]
fn premul(c: u8, a: u16) -> u8 {
    ((c as u16 * a + 127) / 255) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pixmap_round_trip() {
        let mut img = RgbaImage::new(3, 1);
        img.put_pixel(0, 0, image::Rgba([255, 0, 0, 255]));
        img.put_pixel(1, 0, image::Rgba([0, 200, 100, 128]));
        img.put_pixel(2, 0, image::Rgba([10, 20, 30, 0]));
        let back = from_pixmap(&to_pixmap(&img).unwrap());
        assert_eq!(back.get_pixel(0, 0).0, [255, 0, 0, 255]);
        let p = back.get_pixel(1, 0).0;
        assert!(p[1].abs_diff(200) <= 2 && p[2].abs_diff(100) <= 2 && p[3] == 128);
        assert_eq!(back.get_pixel(2, 0).0, [0, 0, 0, 0]);
        assert!(to_pixmap(&RgbaImage::new(0, 5)).is_none());
    }

    #[test]
    fn clamp_sizes() {
        assert_eq!(clamp_size(0, 0), (1, 1));
        let (w, h) = clamp_size(100_000, 100_000);
        assert!(size_ok(w, h));
    }
}
