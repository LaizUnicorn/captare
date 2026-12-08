//! Pure pixel-art operations: shapes, brushes, mirroring, fills, canvas transforms,
//! palette extraction and colour parsing. Everything here is UI-free and tested.

use image::RgbaImage;

pub(super) type Px = (i32, i32);
pub(super) type Color = [u8; 4];

/// Fill mode of the bucket tool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FillMode {
    /// Connected area of the same colour (4-connected).
    Contiguous,
    /// Every pixel of that colour in the image ("replace colour").
    Global,
}

/// The canvases to go back and forward to: at most 200, and only as many as fit in
/// [`History::MAX_BYTES`] (a large canvas takes 64 MiB a step).
#[derive(Default)]
pub(super) struct History {
    undo: Vec<RgbaImage>,
    redo: Vec<RgbaImage>,
}

impl History {
    const MAX_BYTES: usize = 512 << 20;

    /// Remember the canvas as it is before a change.
    pub(super) fn push(&mut self, canvas: RgbaImage) {
        self.push_within(canvas, Self::MAX_BYTES);
    }

    fn push_within(&mut self, canvas: RgbaImage, max_bytes: usize) {
        self.redo.clear();
        self.undo.push(canvas);
        // The newest step is always kept.
        let mut bytes = 0;
        let keep = self.undo.iter().rev().take(200).take_while(|c| {
            bytes += c.as_raw().len();
            bytes <= max_bytes
        });
        let keep = keep.count().max(1);
        self.undo.drain(..self.undo.len().saturating_sub(keep));
    }

    /// Forget the last remembered canvas (the change it was for didn't happen).
    pub(super) fn drop_last(&mut self) {
        self.undo.pop();
    }

    /// Put the previous canvas into `canvas`; `false` when there is none.
    pub(super) fn undo(&mut self, canvas: &mut RgbaImage) -> bool {
        Self::swap(&mut self.undo, &mut self.redo, canvas)
    }

    /// Put the next canvas into `canvas`; `false` when there is none.
    pub(super) fn redo(&mut self, canvas: &mut RgbaImage) -> bool {
        Self::swap(&mut self.redo, &mut self.undo, canvas)
    }

    fn swap(from: &mut Vec<RgbaImage>, to: &mut Vec<RgbaImage>, canvas: &mut RgbaImage) -> bool {
        let Some(c) = from.pop() else {
            return false;
        };
        to.push(std::mem::replace(canvas, c));
        true
    }
}

/// Where the old image sits when the canvas is resized.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Anchor {
    TopLeft,
    Center,
}

fn close(a: Color, b: Color, tol: u8) -> bool {
    tol == 0 && a == b || tol > 0 && a.iter().zip(b.iter()).all(|(x, y)| x.abs_diff(*y) <= tol)
}

/// Bucket fill from (x, y). `tol` is the per-channel tolerance. Returns pixels changed.
pub(super) fn flood_fill(img: &mut RgbaImage, x: i32, y: i32, color: Color, mode: FillMode, tol: u8) -> usize {
    let (w, h) = (img.width() as i32, img.height() as i32);
    if x < 0 || y < 0 || x >= w || y >= h {
        return 0;
    }
    let target = img.get_pixel(x as u32, y as u32).0;
    if target == color {
        return 0;
    }
    let mut n = 0;
    if mode == FillMode::Global {
        for p in img.pixels_mut() {
            if close(p.0, target, tol) && p.0 != color {
                p.0 = color;
                n += 1;
            }
        }
        return n;
    }
    let mut seen = vec![false; (w * h) as usize];
    let mut stack = vec![(x, y)];
    while let Some((x, y)) = stack.pop() {
        if x < 0 || y < 0 || x >= w || y >= h {
            continue;
        }
        let i = (y * w + x) as usize;
        if seen[i] || !close(img.get_pixel(x as u32, y as u32).0, target, tol) {
            continue;
        }
        seen[i] = true;
        img.put_pixel(x as u32, y as u32, image::Rgba(color));
        n += 1;
        stack.extend([(x + 1, y), (x - 1, y), (x, y + 1), (x, y - 1)]);
    }
    n
}

