//! ShareX filters: glow, outline, pixel grid, reflection, RGB split, slices, torn and
//! wave edges.

use super::*;

/// ShareX Glow: blurred, tinted silhouette behind the image.
pub(super) fn glow(img: &RgbaImage, size: u32, strength: f32, color: Rgba, gradient: Option<&Gradient>, offset: (i32, i32)) -> RgbaImage {
    let strength = finite(strength, 1.0);
    if strength < 0.1 {
        return img.clone();
    }
    let size = size.min(1000);
    let canvas = expand(img, size, Rgba::TRANSPARENT);
    let blurred = if size > 0 { blur(&canvas, size as f32) } else { canvas };
    let (bw, bh) = blurred.dimensions();
    // Mask: alpha = blurred alpha * strength, colored by color or gradient.
    let grad_img = gradient.and_then(|g| {
        let mut pm = Pixmap::new(bw, bh)?;
        let sh = gradient_shader(g, 0.0, 0.0, bw as f32, bh as f32)?;
        let paint = Paint { shader: sh, ..Default::default() };
        pm.fill_rect(tiny_skia::Rect::from_xywh(0.0, 0.0, bw as f32, bh as f32)?, &paint, Transform::identity(), None);
        Some(from_pixmap(&pm))
    });
    let mut mask = blurred;
    mask.par_chunks_mut(4).enumerate().for_each(|(i, p)| {
        let a = (p[3] as f32 * strength).min(255.0);
        let c = match &grad_img {
            Some(g) => {
                let (x, y) = ((i as u32) % bw, (i as u32) / bw);
                let q = g.get_pixel(x, y).0;
                [q[0], q[1], q[2], (a * q[3] as f32 / 255.0) as u8]
            }
            None => [color.0[0], color.0[1], color.0[2], (a * color.0[3] as f32 / 255.0) as u8],
        };
        p.copy_from_slice(&c);
    });
    let (ox, oy) = (offset.0.clamp(-4096, 4096) as i64, offset.1.clamp(-4096, 4096) as i64);
    let (w, h) = clamp_size(bw as u64 + ox.unsigned_abs(), bh as u64 + oy.unsigned_abs());
    let mut out = RgbaImage::new(w, h);
    imageops::overlay(&mut out, &mask, ox.max(0), oy.max(0));
    imageops::overlay(&mut out, img, (size as i64).max(-ox + size as i64), (size as i64).max(-oy + size as i64));
    out
}

/// Exact Euclidean distance transform (Felzenszwalb-Huttenlocher), squared distances.
pub(super) fn edt(inside: &[bool], w: usize, h: usize) -> Vec<f32> {
    const INF: f32 = 1e20;
    let mut f: Vec<f32> = inside.iter().map(|&b| if b { 0.0 } else { INF }).collect();
    let dt1 = |f: &[f32], n: usize| -> Vec<f32> {
        let mut d = vec![0f32; n];
        let mut v = vec![0usize; n];
        let mut z = vec![0f32; n + 1];
        let mut k = 0usize;
        z[0] = -INF;
        z[1] = INF;
        for q in 1..n {
            loop {
                let p = v[k];
                let s = ((f[q] + (q * q) as f32) - (f[p] + (p * p) as f32)) / (2.0 * q as f32 - 2.0 * p as f32);
                if s <= z[k] && k > 0 {
                    k -= 1;
                    continue;
                }
                if s <= z[k] {
                    // k == 0: replace
                    v[0] = q;
                    z[0] = -INF;
                    z[1] = INF;
                    break;
                }
                k += 1;
                v[k] = q;
                z[k] = s;
                z[k + 1] = INF;
                break;
            }
        }
        k = 0;
        for (q, dq) in d.iter_mut().enumerate() {
            while z[k + 1] < q as f32 {
                k += 1;
            }
            let p = v[k];
            *dq = (q as f32 - p as f32).powi(2) + f[p];
        }
        d
    };
    // Columns.
    let mut col = vec![0f32; h];
    for x in 0..w {
        for y in 0..h {
            col[y] = f[y * w + x];
        }
        let d = dt1(&col, h);
        for y in 0..h {
            f[y * w + x] = d[y];
        }
    }
    // Rows.
    f.par_chunks_mut(w).for_each(|row| {
        let d = dt1(row, w);
        row.copy_from_slice(&d);
    });
    f
}

