//! Geometry: resize, rotate, crop, canvas, skew and rounded corners.

use super::*;

pub(super) fn rotate(img: &RgbaImage, degrees: f32) -> RgbaImage {
    let d = finite(degrees, 0.0).rem_euclid(360.0);
    let near = |t: f32| (d - t).abs() < 0.01;
    if near(0.0) || near(360.0) {
        return img.clone();
    }
    if near(90.0) {
        return imageops::rotate90(img);
    }
    if near(180.0) {
        return imageops::rotate180(img);
    }
    if near(270.0) {
        return imageops::rotate270(img);
    }
    let (w, h) = (img.width() as f32, img.height() as f32);
    let (s, c) = d.to_radians().sin_cos();
    let nw = (w * c.abs() + h * s.abs()).ceil();
    let nh = (w * s.abs() + h * c.abs()).ceil();
    let (nw, nh) = clamp_size(nw as u64, nh as u64);
    let (Some(src), Some(mut dst)) = (to_pixmap(img), Pixmap::new(nw, nh)) else { return img.clone() };
    let t = Transform::from_translate(nw as f32 / 2.0, nh as f32 / 2.0)
        .pre_rotate(d)
        .pre_translate(-w / 2.0, -h / 2.0);
    let paint = PixmapPaint { quality: tiny_skia::FilterQuality::Bicubic, ..Default::default() };
    dst.draw_pixmap(0, 0, src.as_ref(), &paint, t, None);
    from_pixmap(&dst)
}

pub(super) fn auto_crop(img: &RgbaImage, tolerance: u8) -> RgbaImage {
    let reference = *img.get_pixel(0, 0);
    let t = tolerance as i32;
    let same = |p: &Px<u8>| p.0.iter().zip(reference.0.iter()).all(|(a, b)| (*a as i32 - *b as i32).abs() <= t);
    let (w, h) = img.dimensions();
    let row_blank = |y: u32| (0..w).all(|x| same(img.get_pixel(x, y)));
    let col_blank = |x: u32, y0: u32, y1: u32| (y0..y1).all(|y| same(img.get_pixel(x, y)));
    let mut top = 0;
    while top < h && row_blank(top) {
        top += 1;
    }
    if top == h {
        return img.clone();
    }
    let mut bottom = h;
    while bottom > top && row_blank(bottom - 1) {
        bottom -= 1;
    }
    let mut left = 0;
    while left < w && col_blank(left, top, bottom) {
        left += 1;
    }
    let mut right = w;
    while right > left && col_blank(right - 1, top, bottom) {
        right -= 1;
    }
    imageops::crop_imm(img, left, top, right - left, bottom - top).to_image()
}