/// Bresenham line including both end points.
pub(super) fn line_points(a: Px, b: Px) -> Vec<Px> {
    let (mut x, mut y) = a;
    let dx = (b.0 - a.0).abs();
    let dy = -(b.1 - a.1).abs();
    let sx = if a.0 < b.0 { 1 } else { -1 };
    let sy = if a.1 < b.1 { 1 } else { -1 };
    let mut err = dx + dy;
    let mut out = Vec::with_capacity((dx - dy) as usize + 1);
    loop {
        out.push((x, y));
        if (x, y) == b {
            break;
        }
        let e2 = 2 * err;
        if e2 >= dy {
            err += dy;
            x += sx;
        }
        if e2 <= dx {
            err += dx;
            y += sy;
        }
    }
    out
}

/// Rectangle outline, or the whole area when `filled`.
pub(super) fn rect_points(a: Px, b: Px, filled: bool) -> Vec<Px> {
    let (x0, x1) = (a.0.min(b.0), a.0.max(b.0));
    let (y0, y1) = (a.1.min(b.1), a.1.max(b.1));
    let mut v = Vec::new();
    if filled {
        for y in y0..=y1 {
            for x in x0..=x1 {
                v.push((x, y));
            }
        }
        return v;
    }
    for x in x0..=x1 {
        v.push((x, y0));
        v.push((x, y1));
    }
    for y in y0..=y1 {
        v.push((x0, y));
        v.push((x1, y));
    }
    v
}

/// Ellipse inscribed in the box `a`-`b` (pixel-perfect, symmetric), outline or filled.
pub(super) fn ellipse_points(a: Px, b: Px, filled: bool) -> Vec<Px> {
    let (x0, x1) = (a.0.min(b.0), a.0.max(b.0));
    let (y0, y1) = (a.1.min(b.1), a.1.max(b.1));
    // Centre and radii in doubled coordinates keep even sizes symmetric.
    let (cx2, cy2) = (x0 + x1, y0 + y1);
    let (rx, ry) = ((x1 - x0) as f32 / 2.0 + 0.5, (y1 - y0) as f32 / 2.0 + 0.5);
    let inside = |x: i32, y: i32| {
        let dx = (2 * x - cx2) as f32 / 2.0;
        let dy = (2 * y - cy2) as f32 / 2.0;
        (dx / rx).powi(2) + (dy / ry).powi(2) <= 1.0
    };
    let mut v = Vec::new();
    for y in y0..=y1 {
        for x in x0..=x1 {
            if !inside(x, y) {
                continue;
            }
            // Outline: inside pixels with a 4-neighbour outside.
            if filled || !inside(x - 1, y) || !inside(x + 1, y) || !inside(x, y - 1) || !inside(x, y + 1) {
                v.push((x, y));
            }
        }
    }
    v
}

/// Square brush of `size` pixels stamped at every point (centred; even sizes lean
/// up-left like most pixel editors).
pub(super) fn brush(pts: &[Px], size: u32) -> Vec<Px> {
    let s = size.clamp(1, 64) as i32;
    if s == 1 {
        return pts.to_vec();
    }
    let lo = -(s / 2);
    let mut v = Vec::with_capacity(pts.len() * (s * s) as usize);
    for &(x, y) in pts {
        for dy in lo..lo + s {
            for dx in lo..lo + s {
                v.push((x + dx, y + dy));
            }
        }
    }
    v
}

/// Add mirrored copies around the canvas centre (horizontal and/or vertical symmetry).
pub(super) fn mirror(pts: &[Px], w: u32, h: u32, mx: bool, my: bool) -> Vec<Px> {
    let (w, h) = (w as i32, h as i32);
    let mut v = pts.to_vec();
    if mx {
        v.extend(pts.iter().map(|&(x, y)| (w - 1 - x, y)));
    }
    if my {
        let n = v.len();
        for i in 0..n {
            let (x, y) = v[i];
            v.push((x, h - 1 - y));
        }
    }
    v
}

/// Keep only checkerboard pixels (dither brush).
pub(super) fn dither(pts: Vec<Px>) -> Vec<Px> {
    pts.into_iter().filter(|(x, y)| (x + y).rem_euclid(2) == 0).collect()
}

pub(super) fn plot(img: &mut RgbaImage, pts: &[Px], color: Color) {
    for &(x, y) in pts {
        if x >= 0 && y >= 0 && (x as u32) < img.width() && (y as u32) < img.height() {
            img.put_pixel(x as u32, y as u32, image::Rgba(color));
        }
    }
}