/// ShareX Outline: a ring around opaque pixels between `padding` and `padding+size`.
pub(super) fn outline(img: &RgbaImage, size: u32, padding: u32, color: Rgba, outline_only: bool) -> RgbaImage {
    let (w, h) = (img.width() as usize, img.height() as usize);
    let inside: Vec<bool> = img.pixels().map(|p| p[3] == 255).collect();
    if !inside.iter().any(|b| *b) {
        return img.clone();
    }
    let d2 = edt(&inside, w, h);
    let (min_r, max_r) = (padding.min(4096) as f32, (padding.min(4096) + size.clamp(1, 4096) + 1) as f32);
    let mut ring = RgbaImage::new(w as u32, h as u32);
    ring.par_chunks_mut(4).enumerate().for_each(|(i, p)| {
        let d = d2[i].sqrt();
        if d > min_r && d < max_r {
            let a = if d - min_r < 1.0 {
                d - min_r
            } else if max_r - d < 1.0 {
                max_r - d
            } else {
                1.0
            };
            p.copy_from_slice(&[color.0[0], color.0[1], color.0[2], (a * color.0[3] as f32) as u8]);
        }
    });
    if outline_only {
        return ring;
    }
    let mut out = img.clone();
    imageops::overlay(&mut out, &ring, 0, 0);
    out
}

pub(super) fn pixel_grid(mut img: RgbaImage, cell: u32, line: u32, color: Rgba) -> RgbaImage {
    let cell = cell.max(1);
    let line = line.min(cell);
    let (w, h) = img.dimensions();
    let blend = |p: &mut Px<u8>| {
        let a = color.0[3] as f32 / 255.0;
        for c in 0..3 {
            p[c] = (p[c] as f32 * (1.0 - a) + color.0[c] as f32 * a).round() as u8;
        }
        p[3] = p[3].max(color.0[3]);
    };
    for y in 0..h {
        for x in 0..w {
            if x % cell < line || y % cell < line {
                blend(img.get_pixel_mut(x, y));
            }
        }
    }
    img
}

pub(super) fn reflection(img: &RgbaImage, percent: f32, max_alpha: u8, min_alpha: u8, offset: i32, skew: i32) -> RgbaImage {
    let (w, h) = img.dimensions();
    let rh = ((h as f32) * finite(percent, 20.0).clamp(1.0, 100.0) / 100.0).round().max(1.0) as u32;
    let offset = offset.clamp(-(h as i32), 4096);
    let skew = skew.clamp(-8192, 8192);
    let (ow, oh) = clamp_size(w as u64 + skew.unsigned_abs() as u64, (h as i64 + offset as i64 + rh as i64).max(h as i64) as u64);
    let mut out = RgbaImage::new(ow, oh);
    let base_x = if skew < 0 { skew.unsigned_abs() as i64 } else { 0 };
    for y in 0..rh {
        let t = y as f32 / rh as f32;
        let fade = (max_alpha as f32 + (min_alpha as f32 - max_alpha as f32) * t) / 255.0;
        let ty = h as i64 + offset as i64 + y as i64;
        if ty < 0 || ty >= oh as i64 {
            continue;
        }
        let shift = (skew as f32 * t).round() as i64;
        for x in 0..w {
            let tx = base_x + x as i64 + shift;
            if tx < 0 || tx >= ow as i64 {
                continue;
            }
            let mut p = *img.get_pixel(x, h - 1 - y.min(h - 1));
            p[3] = (p[3] as f32 * fade).round() as u8;
            out.put_pixel(tx as u32, ty as u32, p);
        }
    }
    imageops::overlay(&mut out, img, base_x, 0);
    out
}

