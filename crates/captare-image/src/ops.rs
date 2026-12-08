//! Whole-image editor operations (ShareX image editor's "Image" menu:
//! crop, auto crop, resize image, resize canvas, rotate 90/180/custom, flip).
//!
//! Every function takes the source image by reference and returns a new image; none of
//! them panic on empty images or extreme parameters.

use image::{imageops, Rgba as Px, RgbaImage};

use crate::{clamp_size, Anchor, Rgba};
use captare_core::Rect;

/// Resampling filter for [`resize_image`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum ResizeFilter {
    Nearest,
    Bilinear,
    #[default]
    Bicubic,
    Lanczos,
}

impl ResizeFilter {
    fn image(self) -> imageops::FilterType {
        match self {
            ResizeFilter::Nearest => imageops::FilterType::Nearest,
            ResizeFilter::Bilinear => imageops::FilterType::Triangle,
            ResizeFilter::Bicubic => imageops::FilterType::CatmullRom,
            ResizeFilter::Lanczos => imageops::FilterType::Lanczos3,
        }
    }
}

/// Which dimension drives the size when keeping the aspect ratio
/// (ShareX `ResizeImageEffectAspectRatioAnchor`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum AspectAnchor {
    Width,
    Height,
    /// Fit inside `width`×`height`.
    #[default]
    LargestDimension,
}

/// Target size for [`resize_image`]: 0 in one dimension keeps the aspect ratio.
pub fn resize_target(src: (u32, u32), width: u32, height: u32, keep_aspect: bool, anchor: AspectAnchor) -> (u32, u32) {
    let (iw, ih) = (src.0.max(1) as f64, src.1.max(1) as f64);
    let (w, h) = match (width, height) {
        (0, 0) => (iw, ih),
        (w, 0) => (w as f64, ih * w as f64 / iw),
        (0, h) => (iw * h as f64 / ih, h as f64),
        (w, h) if keep_aspect => match anchor {
            AspectAnchor::Width => (w as f64, ih * w as f64 / iw),
            AspectAnchor::Height => (iw * h as f64 / ih, h as f64),
            AspectAnchor::LargestDimension => {
                let s = (w as f64 / iw).min(h as f64 / ih);
                (iw * s, ih * s)
            }
        },
        (w, h) => (w as f64, h as f64),
    };
    clamp_size(w.round().max(1.0) as u64, h.round().max(1.0) as u64)
}

pub fn resize_image(img: &RgbaImage, width: u32, height: u32, keep_aspect: bool, anchor: AspectAnchor, filter: ResizeFilter) -> RgbaImage {
    if img.width() == 0 || img.height() == 0 {
        return img.clone();
    }
    let (w, h) = resize_target(img.dimensions(), width, height, keep_aspect, anchor);
    if (w, h) == img.dimensions() {
        return img.clone();
    }
    resize(img, w, h, filter.image())
}

type Weighted = image::ImageBuffer<Px<u16>, Vec<u16>>;

/// The colours multiplied by their alpha, so that see-through pixels have no part in a mix;
/// `None` for an opaque picture, which needs none of that.
pub(crate) fn weighted(img: &RgbaImage) -> Option<Weighted> {
    if img.pixels().all(|p| p[3] == 255) {
        return None;
    }
    let data = img.pixels().flat_map(|p| [p[0], p[1], p[2], 255].map(|c| c as u16 * p[3] as u16)).collect();
    Weighted::from_raw(img.width(), img.height(), data)
}

/// The inverse of [`weighted`].
pub(crate) fn unweighted(img: &Weighted) -> RgbaImage {
    let mut out = RgbaImage::new(img.width(), img.height());
    for (o, i) in out.pixels_mut().zip(img.pixels()) {
        let a = i[3] as u32;
        let alpha = ((a + 127) / 255).min(255) as u8;
        if alpha > 0 {
            let c = |c: u16| ((c as u32 * 255 + a / 2) / a).min(255) as u8;
            *o = Px([c(i[0]), c(i[1]), c(i[2]), alpha]);
        }
    }
    out
}

