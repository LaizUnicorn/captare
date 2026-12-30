//! Image tools: combiner, splitter, cropping, scrolling-capture stitching, color picking.

use captare_core::Rect;
use image::{imageops, Rgba as Px, RgbaImage};

use crate::{clamp_size, Rgba, MAX_DIMENSION, MAX_PIXELS};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Orientation {
    Horizontal,
    #[default]
    Vertical,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Align {
    #[default]
    Start,
    Center,
    End,
}

/// Place images side by side (horizontal) or stacked (vertical). An error when the result
/// would be larger than a picture can be.
pub fn combine(images: &[RgbaImage], orientation: Orientation, align: Align, spacing: u32, background: Rgba) -> anyhow::Result<RgbaImage> {
    let imgs: Vec<&RgbaImage> = images.iter().filter(|i| i.width() > 0 && i.height() > 0).collect();
    if imgs.is_empty() {
        return Ok(RgbaImage::new(0, 0));
    }
    let gaps = spacing as u64 * (imgs.len() as u64 - 1);
    let (main, cross): (u64, u64) = match orientation {
        Orientation::Horizontal => (
            imgs.iter().map(|i| i.width() as u64).sum::<u64>() + gaps,
            imgs.iter().map(|i| i.height() as u64).max().unwrap_or(0),
        ),
        Orientation::Vertical => (
            imgs.iter().map(|i| i.height() as u64).sum::<u64>() + gaps,
            imgs.iter().map(|i| i.width() as u64).max().unwrap_or(0),
        ),
    };
    let asked = match orientation {
        Orientation::Horizontal => (main, cross),
        Orientation::Vertical => (cross, main),
    };
    let (w, h) = clamp_size(asked.0, asked.1);
    if (w as u64, h as u64) != asked {
        anyhow::bail!("the result would be too large: {}×{} (limit {MAX_DIMENSION} px per side, {} MP)", asked.0, asked.1, MAX_PIXELS / 1_048_576);
    }
    let mut out = RgbaImage::from_pixel(w, h, Px(background.0));
    let mut pos = 0i64;
    for img in imgs {
        let (len, size) = match orientation {
            Orientation::Horizontal => (img.width(), img.height()),
            Orientation::Vertical => (img.height(), img.width()),
        };
        let off = match align {
            Align::Start => 0,
            Align::Center => (cross as i64 - size as i64) / 2,
            Align::End => cross as i64 - size as i64,
        };
        match orientation {
            Orientation::Horizontal => imageops::overlay(&mut out, img, pos, off),
            Orientation::Vertical => imageops::overlay(&mut out, img, off, pos),
        }
        pos += len as i64 + spacing as i64;
    }
    Ok(out)
}

/// [`combine`] that starts a new row (or column) after every `wrap` images; 0: never.
pub fn combine_wrapped(images: &[RgbaImage], orientation: Orientation, align: Align, spacing: u32, wrap: u32, background: Rgba) -> anyhow::Result<RgbaImage> {
    if wrap == 0 || images.len() <= wrap as usize {
        return combine(images, orientation, align, spacing, background);
    }
    let lines = images.chunks(wrap as usize).map(|c| combine(c, orientation, align, spacing, background)).collect::<anyhow::Result<Vec<_>>>()?;
    let across = match orientation {
        Orientation::Horizontal => Orientation::Vertical,
        Orientation::Vertical => Orientation::Horizontal,
    };
    combine(&lines, across, Align::Start, spacing, background)
}

/// Split into a `rows`×`cols` grid (row-major). Remainder pixels go to the last row/column.
pub fn split(img: &RgbaImage, rows: u32, cols: u32) -> Vec<RgbaImage> {
    let (w, h) = img.dimensions();
    let rows = rows.clamp(1, h.max(1));
    let cols = cols.clamp(1, w.max(1));
    if w == 0 || h == 0 {
        return Vec::new();
    }
    let (tw, th) = (w / cols, h / rows);
    let mut out = Vec::with_capacity((rows * cols) as usize);
    for r in 0..rows {
        for c in 0..cols {
            let x = c * tw;
            let y = r * th;
            let cw = if c == cols - 1 { w - x } else { tw };
            let ch = if r == rows - 1 { h - y } else { th };
            out.push(imageops::crop_imm(img, x, y, cw, ch).to_image());
        }
    }
    out
}

/// Split into tiles of at most `tile_w`×`tile_h` (row-major).
pub fn split_by_size(img: &RgbaImage, tile_w: u32, tile_h: u32) -> Vec<RgbaImage> {
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return Vec::new();
    }
    let tw = if tile_w == 0 { w } else { tile_w.min(w) };
    let th = if tile_h == 0 { h } else { tile_h.min(h) };
    let mut out = Vec::new();
    let mut y = 0;
    while y < h {
        let mut x = 0;
        while x < w {
            out.push(imageops::crop_imm(img, x, y, tw.min(w - x), th.min(h - y)).to_image());
            x += tw;
        }
        y += th;
    }
    out
}