/// New canvas of `w`×`h` with the old image placed at `anchor`.
pub(super) fn resize_canvas(img: &RgbaImage, w: u32, h: u32, anchor: Anchor) -> RgbaImage {
    let (w, h) = (w.clamp(1, MAX_SCALED), h.clamp(1, MAX_SCALED));
    let mut out = RgbaImage::new(w, h);
    let (ox, oy) = match anchor {
        Anchor::TopLeft => (0, 0),
        Anchor::Center => ((w as i64 - img.width() as i64) / 2, (h as i64 - img.height() as i64) / 2),
    };
    image::imageops::replace(&mut out, img, ox, oy);
    out
}

/// Longest side of a scaled or resized canvas.
const MAX_SCALED: u32 = 4096;

/// The factor, at most `by`, that keeps both sides of a `w`×`h` canvas within the limit.
pub(super) fn scale_up(w: u32, h: u32, by: u32) -> u32 {
    by.min(MAX_SCALED / w.max(h).max(1)).max(1)
}

/// Nearest-neighbour scale by `num / den` (pixel-art safe).
pub(super) fn scale(img: &RgbaImage, num: u32, den: u32) -> RgbaImage {
    let (w, h) = img.dimensions();
    let num = scale_up(w, h, num);
    let nw = (w * num / den.max(1)).max(1);
    let nh = (h * num / den.max(1)).max(1);
    image::imageops::resize(img, nw, nh, image::imageops::FilterType::Nearest)
}

/// Shift the image by (dx, dy), wrapping around (for tiling sprites).
pub(super) fn shift_wrap(img: &RgbaImage, dx: i32, dy: i32) -> RgbaImage {
    let (w, h) = (img.width() as i32, img.height() as i32);
    if w == 0 || h == 0 {
        return img.clone();
    }
    RgbaImage::from_fn(w as u32, h as u32, |x, y| *img.get_pixel((x as i32 - dx).rem_euclid(w) as u32, (y as i32 - dy).rem_euclid(h) as u32))
}

/// Distinct opaque-ish colours in the image, most frequent first (at most `max`).
pub(super) fn image_palette(img: &RgbaImage, max: usize) -> Vec<Color> {
    let mut counts: std::collections::HashMap<Color, usize> = std::collections::HashMap::new();
    for p in img.pixels() {
        if p.0[3] > 0 {
            *counts.entry(p.0).or_default() += 1;
        }
    }
    let mut v: Vec<(Color, usize)> = counts.into_iter().collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    v.into_iter().take(max).map(|(c, _)| c).collect()
}

/// Copy of the `a`-`b` rectangle (inclusive), clipped to the image.
pub(super) fn copy_rect(img: &RgbaImage, a: Px, b: Px) -> Option<(Px, RgbaImage)> {
    let x0 = a.0.min(b.0).max(0);
    let y0 = a.1.min(b.1).max(0);
    let x1 = a.0.max(b.0).min(img.width() as i32 - 1);
    let y1 = a.1.max(b.1).min(img.height() as i32 - 1);
    if x1 < x0 || y1 < y0 {
        return None;
    }
    let part = image::imageops::crop_imm(img, x0 as u32, y0 as u32, (x1 - x0 + 1) as u32, (y1 - y0 + 1) as u32).to_image();
    Some(((x0, y0), part))
}

/// Draw `src` onto `dst` at `at`, alpha-blended (floating selections and pastes).
pub(super) fn stamp(dst: &mut RgbaImage, src: &RgbaImage, at: Px) {
    image::imageops::overlay(dst, src, at.0 as i64, at.1 as i64);
}

pub(super) fn hex(c: Color) -> String {
    if c[3] == 255 { format!("#{:02X}{:02X}{:02X}", c[0], c[1], c[2]) } else { format!("#{:02X}{:02X}{:02X}{:02X}", c[0], c[1], c[2], c[3]) }
}