/// `imageops::resize` without dark edges around transparent parts.
pub fn resize(img: &RgbaImage, w: u32, h: u32, filter: imageops::FilterType) -> RgbaImage {
    match weighted(img) {
        Some(p) if filter != imageops::FilterType::Nearest => unweighted(&imageops::resize(&p, w, h, filter)),
        _ => imageops::resize(img, w, h, filter),
    }
}

/// Scale by a percentage (100 = unchanged).
pub fn scale_image(img: &RgbaImage, percent: f32, filter: ResizeFilter) -> RgbaImage {
    let p = if percent.is_finite() { percent.clamp(1.0, 1000.0) } else { 100.0 } / 100.0;
    let w = (img.width() as f32 * p).round().max(1.0) as u32;
    let h = (img.height() as f32 * p).round().max(1.0) as u32;
    resize_image(img, w, h, false, AspectAnchor::LargestDimension, filter)
}

/// Add (or with negative values remove) margins around the canvas.
pub fn resize_canvas_margins(img: &RgbaImage, top: i32, right: i32, bottom: i32, left: i32, fill: Rgba) -> RgbaImage {
    let nw = img.width() as i64 + left as i64 + right as i64;
    let nh = img.height() as i64 + top as i64 + bottom as i64;
    if nw < 1 || nh < 1 {
        return img.clone();
    }
    let (nw, nh) = clamp_size(nw as u64, nh as u64);
    let mut out = RgbaImage::from_pixel(nw, nh, Px(fill.0));
    imageops::overlay(&mut out, img, left as i64, top as i64);
    out
}

/// Set the canvas to `width`×`height`, placing the image at `anchor`.
pub fn resize_canvas(img: &RgbaImage, width: u32, height: u32, anchor: Anchor, fill: Rgba) -> RgbaImage {
    let (nw, nh) = clamp_size(width.max(1) as u64, height.max(1) as u64);
    let (dw, dh) = (nw as i64 - img.width() as i64, nh as i64 - img.height() as i64);
    let x = match anchor {
        Anchor::TopLeft | Anchor::Left | Anchor::BottomLeft => 0,
        Anchor::Top | Anchor::Center | Anchor::Bottom => dw / 2,
        _ => dw,
    };
    let y = match anchor {
        Anchor::TopLeft | Anchor::Top | Anchor::TopRight => 0,
        Anchor::Left | Anchor::Center | Anchor::Right => dh / 2,
        _ => dh,
    };
    let mut out = RgbaImage::from_pixel(nw, nh, Px(fill.0));
    imageops::overlay(&mut out, img, x, y);
    out
}

/// Crop to `r` (clamped to the image).
pub fn crop(img: &RgbaImage, r: Rect) -> RgbaImage {
    crate::tools::crop(img, r)
}

/// Trim uniform borders whose color is within `tolerance` of the top-left pixel.
pub fn auto_crop(img: &RgbaImage, tolerance: u8) -> RgbaImage {
    if img.width() == 0 || img.height() == 0 {
        return img.clone();
    }
    crate::effects::apply_one(img.clone(), &crate::ImageEffect::AutoCrop { tolerance })
}

pub fn rotate_90_cw(img: &RgbaImage) -> RgbaImage {
    imageops::rotate90(img)
}

pub fn rotate_90_ccw(img: &RgbaImage) -> RgbaImage {
    imageops::rotate270(img)
}

pub fn rotate_180(img: &RgbaImage) -> RgbaImage {
    imageops::rotate180(img)
}

/// Rotate by any angle (degrees, clockwise). `auto_resize` grows the canvas so nothing
/// is clipped; otherwise the canvas size is kept and corners are clipped.
pub fn rotate(img: &RgbaImage, degrees: f32, auto_resize: bool) -> RgbaImage {
    if img.width() == 0 || img.height() == 0 {
        return img.clone();
    }
    crate::effects::apply_one(img.clone(), &crate::ImageEffect::Rotate { degrees, upsize: auto_resize, clip: true })
}

pub fn flip_horizontal(img: &RgbaImage) -> RgbaImage {
    imageops::flip_horizontal(img)
}