/// Crop to `r`, clamped to the image. Returns a 0×0 image when there is no overlap.
pub fn crop(img: &RgbaImage, r: Rect) -> RgbaImage {
    let full = Rect::new(0, 0, img.width() as i32, img.height() as i32);
    match full.intersect(&r) {
        Some(c) => imageops::crop_imm(img, c.x as u32, c.y as u32, c.w as u32, c.h as u32).to_image(),
        None => RgbaImage::new(0, 0),
    }
}

/// Longest side [`upscale`] makes: what every image format Captare saves can hold (WebP
/// stops at 16383).
pub const MAX_UPSCALED_SIDE: u32 = 16_383;

/// `img` enlarged `factor` times (1 to 4) along each side, its longest side at most
/// [`MAX_UPSCALED_SIDE`] (the factor is lowered to fit); `None` when it stays as it is.
/// Sharp makes each pixel a block of the same colour (for a factor that is not whole,
/// blocks of the next whole size, then brought down smoothly); Smooth blends them (Lanczos).
pub fn upscale(img: &RgbaImage, factor: f64, sharp: bool) -> Option<RgbaImage> {
    use image::imageops::FilterType;
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return None;
    }
    let f = factor.min(4.0).min(MAX_UPSCALED_SIDE as f64 / w.max(h) as f64);
    if f.is_nan() || f <= 1.0 {
        return None;
    }
    let (ow, oh) = (((w as f64 * f).round() as u32).max(w), ((h as f64 * f).round() as u32).max(h));
    if (ow, oh) == (w, h) {
        return None;
    }
    Some(if sharp {
        let k = f.ceil() as u32;
        let blocks = imageops::resize(img, w * k, h * k, FilterType::Nearest);
        // `ops::resize`: no dark edges beside transparent parts, such as around a freehand capture.
        if (w * k, h * k) == (ow, oh) { blocks } else { crate::ops::resize(&blocks, ow, oh, FilterType::CatmullRom) }
    } else {
        crate::ops::resize(img, ow, oh, FilterType::Lanczos3)
    })
}

/// Color at (x, y), clamped to the image edges. Transparent for empty images.
pub fn pixel_at(img: &RgbaImage, x: u32, y: u32) -> Rgba {
    if img.width() == 0 || img.height() == 0 {
        return Rgba::TRANSPARENT;
    }
    Rgba(img.get_pixel(x.min(img.width() - 1), y.min(img.height() - 1)).0)
}

fn row_hashes(img: &RgbaImage) -> Vec<(u64, bool)> {
    let stride = img.width() as usize * 4;
    img.as_raw()
        .chunks_exact(stride)
        .map(|row| {
            // FNV-1a; `uniform` marks rows with no information (solid color).
            let mut h = 0xcbf2_9ce4_8422_2325u64;
            for b in row {
                h ^= *b as u64;
                h = h.wrapping_mul(0x0100_0000_01b3);
            }
            let uniform = row.chunks_exact(4).all(|p| p == &row[..4]);
            (h, uniform)
        })
        .collect()
}

/// Find how many rows `b` scrolled relative to `a` within the content band
/// `[top, bottom)`. Returns `None` when no reliable overlap exists.
fn find_shift(a: &[(u64, bool)], b: &[(u64, bool)], top: usize, bottom: usize) -> Option<usize> {
    let content = bottom.saturating_sub(top);
    if content < 2 {
        return None;
    }
    let mut best: Option<(usize, f32)> = None;
    for s in 0..content {
        let overlap = content - s;
        if overlap < (content / 10).max(4).min(content) {
            break;
        }
        let mut informative = 0usize;
        let mut matched = 0usize;
        for i in 0..overlap {
            // b row i corresponds to a row i + s.
            let (ha, ua) = a[top + i + s];
            let (hb, ub) = b[top + i];
            if ua && ub {
                continue;
            }
            informative += 1;
            if ha == hb {
                matched += 1;
            }
        }
        if informative < 3 {
            continue;
        }
        let ratio = matched as f32 / informative as f32;
        if ratio >= 0.95 {
            // Smallest shift with a near-perfect match = largest overlap.
            return Some(s);
        }
        if best.is_none_or(|(_, r)| ratio > r) {
            best = Some((s, ratio));
        }
    }
    best.filter(|(_, r)| *r >= 0.75).map(|(s, _)| s)
}