/// Rounded rectangle path.
pub(crate) fn rounded_rect(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<tiny_skia::Path> {
    if !(w > 0.0 && h > 0.0) {
        return None;
    }
    let r = r.max(0.0).min(w / 2.0).min(h / 2.0);
    if r < 0.5 {
        return Some(PathBuilder::from_rect(tiny_skia::Rect::from_xywh(x, y, w, h)?));
    }
    // Cubic approximation of circular arcs.
    let k = r * 0.552_284_8;
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.cubic_to(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.cubic_to(x + r - k, y + h, x, y + h - r + k, x, y + h - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    pb.close();
    pb.finish()
}

pub(super) fn rounded_corners(img: RgbaImage, radius: f32) -> RgbaImage {
    if radius < 0.5 {
        return img;
    }
    let (w, h) = img.dimensions();
    let (Some(mut pm), Some(mut mask)) = (to_pixmap(&img), Mask::new(w, h)) else { return img };
    let Some(path) = rounded_rect(0.0, 0.0, w as f32, h as f32, radius) else { return img };
    mask.fill_path(&path, FillRule::Winding, true, Transform::identity());
    pm.apply_mask(&mask);
    from_pixmap(&pm)
}

/// Grow the canvas by `pad` on every side, filled with `color`.
pub(super) fn expand(img: &RgbaImage, pad: u32, color: Rgba, _radius: f32) -> RgbaImage {
    if pad == 0 {
        return img.clone();
    }
    let (w, h) = clamp_size(img.width() as u64 + 2 * pad as u64, img.height() as u64 + 2 * pad as u64);
    let mut out = RgbaImage::from_pixel(w, h, Px(color.0));
    overlay(&mut out, img, pad as i64, pad as i64);
    out
}

/// Alpha-composite `top` onto `dst` at (x, y).
pub(super) fn overlay(dst: &mut RgbaImage, top: &RgbaImage, x: i64, y: i64) {
    imageops::overlay(dst, top, x, y);
}

pub(super) fn resize(img: &RgbaImage, width: u32, height: u32, keep_aspect: bool, mode: ResizeMode) -> RgbaImage {
    let (iw, ih) = (img.width() as f64, img.height() as f64);
    let (w, h) = match (width, height) {
        (0, 0) => return img.clone(),
        (w, 0) => (w as f64, ih * w as f64 / iw),
        (0, h) => (iw * h as f64 / ih, h as f64),
        (w, h) if keep_aspect => {
            let s = (w as f64 / iw).min(h as f64 / ih);
            (iw * s, ih * s)
        }
        (w, h) => (w as f64, h as f64),
    };
    let bigger = w > iw || h > ih;
    let smaller = w < iw || h < ih;
    match mode {
        ResizeMode::ResizeIfBigger if !smaller => return img.clone(),
        ResizeMode::ResizeIfSmaller if !bigger => return img.clone(),
        _ => {}
    }
    let (w, h) = clamp_size(w.round() as u64, h.round() as u64);
    crate::ops::resize(img, w, h, imageops::FilterType::Lanczos3)
}

/// ShareX Rotate: upsize (grow canvas), or keep size and clip, or keep size and shrink.
pub(super) fn rotate_ex(img: &RgbaImage, degrees: f32, upsize: bool, clip: bool) -> RgbaImage {
    let rotated = rotate(img, degrees);
    if upsize || rotated.dimensions() == img.dimensions() {
        return rotated;
    }
    let (w, h) = img.dimensions();
    if clip {
        let x = (rotated.width() as i64 - w as i64) / 2;
        let y = (rotated.height() as i64 - h as i64) / 2;
        let mut out = RgbaImage::new(w, h);
        overlay(&mut out, &rotated, -x, -y);
        out
    } else {
        // Shrink the rotated image so it fits the original canvas.
        let s = (w as f32 / rotated.width() as f32).min(h as f32 / rotated.height() as f32);
        let (sw, sh) = clamp_size((rotated.width() as f32 * s).round() as u64, (rotated.height() as f32 * s).round() as u64);
        let small = crate::ops::resize(&rotated, sw, sh, imageops::FilterType::CatmullRom);
        let mut out = RgbaImage::new(w, h);
        overlay(&mut out, &small, (w as i64 - sw as i64) / 2, (h as i64 - sh as i64) / 2);
        out
    }
}

/// Grow (or with negative margins, shrink) the canvas.
pub(super) fn canvas(img: &RgbaImage, margins: [i32; 4], mode: CanvasMarginMode, color: Rgba) -> RgbaImage {
    let (w, h) = (img.width() as i64, img.height() as i64);
    let [l, t, r, b] = margins.map(|m| m.clamp(-100_000, 100_000) as i64);
    let (l, t, r, b) = match mode {
        CanvasMarginMode::AbsoluteSize => (l, t, r, b),
        CanvasMarginMode::PercentageOfCanvas => (w * l / 100, h * t / 100, w * r / 100, h * b / 100),
    };
    let nw = w + l + r;
    let nh = h + t + b;
    if nw < 1 || nh < 1 {
        return img.clone();
    }
    let (nw, nh) = clamp_size(nw as u64, nh as u64);
    let mut out = RgbaImage::from_pixel(nw, nh, Px(color.0));
    overlay(&mut out, img, l, t);
    out
}

pub(super) fn force_proportions(img: &RgbaImage, pw: u32, ph: u32, method: ProportionsMethod, fill: Rgba) -> RgbaImage {
    let (pw, ph) = (pw.max(1) as f64, ph.max(1) as f64);
    let (w, h) = (img.width() as f64, img.height() as f64);
    let target = pw / ph;
    let current = w / h;
    if (current - target).abs() < 1e-3 {
        return img.clone();
    }
    match method {
        ProportionsMethod::Grow => {
            let (nw, nh) = if current < target { ((h * target).round(), h) } else { (w, (w / target).round()) };
            let (nw, nh) = clamp_size(nw as u64, nh as u64);
            let mut out = RgbaImage::from_pixel(nw, nh, Px(fill.0));
            overlay(&mut out, img, (nw as i64 - w as i64) / 2, (nh as i64 - h as i64) / 2);
            out
        }
        ProportionsMethod::Crop => {
            let (nw, nh) = if current > target { ((h * target).round(), h) } else { (w, (w / target).round()) };
            let (nw, nh) = ((nw as u32).clamp(1, w as u32), (nh as u32).clamp(1, h as u32));
            imageops::crop_imm(img, (w as u32 - nw) / 2, (h as u32 - nh) / 2, nw, nh).to_image()
        }
    }
}

/// Skew by `hx` pixels left→right over the height and `vy` pixels top→bottom over the width.
pub(super) fn skew(img: &RgbaImage, hx: i32, vy: i32) -> RgbaImage {
    let (hx, vy) = (hx.clamp(-16384, 16384), vy.clamp(-16384, 16384));
    if hx == 0 && vy == 0 {
        return img.clone();
    }
    let (w, h) = (img.width() as f32, img.height() as f32);
    let (nw, nh) = clamp_size((w + hx.unsigned_abs() as f32) as u64, (h + vy.unsigned_abs() as f32) as u64);
    let (Some(src), Some(mut dst)) = (to_pixmap(img), Pixmap::new(nw, nh)) else { return img.clone() };
    let kx = hx as f32 / h;
    let ky = vy as f32 / w;
    let tx = if hx < 0 { -hx as f32 } else { 0.0 };
    let ty = if vy < 0 { -vy as f32 } else { 0.0 };
    let t = Transform::from_row(1.0, ky, kx, 1.0, tx, ty);
    let paint = PixmapPaint { quality: tiny_skia::FilterQuality::Bicubic, ..Default::default() };
    dst.draw_pixmap(0, 0, src.as_ref(), &paint, t, None);
    from_pixmap(&dst)
}