pub fn flip_vertical(img: &RgbaImage) -> RgbaImage {
    imageops::flip_vertical(img)
}

/// Remove a horizontal (`columns` = false: rows `from..to`) or vertical
/// (`columns` = true: columns `from..to`) strip and join the rest (ShareX "Cut out").
pub fn cut_out(img: &RgbaImage, columns: bool, from: u32, to: u32) -> RgbaImage {
    let (w, h) = img.dimensions();
    let limit = if columns { w } else { h };
    let (a, b) = (from.min(to).min(limit), from.max(to).min(limit));
    let cut = b - a;
    if cut == 0 || cut >= limit {
        return img.clone();
    }
    if columns {
        RgbaImage::from_fn(w - cut, h, |x, y| *img.get_pixel(if x < a { x } else { x + cut }, y))
    } else {
        RgbaImage::from_fn(w, h - cut, |x, y| *img.get_pixel(x, if y < a { y } else { y + cut }))
    }
}

/// Edge treatment for [`cut_out_with`] (ShareX `CutOutEffectType`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum CutOutEffect {
    #[default]
    None,
    ZigZag,
    TornEdge,
    Wave,
}

impl CutOutEffect {
    /// Depth (pixels eaten from the edge) at position `t` along an edge.
    fn depth(self, t: u32, size: f32) -> f32 {
        let t = t as f32;
        match self {
            CutOutEffect::None => 0.0,
            CutOutEffect::ZigZag => {
                let period = size * 2.0;
                let f = (t / period).fract();
                size * (1.0 - (2.0 * f - 1.0).abs())
            }
            CutOutEffect::TornEdge => {
                // Deterministic pseudo-random depths every `size` pixels, joined linearly.
                let step = size.max(2.0);
                let k = (t / step).floor() as u32;
                let f = t / step - k as f32;
                let rnd = |i: u32| {
                    let mut x = i.wrapping_mul(0x9E37_79B9) ^ 0x85EB_CA6B;
                    x ^= x >> 15;
                    x = x.wrapping_mul(0x2C1B_3C6D);
                    x ^= x >> 12;
                    (x % 1000) as f32 / 1000.0
                };
                size * (rnd(k) * (1.0 - f) + rnd(k + 1) * f)
            }
            CutOutEffect::Wave => size * 0.5 * (1.0 + (t / (size * 5.0) * std::f32::consts::TAU).sin()),
        }
    }
}

/// Fill the part of `img` beyond a jagged line `depth(t)` pixels in from one edge with
/// `bg` (anti-aliased). `far` = right/bottom edge, otherwise left/top.
fn tear_edge(img: &mut RgbaImage, columns: bool, far: bool, effect: CutOutEffect, size: f32, bg: Rgba) {
    let (w, h) = img.dimensions();
    let (len, across) = if columns { (h, w) } else { (w, h) };
    for t in 0..len {
        let d = effect.depth(t, size).min(across as f32);
        let full = d.floor() as u32;
        for k in 0..=full.min(across.saturating_sub(1)) {
            let cover = if k < full { 1.0 } else { d - full as f32 };
            if cover <= 0.0 {
                continue;
            }
            let i = if far { across - 1 - k } else { k };
            let (x, y) = if columns { (i, t) } else { (t, i) };
            let p = img.get_pixel_mut(x, y);
            for c in 0..4 {
                p.0[c] = (p.0[c] as f32 * (1.0 - cover) + bg.0[c] as f32 * cover).round() as u8;
            }
        }
    }
}