/// Whether `next`, taken after a scroll, still shows part of what `prev` showed (or the
/// same), so [`stitch_scroll`] can join them without a gap. Rows unchanged at the top and
/// bottom of both count as fixed, as in [`stitch_scroll`].
pub fn frames_overlap(prev: &RgbaImage, next: &RgbaImage) -> bool {
    if prev.dimensions() != next.dimensions() || prev.width() == 0 || prev.height() == 0 {
        return false;
    }
    let (a, b) = (row_hashes(prev), row_hashes(next));
    let hu = a.len();
    let mut header = 0;
    while header < hu && a[header].0 == b[header].0 {
        header += 1;
    }
    let mut footer = 0;
    while footer < hu - header && a[hu - 1 - footer].0 == b[hu - 1 - footer].0 {
        footer += 1;
    }
    if header + footer >= hu {
        return true;
    }
    let (header, footer) = (header.min(hu / 3), footer.min(hu / 3));
    find_shift(&a, &b, header, hu - footer).is_some()
}

/// Stitch frames of a scrolling capture into one tall image.
///
/// Rows identical at the same position in consecutive frames at the very top and bottom
/// (sticky headers, toolbars, footers) are treated as fixed and appear once. The
/// remaining band is matched by row hashes to find the scroll offset; only the newly
/// revealed rows of each frame are appended.
///
/// Also says whether the end was cut off, which happens when it is longer than a picture can be.
pub fn stitch_scroll(frames: &[RgbaImage]) -> (RgbaImage, bool) {
    let frames: Vec<&RgbaImage> = frames.iter().filter(|f| f.width() > 0 && f.height() > 0).collect();
    let Some(first) = frames.first() else { return (RgbaImage::new(0, 0), false) };
    if frames.len() == 1 {
        return ((*first).clone(), false);
    }
    let w = frames.iter().map(|f| f.width()).min().unwrap_or(0);
    let h = frames.iter().map(|f| f.height()).min().unwrap_or(0);
    let frames: Vec<RgbaImage> = frames
        .iter()
        .map(|f| if f.width() == w && f.height() == h { (*f).clone() } else { imageops::crop_imm(*f, 0, 0, w, h).to_image() })
        .collect();
    let hashes: Vec<Vec<(u64, bool)>> = frames.iter().map(row_hashes).collect();
    let hu = h as usize;

    // Fixed header/footer: rows equal across *all* frames that changed somewhere.
    let mut header = 0;
    while header < hu && hashes.iter().all(|hs| hs[header].0 == hashes[0][header].0) {
        header += 1;
    }
    let mut footer = 0;
    while footer < hu - header && hashes.iter().all(|hs| hs[hu - 1 - footer].0 == hashes[0][hu - 1 - footer].0) {
        footer += 1;
    }
    if header + footer >= hu {
        log::debug!("scrolling capture: all {} frames are the same; nothing scrolled", frames.len());
        return (frames[0].clone(), false); // every frame identical
    }
    // Don't treat long uniform runs at the edge of the content as "fixed" beyond reason.
    header = header.min(hu / 3);
    footer = footer.min(hu / 3);
    let bottom = hu - footer;

    let mut rows: Vec<&[u8]> = Vec::new();
    log::debug!("scrolling capture: joining {} frames of {w}×{h}, {header} rows fixed at the top and {footer} at the bottom", frames.len());
    let stride = w as usize * 4;
    for y in 0..bottom {
        rows.push(row_slice(frames[0].as_raw(), stride, y));
    }
    for i in 1..frames.len() {
        let new_rows = match find_shift(&hashes[i - 1], &hashes[i], header, bottom) {
            Some(0) => 0,
            Some(s) => s,
            None => {
                log::warn!("scrolling capture: frame {} doesn't overlap the one before; adding all of it", i + 1);
                bottom - header // no overlap: append the whole band
            }
        };
        log::debug!("scrolling capture: frame {} adds {new_rows} rows", i + 1);
        for y in (bottom - new_rows)..bottom {
            rows.push(row_slice(frames[i].as_raw(), stride, y));
        }
    }
    let last = frames.last().expect("non-empty");
    for y in bottom..hu {
        rows.push(row_slice(last.as_raw(), stride, y));
    }
    let out_h = (rows.len() as u64).min(MAX_DIMENSION as u64).min(MAX_PIXELS / w.max(1) as u64) as u32;
    let cut = (out_h as usize) < rows.len();
    if cut {
        log::warn!("scrolling capture: only {out_h} of {} rows fit in a picture", rows.len());
    }
    let mut data = Vec::with_capacity(stride * out_h as usize);
    for r in rows.iter().take(out_h as usize) {
        data.extend_from_slice(r);
    }
    (RgbaImage::from_raw(w, out_h, data).unwrap_or_else(|| RgbaImage::new(0, 0)), cut)
}