pub(super) fn rgb_split(img: &RgbaImage, offs: [(i32, i32); 3]) -> RgbaImage {
    let (w, h) = (img.width() as i64, img.height() as i64);
    let src = img.as_raw();
    let mut out = RgbaImage::new(w as u32, h as u32);
    out.par_chunks_mut(w as usize * 4).enumerate().for_each(|(y, row)| {
        for x in 0..w {
            let mut alpha = 0u8;
            for (c, (ox, oy)) in offs.iter().enumerate() {
                let sx = x - *ox as i64;
                let sy = y as i64 - *oy as i64;
                if sx >= 0 && sy >= 0 && sx < w && sy < h {
                    let i = ((sy * w + sx) * 4) as usize;
                    row[x as usize * 4 + c] = src[i + c];
                    alpha = alpha.max(src[i + 3]);
                }
            }
            row[x as usize * 4 + 3] = alpha;
        }
    });
    out
}

pub(super) fn slice(img: &RgbaImage, min_h: u32, max_h: u32, min_shift: i32, max_shift: i32) -> RgbaImage {
    let (lo_h, hi_h) = (min_h.min(max_h).max(1), min_h.max(max_h).max(1));
    let (lo_s, hi_s) = (min_shift.min(max_shift), min_shift.max(max_shift));
    let (w, h) = img.dimensions();
    let mut out = RgbaImage::new(w, h);
    let mut rng = Rng::new(image_seed(img) ^ 0x5115);
    let mut y = 0u32;
    while y < h {
        let sh = (rng.range(lo_h as i64, hi_h as i64) as u32).min(h - y);
        let shift = if rng.next_u32() & 1 == 0 { -rng.range(lo_s as i64, hi_s as i64) } else { rng.range(lo_s as i64, hi_s as i64) };
        let strip = imageops::crop_imm(img, 0, y, w, sh).to_image();
        imageops::overlay(&mut out, &strip, shift, y as i64);
        y += sh;
    }
    out
}

/// Mask the image with a closed outline (polygon or smooth curve through `pts`).
pub(super) fn mask_with(img: RgbaImage, pts: &[(f32, f32)], curved: bool) -> RgbaImage {
    if pts.len() < 3 {
        return img;
    }
    let (w, h) = img.dimensions();
    let (Some(mut pm), Some(mut mask)) = (to_pixmap(&img), Mask::new(w, h)) else { return img };
    let mut pb = PathBuilder::new();
    if curved {
        // Quadratic curves through edge midpoints give a smooth, natural tear.
        let n = pts.len();
        let mid = |a: (f32, f32), b: (f32, f32)| ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0);
        let m0 = mid(pts[n - 1], pts[0]);
        pb.move_to(m0.0, m0.1);
        for i in 0..n {
            let m = mid(pts[i], pts[(i + 1) % n]);
            pb.quad_to(pts[i].0, pts[i].1, m.0, m.1);
        }
    } else {
        pb.move_to(pts[0].0, pts[0].1);
        for p in &pts[1..] {
            pb.line_to(p.0, p.1);
        }
    }
    pb.close();
    if let Some(path) = pb.finish() {
        mask.fill_path(&path, FillRule::Winding, true, Transform::identity());
        pm.apply_mask(&mask);
    }
    from_pixmap(&pm)
}

/// ShareX TornEdges. `sides` = [top, right, bottom, left].
pub(super) fn torn_edge(img: RgbaImage, depth: u32, range: u32, sides: [bool; 4], curved: bool) -> RgbaImage {
    let (w, h) = (img.width() as i64, img.height() as i64);
    let depth = (depth as i64).min(w.min(h) / 2);
    let range = (range as i64).max(2);
    if depth < 1 || !sides.iter().any(|s| *s) {
        return img;
    }
    let [top, right, bottom, left] = sides;
    let hc = w / range;
    let vc = h / range;
    let mut rng = Rng::new(image_seed(&img) ^ 0x7042);
    let mut pts: Vec<(f32, f32)> = Vec::new();
    let mut r = |d: i64| rng.range(0, d) as f32;
    if top && hc > 1 {
        let sx = if left && vc > 1 { depth } else { 0 };
        let ex = if right && vc > 1 { w - depth } else { w };
        let mut x = sx;
        while x < ex {
            pts.push((x as f32, r(depth)));
            x += range;
        }
    } else {
        pts.push((0.0, 0.0));
        pts.push((w as f32, 0.0));
    }
    if right && vc > 1 {
        let sy = if top && hc > 1 { depth } else { 0 };
        let ey = if bottom && hc > 1 { h - depth } else { h };
        let mut y = sy;
        while y < ey {
            pts.push(((w - depth) as f32 + r(depth), y as f32));
            y += range;
        }
    } else {
        pts.push((w as f32, 0.0));
        pts.push((w as f32, h as f32));
    }
    if bottom && hc > 1 {
        let sx = if right && vc > 1 { w - depth } else { w };
        let ex = if left && vc > 1 { depth } else { 0 };
        let mut x = sx;
        while x >= ex {
            pts.push((x as f32, (h - depth) as f32 + r(depth)));
            x -= range;
        }
    } else {
        pts.push((w as f32, h as f32));
        pts.push((0.0, h as f32));
    }
    if left && vc > 1 {
        let sy = if bottom && hc > 1 { h - depth } else { h };
        let ey = if top && hc > 1 { depth } else { 0 };
        let mut y = sy;
        while y >= ey {
            pts.push((r(depth), y as f32));
            y -= range;
        }
    } else {
        pts.push((0.0, h as f32));
        pts.push((0.0, 0.0));
    }
    mask_with(img, &pts, curved)
}