/// [`cut_out`] with ShareX's edge effects: the two remaining parts get zig-zag, torn or
/// wavy edges where they meet, the bitten-off parts filled with `bg`.
pub fn cut_out_with(img: &RgbaImage, columns: bool, from: u32, to: u32, effect: CutOutEffect, size: u32, bg: Rgba) -> RgbaImage {
    let (w, h) = img.dimensions();
    let limit = if columns { w } else { h };
    let (a, b) = (from.min(to).min(limit), from.max(to).min(limit));
    if b - a == 0 || b - a >= limit {
        return img.clone();
    }
    if effect == CutOutEffect::None || size == 0 {
        return cut_out(img, columns, a, b);
    }
    let size = size.min(256) as f32;
    let part = |x0: u32, len: u32| {
        if columns { imageops::crop_imm(img, x0, 0, len, h).to_image() } else { imageops::crop_imm(img, 0, x0, w, len).to_image() }
    };
    let mut first = (a > 0).then(|| part(0, a));
    let mut second = (b < limit).then(|| part(b, limit - b));
    if let Some(f) = first.as_mut() {
        tear_edge(f, columns, true, effect, size, bg);
    }
    if let Some(s) = second.as_mut() {
        tear_edge(s, columns, false, effect, size, bg);
    }
    match (first, second) {
        (Some(f), Some(s)) => {
            let (nw, nh) = if columns { (f.width() + s.width(), h) } else { (w, f.height() + s.height()) };
            let mut out = RgbaImage::new(nw, nh);
            imageops::replace(&mut out, &f, 0, 0);
            if columns {
                imageops::replace(&mut out, &s, f.width() as i64, 0);
            } else {
                imageops::replace(&mut out, &s, 0, f.height() as i64);
            }
            out
        }
        (Some(f), None) => f,
        (None, Some(s)) => s,
        (None, None) => img.clone(),
    }
}