pub(super) fn parse_hex(s: &str) -> Option<Color> {
    let s = s.trim().trim_start_matches('#');
    if !s.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let b = |i: usize| u8::from_str_radix(&s[i..i + 2], 16).ok();
    match s.len() {
        6 => Some([b(0)?, b(2)?, b(4)?, 255]),
        8 => Some([b(0)?, b(2)?, b(4)?, b(6)?]),
        3 => {
            let d = |i: usize| u8::from_str_radix(&s[i..i + 1], 16).ok().map(|v| v * 17);
            Some([d(0)?, d(1)?, d(2)?, 255])
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn white(w: u32, h: u32) -> RgbaImage {
        RgbaImage::from_pixel(w, h, image::Rgba([255, 255, 255, 255]))
    }

    #[test]
    fn flood_fill_modes() {
        let mut img = white(8, 8);
        plot(&mut img, &rect_points((2, 2), (5, 5), false), [0, 0, 0, 255]);
        // Inside the box: only the 2×2 interior changes.
        assert_eq!(flood_fill(&mut img, 3, 3, [255, 0, 0, 255], FillMode::Contiguous, 0), 4);
        assert_eq!(img.get_pixel(4, 4).0, [255, 0, 0, 255]);
        assert_eq!(img.get_pixel(0, 0).0, [255, 255, 255, 255]);
        // Outside: everything white outside the box.
        assert_eq!(flood_fill(&mut img, 0, 0, [0, 0, 255, 255], FillMode::Contiguous, 0), 48);
        assert_eq!(flood_fill(&mut img, 0, 0, [0, 0, 255, 255], FillMode::Contiguous, 0), 0);
        assert_eq!(flood_fill(&mut img, -1, 9, [1, 2, 3, 4], FillMode::Contiguous, 0), 0);
        // Global replaces disconnected areas too.
        let mut g = white(6, 1);
        g.put_pixel(2, 0, image::Rgba([0, 0, 0, 255]));
        assert_eq!(flood_fill(&mut g, 0, 0, [9, 9, 9, 255], FillMode::Global, 0), 5);
        // Tolerance joins near colours.
        let mut t = white(3, 1);
        t.put_pixel(1, 0, image::Rgba([250, 250, 250, 255]));
        assert_eq!(flood_fill(&mut t.clone(), 0, 0, [0, 0, 0, 255], FillMode::Contiguous, 0), 1);
        assert_eq!(flood_fill(&mut t, 0, 0, [0, 0, 0, 255], FillMode::Contiguous, 8), 3);
    }

    #[test]
    fn shapes() {
        assert_eq!(line_points((0, 0), (3, 0)), vec![(0, 0), (1, 0), (2, 0), (3, 0)]);
        assert_eq!(line_points((0, 0), (3, 3)).len(), 4);
        assert_eq!(line_points((2, 2), (2, 2)), vec![(2, 2)]);
        assert_eq!(rect_points((0, 0), (2, 2), true).len(), 9);
        // Ellipse: symmetric, filled covers the outline, touches all four box edges.
        let e = ellipse_points((0, 0), (9, 5), false);
        let f = ellipse_points((0, 0), (9, 5), true);
        assert!(e.iter().all(|p| f.contains(p)) && f.len() > e.len());
        for p in &e {
            assert!(e.contains(&(9 - p.0, p.1)) && e.contains(&(p.0, 5 - p.1)), "symmetric {p:?}");
        }
        assert!(e.iter().any(|p| p.0 == 0) && e.iter().any(|p| p.0 == 9) && e.iter().any(|p| p.1 == 0) && e.iter().any(|p| p.1 == 5));
        assert_eq!(ellipse_points((3, 3), (3, 3), false), vec![(3, 3)]);
    }

    #[test]
    fn brushes_and_mirroring() {
        assert_eq!(brush(&[(5, 5)], 1), vec![(5, 5)]);
        let b3 = brush(&[(5, 5)], 3);
        assert_eq!(b3.len(), 9);
        assert!(b3.contains(&(4, 4)) && b3.contains(&(6, 6)));
        assert_eq!(brush(&[(5, 5)], 2).len(), 4);
        let m = mirror(&[(1, 2)], 10, 8, true, true);
        assert_eq!(m, vec![(1, 2), (8, 2), (1, 5), (8, 5)]);
        assert_eq!(mirror(&[(0, 0)], 4, 4, false, false), vec![(0, 0)]);
        assert_eq!(dither(vec![(0, 0), (1, 0), (1, 1), (-1, 0)]), vec![(0, 0), (1, 1)]);
    }

    #[test]
    fn canvas_ops() {
        let mut img = RgbaImage::new(4, 2);
        img.put_pixel(0, 0, image::Rgba([1, 2, 3, 255]));
        let c = resize_canvas(&img, 8, 6, Anchor::Center);
        assert_eq!(c.dimensions(), (8, 6));
        assert_eq!(c.get_pixel(2, 2).0, [1, 2, 3, 255]);
        assert_eq!(resize_canvas(&img, 2, 2, Anchor::TopLeft).get_pixel(0, 0).0, [1, 2, 3, 255]);
        let s = scale(&img, 2, 1);
        assert_eq!(s.dimensions(), (8, 4));
        assert_eq!(s.get_pixel(1, 1).0, [1, 2, 3, 255]);
        assert_eq!(scale(&s, 1, 2).dimensions(), (4, 2));
        let w = shift_wrap(&img, -1, 1);
        assert_eq!(w.get_pixel(3, 1).0, [1, 2, 3, 255]);
        let mut pal = RgbaImage::from_pixel(3, 1, image::Rgba([5, 5, 5, 255]));
        pal.put_pixel(2, 0, image::Rgba([7, 7, 7, 255]));
        assert_eq!(image_palette(&pal, 8), vec![[5, 5, 5, 255], [7, 7, 7, 255]]);
        assert_eq!(image_palette(&pal, 1).len(), 1);
        let ((x, y), part) = copy_rect(&pal, (5, 0), (1, 0)).unwrap();
        assert_eq!(((x, y), part.dimensions()), ((1, 0), (2, 1)));
        assert!(copy_rect(&pal, (10, 10), (12, 12)).is_none());
        let mut dst = RgbaImage::new(3, 1);
        stamp(&mut dst, &part, (0, 0));
        assert_eq!(dst.get_pixel(1, 0).0, [7, 7, 7, 255]);
    }

    #[test]
    fn history_keeps_the_drawing_and_its_limit() {
        let one = |n: u8| RgbaImage::from_pixel(8, 8, image::Rgba([n, 0, 0, 255]));
        let (mut h, mut c) = (History::default(), one(0));
        // Nothing to go to: the canvas stays.
        assert!(!h.undo(&mut c) && !h.redo(&mut c));
        assert_eq!(c, one(0));
        h.push(c.clone());
        c = one(1);
        assert!(!h.redo(&mut c));
        assert_eq!(c, one(1));
        assert!(h.undo(&mut c) && c == one(0), "the step is still there");
        assert!(h.redo(&mut c) && c == one(1));
        // A canvas is 256 bytes: four fit in 1 KiB, and a larger one is kept alone.
        let mut h = History::default();
        for n in 0..10 {
            h.push_within(one(n), 1024);
        }
        assert_eq!(h.undo.len(), 4);
        assert_eq!(h.undo[0], one(6), "the oldest go first");
        h.push_within(RgbaImage::new(64, 64), 1024);
        assert_eq!(h.undo.len(), 1);
        for _ in 0..300 {
            h.push(one(1));
        }
        assert_eq!(h.undo.len(), 200);
    }

    #[test]
    fn scaling_keeps_the_proportions_at_the_limit() {
        assert_eq!(scale(&RgbaImage::new(512, 256), 16, 1).dimensions(), (4096, 2048));
        assert_eq!(scale(&RgbaImage::new(512, 256), 2, 1).dimensions(), (1024, 512));
        assert_eq!(scale(&RgbaImage::new(4096, 8), 2, 1).dimensions(), (4096, 8));
        assert_eq!(scale(&RgbaImage::new(4096, 8), 1, 2).dimensions(), (2048, 4));
    }

    #[test]
    fn hex_colors() {
        assert_eq!(parse_hex("#ff8000"), Some([255, 128, 0, 255]));
        assert_eq!(parse_hex("f00"), Some([255, 0, 0, 255]));
        assert_eq!(parse_hex("#11223344"), Some([0x11, 0x22, 0x33, 0x44]));
        assert_eq!(parse_hex("#zz0000"), None);
        assert_eq!(hex([1, 2, 3, 255]), "#010203");
        assert_eq!(parse_hex(&hex([9, 8, 7, 6])), Some([9, 8, 7, 6]));
    }
}