/// ShareX WavyEdges. `sides` = [top, right, bottom, left].
pub(super) fn wave_edge(img: RgbaImage, depth: u32, range: u32, sides: [bool; 4]) -> RgbaImage {
    let (w, h) = (img.width() as i64, img.height() as i64);
    let depth = (depth as i64).min(w.min(h) / 2);
    let range = (range as i64).max(2);
    if depth < 1 || !sides.iter().any(|s| *s) {
        return img;
    }
    let [top, right, bottom, left] = sides;
    let hwc = ((w / range + 1) / 2 * 2).max(2) - 1;
    let vwc = ((h / range + 1) / 2 * 2).max(2) - 1;
    let hwr = (w / hwc).max(1) as f32;
    let vwr = (h / vwc).max(1) as f32;
    let step = (range / depth).clamp(1, 10);
    let wave = |t: i64, max: f32| (1.0 - (t as f32 * std::f32::consts::PI / max).cos()) * depth as f32 / 2.0;
    let mut pts: Vec<(f32, f32)> = Vec::new();
    if top {
        let sx = if left { depth } else { 0 };
        let ex = if right { w - depth } else { w };
        let mut x = sx;
        while x < ex {
            pts.push((x as f32, wave(x, hwr)));
            x += step;
        }
        pts.push((ex as f32, wave(ex, hwr)));
    } else {
        pts.push((0.0, 0.0));
    }
    if right {
        let sy = if top { depth } else { 0 };
        let ey = if bottom { h - depth } else { h };
        let mut y = sy;
        while y < ey {
            pts.push(((w - depth) as f32 + wave(y, vwr), y as f32));
            y += step;
        }
        pts.push(((w - depth) as f32 + wave(ey, vwr), ey as f32));
    } else {
        let last = pts.last().map(|p| p.1).unwrap_or(0.0);
        pts.push((w as f32, last));
    }
    if bottom {
        let sx = if right { w - depth } else { w };
        let ex = if left { depth } else { 0 };
        let mut x = sx;
        while x >= ex {
            pts.push((x as f32, (h - depth) as f32 + wave(x, hwr)));
            x -= step;
        }
        pts.push((ex as f32, (h - depth) as f32 + wave(ex, hwr)));
    } else {
        let last = pts.last().map(|p| p.0).unwrap_or(w as f32);
        pts.push((last, h as f32));
    }
    if left {
        let sy = if bottom { h - depth } else { h };
        let ey = if top { depth } else { 0 };
        let mut y = sy;
        while y >= ey {
            pts.push((wave(y, vwr), y as f32));
            y -= step;
        }
        pts.push((wave(ey, vwr), ey as f32));
    } else {
        let last = pts.last().map(|p| p.1).unwrap_or(h as f32);
        pts.push((0.0, last));
    }
    mask_with(img, &pts, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outline_takes_any_padding() {
        let img = RgbaImage::from_pixel(4, 4, Px([9, 9, 9, 255]));
        let out = outline(&img, 4096, u32::MAX, Rgba([255, 0, 0, 255]), false);
        assert_eq!(out.dimensions(), (4, 4));
    }
}