fn row_slice(raw: &[u8], stride: usize, y: usize) -> &[u8] {
    &raw[y * stride..(y + 1) * stride]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combine_and_split() {
        let a = RgbaImage::from_pixel(10, 5, Px([255, 0, 0, 255]));
        let b = RgbaImage::from_pixel(4, 8, Px([0, 255, 0, 255]));
        let h = combine(&[a.clone(), b.clone()], Orientation::Horizontal, Align::Center, 2, Rgba::WHITE).unwrap();
        assert_eq!(h.dimensions(), (16, 8));
        assert_eq!(h.get_pixel(0, 0).0, [255, 255, 255, 255]); // above centered a
        assert_eq!(h.get_pixel(0, 3).0, [255, 0, 0, 255]);
        let v = combine(&[a, b], Orientation::Vertical, Align::End, 0, Rgba::TRANSPARENT).unwrap();
        assert_eq!(v.dimensions(), (10, 13));
        assert_eq!(v.get_pixel(9, 12).0, [0, 255, 0, 255]);
        assert_eq!(combine(&[], Orientation::Vertical, Align::Start, 0, Rgba::WHITE).unwrap().dimensions(), (0, 0));
        // Nothing is cut off silently.
        let long = vec![RgbaImage::new(2, 10_000); 4];
        assert!(combine(&long, Orientation::Vertical, Align::Start, 0, Rgba::WHITE).is_err());
        assert_eq!(combine(&long[..3], Orientation::Vertical, Align::Start, 0, Rgba::WHITE).unwrap().dimensions(), (2, 30_000));

        let tile = vec![RgbaImage::from_pixel(10, 5, Px([9, 9, 9, 255])); 5];
        let grid = combine_wrapped(&tile, Orientation::Horizontal, Align::Start, 2, 2, Rgba::WHITE).unwrap();
        assert_eq!(grid.dimensions(), (22, 19));
        assert_eq!(grid.get_pixel(21, 18).0, [255; 4]);
        assert_eq!(combine_wrapped(&tile, Orientation::Vertical, Align::Start, 0, 0, Rgba::WHITE).unwrap().dimensions(), (10, 25));

        let img = RgbaImage::new(10, 7);
        let parts = split(&img, 2, 3);
        assert_eq!(parts.len(), 6);
        assert_eq!(parts[0].dimensions(), (3, 3));
        assert_eq!(parts[5].dimensions(), (4, 4));
        assert_eq!(split(&img, 0, 100).len(), 10);
        let tiles = split_by_size(&img, 4, 4);
        assert_eq!(tiles.len(), 6);
        assert_eq!(tiles[2].dimensions(), (2, 4));
    }

    #[test]
    fn crop_and_pick() {
        let img = RgbaImage::from_fn(10, 10, |x, y| Px([x as u8, y as u8, 0, 255]));
        assert_eq!(crop(&img, Rect::new(-5, 8, 8, 8)).dimensions(), (3, 2));
        assert_eq!(crop(&img, Rect::new(20, 20, 5, 5)).dimensions(), (0, 0));
        assert_eq!(pixel_at(&img, 3, 4), Rgba([3, 4, 0, 255]));
        assert_eq!(pixel_at(&img, 100, 100), Rgba([9, 9, 0, 255]));
        assert_eq!(pixel_at(&RgbaImage::new(0, 0), 0, 0), Rgba::TRANSPARENT);
    }

    /// A long "page" with unique rows; frames are windows into it with a fixed header and
    /// footer drawn on top.
    fn page(h: u32) -> RgbaImage {
        RgbaImage::from_fn(20, h, |x, y| Px([(y * 7 % 251) as u8, (y * 13 % 241) as u8, (x * 9 + y) as u8, 255]))
    }

    fn frame(page: &RgbaImage, scroll: u32, fh: u32) -> RgbaImage {
        let mut f = imageops::crop_imm(page, 0, scroll, 20, fh).to_image();
        for y in 0..5 {
            for x in 0..20 {
                f.put_pixel(x, y, Px([10, 20, 30, 255])); // header (uniform → also tests ignore)
                f.put_pixel(x, fh - 1 - y, Px([x as u8 * 3, 200, 100, 255])); // footer
            }
        }
        f
    }

    #[test]
    fn stitches_scrolled_frames() {
        let p = page(300);
        let frames = vec![frame(&p, 0, 100), frame(&p, 37, 100), frame(&p, 80, 100), frame(&p, 80, 100), frame(&p, 150, 100)];
        let (out, cut) = stitch_scroll(&frames);
        assert!(!cut);
        // header 5 + content rows 5..(150+95) + footer 5
        assert_eq!(out.height(), 5 + (150 + 95 - 5) + 5);
        // A content row deep in the page matches the original page.
        let y = 5 + (200 - 5);
        assert_eq!(out.get_pixel(3, y as u32), p.get_pixel(3, 200));
        assert_eq!(stitch_scroll(&frames[..1]).0.dimensions(), (20, 100));
        assert_eq!(stitch_scroll(&[]).0.dimensions(), (0, 0));
        // Longer than a picture can be: what fits is kept, and it says so.
        let unlike = |n: u8| RgbaImage::from_fn(4, 20_000, |x, y| Px([n, (y % 251) as u8, (y / 251) as u8, x as u8]));
        let (out, cut) = stitch_scroll(&[unlike(1), unlike(2)]);
        assert!(cut);
        assert_eq!(out.dimensions(), (4, MAX_DIMENSION));
    }

    #[test]
    fn overlap_between_two_frames() {
        let p = page(300);
        // Scrolled less than the content: they overlap.
        assert!(frames_overlap(&frame(&p, 0, 100), &frame(&p, 40, 100)));
        // Not scrolled at all.
        assert!(frames_overlap(&frame(&p, 40, 100), &frame(&p, 40, 100)));
        // Scrolled past the frame before: a gap.
        assert!(!frames_overlap(&frame(&p, 0, 100), &frame(&p, 120, 100)));
        // Frames of different sizes are never joined as one.
        assert!(!frames_overlap(&frame(&p, 0, 100), &frame(&p, 0, 90)));
    }

    #[test]
    fn upscale_sharp_makes_blocks_and_smooth_blends() {
        let mut img = RgbaImage::from_pixel(3, 2, Px([0, 0, 0, 255]));
        img.put_pixel(1, 0, Px([255, 255, 255, 255]));
        assert!(upscale(&img, 1.0, true).is_none(), "the screen's own pixels stay");
        let big = upscale(&img, 2.0, true).unwrap();
        assert_eq!(big.dimensions(), (6, 4));
        for y in 0..4 {
            for x in 0..6 {
                assert_eq!(big.get_pixel(x, y), img.get_pixel(x / 2, y / 2), "{x},{y}");
            }
        }
        let big = upscale(&img, 3.0, true).unwrap();
        assert_eq!(big.dimensions(), (9, 6));
        assert_eq!(big.get_pixel(3, 2), &Px([255, 255, 255, 255]));
        assert_eq!(big.get_pixel(5, 0), &Px([255, 255, 255, 255]));
        assert_eq!(big.get_pixel(6, 0), &Px([0, 0, 0, 255]));
        assert_eq!(upscale(&img, 1.5, true).unwrap().dimensions(), (5, 3));
        let soft = upscale(&img, 4.0, false).unwrap();
        assert_eq!(soft.dimensions(), (12, 8));
        // Blended: some pixels between the white one and its black neighbours.
        assert!((0..12).any(|x| (1..255).contains(&soft.get_pixel(x, 1)[0])));
        // The longest side stays within what every format holds.
        let wide = RgbaImage::new(10_000, 2);
        assert_eq!(upscale(&wide, 4.0, true).unwrap().dimensions(), (MAX_UPSCALED_SIDE, 3));
        assert!(upscale(&RgbaImage::new(MAX_UPSCALED_SIDE, 1), 2.0, true).is_none());
    }

    #[test]
    fn upscale_leaves_no_dark_edge_beside_transparent_parts() {
        let img = RgbaImage::from_fn(8, 8, |x, _| if x < 4 { Px([255; 4]) } else { Px([0; 4]) });
        for (factor, sharp) in [(1.5, true), (2.0, true), (1.5, false), (4.0, false)] {
            let big = upscale(&img, factor, sharp).unwrap();
            for p in big.pixels().filter(|p| p[3] > 0) {
                assert_eq!(p.0[..3], [255; 3], "{factor}× sharp {sharp}, alpha {}", p[3]);
            }
        }
    }
}