/// A new `w`×`h` image filled with `color` (ShareX "New image").
pub fn new_image(w: u32, h: u32, color: Rgba) -> RgbaImage {
    let (w, h) = clamp_size(w.max(1) as u64, h.max(1) as u64);
    RgbaImage::from_pixel(w, h, Px(color.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn img(w: u32, h: u32) -> RgbaImage {
        RgbaImage::from_fn(w, h, |x, y| Px([(x * 10) as u8, (y * 10) as u8, 0, 255]))
    }

    #[test]
    fn resize_and_scale() {
        let i = img(40, 20);
        assert_eq!(resize_image(&i, 20, 0, true, AspectAnchor::LargestDimension, ResizeFilter::Bicubic).dimensions(), (20, 10));
        assert_eq!(resize_image(&i, 100, 100, true, AspectAnchor::LargestDimension, ResizeFilter::Lanczos).dimensions(), (100, 50));
        assert_eq!(resize_image(&i, 100, 100, true, AspectAnchor::Height, ResizeFilter::Nearest).dimensions(), (200, 100));
        assert_eq!(resize_image(&i, 30, 30, false, AspectAnchor::Width, ResizeFilter::Bilinear).dimensions(), (30, 30));
        assert_eq!(scale_image(&i, 50.0, ResizeFilter::Bicubic).dimensions(), (20, 10));
        assert_eq!(resize_image(&RgbaImage::new(0, 0), 10, 10, true, AspectAnchor::Width, ResizeFilter::Bicubic).dimensions(), (0, 0));
    }

    #[test]
    fn canvas_ops() {
        let i = img(10, 10);
        let c = resize_canvas(&i, 20, 30, Anchor::BottomRight, Rgba::WHITE);
        assert_eq!(c.dimensions(), (20, 30));
        assert_eq!(c.get_pixel(0, 0).0, [255, 255, 255, 255]);
        assert_eq!(c.get_pixel(19, 29), i.get_pixel(9, 9));
        let m = resize_canvas_margins(&i, 1, 2, 3, 4, Rgba::TRANSPARENT);
        assert_eq!(m.dimensions(), (16, 14));
        assert_eq!(resize_canvas_margins(&i, -20, 0, 0, 0, Rgba::BLACK).dimensions(), (10, 10));
        let shrink = resize_canvas_margins(&i, -2, -2, -2, -2, Rgba::BLACK);
        assert_eq!(shrink.dimensions(), (6, 6));
    }

    #[test]
    fn rotate_flip_cut() {
        let i = img(30, 10);
        assert_eq!(rotate_90_cw(&i).dimensions(), (10, 30));
        assert_eq!(rotate_90_ccw(&i).dimensions(), (10, 30));
        assert_eq!(rotate_180(&i).get_pixel(0, 0), i.get_pixel(29, 9));
        assert!(rotate(&i, 30.0, true).width() > 30);
        assert_eq!(rotate(&i, 30.0, false).dimensions(), (30, 10));
        assert_eq!(flip_horizontal(&i).get_pixel(0, 0), i.get_pixel(29, 0));
        assert_eq!(flip_vertical(&i).get_pixel(0, 0), i.get_pixel(0, 9));
        let c = cut_out(&i, true, 10, 20);
        assert_eq!(c.dimensions(), (20, 10));
        assert_eq!(c.get_pixel(10, 0), i.get_pixel(20, 0));
        assert_eq!(cut_out(&i, false, 2, 5).dimensions(), (30, 7));
        assert_eq!(cut_out(&i, true, 0, 30).dimensions(), (30, 10), "cutting everything is a no-op");
        assert_eq!(crop(&i, Rect::new(5, 2, 10, 5)).dimensions(), (10, 5));
    }

    #[test]
    fn cut_out_edge_effects() {
        let i = RgbaImage::from_pixel(100, 40, Px([0, 0, 255, 255]));
        let bg = Rgba([255, 255, 255, 255]);
        for e in [CutOutEffect::ZigZag, CutOutEffect::TornEdge, CutOutEffect::Wave] {
            let c = cut_out_with(&i, true, 40, 60, e, 8, bg);
            assert_eq!(c.dimensions(), (80, 40), "{e:?}");
            // Far from the seam: untouched.
            assert_eq!(c.get_pixel(5, 20).0, [0, 0, 255, 255]);
            assert_eq!(c.get_pixel(75, 20).0, [0, 0, 255, 255]);
            // Along the seam some pixels were bitten off and filled with the background.
            let bitten = (0..40).filter(|y| c.get_pixel(39, *y).0[0] > 128 || c.get_pixel(40, *y).0[0] > 128).count();
            assert!(bitten > 5, "{e:?}: {bitten}");
            // Rows: same idea vertically.
            let r = cut_out_with(&i, false, 10, 20, e, 4, bg);
            assert_eq!(r.dimensions(), (100, 30));
        }
        // None is a plain cut; no-ops stay no-ops.
        assert_eq!(cut_out_with(&i, true, 40, 60, CutOutEffect::None, 8, bg), cut_out(&i, true, 40, 60));
        assert_eq!(cut_out_with(&i, true, 0, 100, CutOutEffect::Wave, 8, bg).dimensions(), (100, 40));
        // Cutting from the edge leaves only one torn part.
        assert_eq!(cut_out_with(&i, true, 0, 30, CutOutEffect::ZigZag, 6, bg).dimensions(), (70, 40));
        let n = new_image(3, 2, Rgba::WHITE);
        assert_eq!((n.dimensions(), n.get_pixel(2, 1).0), ((3, 2), [255, 255, 255, 255]));
    }

    #[test]
    fn transparent_pixels_do_not_darken_edges() {
        // White beside nothing, in a pattern no filter can line up with.
        let img = RgbaImage::from_fn(90, 90, |x, y| if (x / 7 + y / 5) % 2 == 0 { Px([255, 255, 255, 255]) } else { Px([0, 0, 0, 0]) });
        let light = |i: RgbaImage, what: &str| {
            assert!(i.pixels().any(|p| p[3] > 0 && p[3] < 255), "{what}");
            assert!(i.pixels().all(|p| p[3] == 0 || p.0[..3] == [255, 255, 255]), "{what}");
        };
        for f in [ResizeFilter::Bilinear, ResizeFilter::Bicubic, ResizeFilter::Lanczos] {
            light(resize_image(&img, 37, 41, false, AspectAnchor::Width, f), "smaller");
            light(resize_image(&img, 137, 141, false, AspectAnchor::Width, f), "larger");
        }
        light(crate::encode::thumbnail(&img, 40, 40), "thumbnail");
        light(crate::encode::thumbnail(&img, 19, 19), "small thumbnail");
        light(crate::effects::apply_one(img, &crate::ImageEffect::Scale { percent: 44.0 }), "effect");
    }
}
