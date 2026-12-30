//! The picture made of tiles, dots, threads, letters and broken pieces.

use super::*;

/// The hexagon a point is in: its center and how far inside it the point is (px).
fn hexagon(x: f32, y: f32, size: f32) -> (f32, f32, f32) {
    let (w, h) = (size * 0.866, size * 0.75);
    let row = (y / h).round();
    let (mut best, mut second) = ((0.0, 0.0, f32::MAX), f32::MAX);
    for r in [row - 1.0, row, row + 1.0] {
        let shift = if r.rem_euclid(2.0) >= 1.0 { w / 2.0 } else { 0.0 };
        let col = ((x - shift) / w).round();
        for c in [col - 1.0, col, col + 1.0] {
            let (cx, cy) = (c * w + shift, r * h);
            let d = (x - cx).hypot(y - cy);
            if d < best.2 {
                second = best.2;
                best = (cx, cy, d);
            } else if d < second {
                second = d;
            }
        }
    }
    (best.0, best.1, (second - best.2) / 2.0)
}

/// The triangle a point is in: its center and the distance to its nearest side.
fn triangle(x: f32, y: f32, size: f32) -> (f32, f32, f32) {
    let h = size * 3f32.sqrt() / 2.0;
    let row = (y / h).floor();
    let fy = y - row * h;
    let shift = if row.rem_euclid(2.0) >= 1.0 { size / 2.0 } else { 0.0 };
    let left = shift + ((x - shift) / size).floor() * size;
    let a = x - left;
    // In a row, a triangle pointing down has its corners at (0,0), (size,0), (size/2,h).
    let half = fy / h * size / 2.0;
    if a >= half && a <= size - half {
        let side = (a - half).min(size - half - a) * 0.866;
        (left + size / 2.0, row * h + h / 3.0, side.min(fy))
    } else {
        let cx = if a < half { left } else { left + size };
        let side = if a < half { half - a } else { a - (size - half) } * 0.866;
        (cx, row * h + h * 2.0 / 3.0, side.min(h - fy))
    }
}

/// The mean of a few places in a cell, calmer than its middle alone.
fn mean(s: &Src, x: f32, y: f32, r: f32) -> C {
    let mut sum = s.at(x, y);
    for (dx, dy) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
        sum = plus(sum, s.at(x + dx * r * 0.5, y + dy * r * 0.5), 1.0);
    }
    times(sum, 0.2)
}

/// A dot of a print screen turned by `angle`, sized by `ink` (0 to 1): how much it covers.
fn dot(x: f32, y: f32, size: f32, angle: f32, soft: f32, ink: impl Fn(f32, f32) -> f32) -> f32 {
    let (sn, cs) = angle.to_radians().sin_cos();
    let (u, v) = (x * cs + y * sn, y * cs - x * sn);
    let (cu, cv) = (((u / size).floor() + 0.5) * size, ((v / size).floor() + 0.5) * size);
    let amount = ink(cu * cs - cv * sn, cu * sn + cv * cs).clamp(0.0, 1.0);
    let r = amount.sqrt() * size * 0.72;
    let d = (u - cu).hypot(v - cv);
    let edge = 0.6 + soft * size * 0.4;
    (1.0 - step(r - edge, r + edge, d)) * (amount > 0.005) as i32 as f32
}

/// Cyan, magenta, yellow and black dots on white paper.
fn cmyk_dots(s: &Src, x: f32, y: f32, size: f32, turn: f32, soft: f32) -> C {
    let mut c = WHITE;
    for (i, a) in [15.0, 75.0, 0.0, 45.0].into_iter().enumerate() {
        let k = dot(x, y, size, a + turn, soft, |x, y| {
            let c = mean(s, x, y, size * 0.5);
            let black = 1.0 - c[0].max(c[1]).max(c[2]);
            if i == 3 { black } else { (1.0 - c[i] - black) / (1.0 - black).max(1e-3) }
        });
        if i == 3 {
            c = times(c, 1.0 - k * 0.92);
        } else {
            c[i] *= 1.0 - k;
        }
    }
    c
}

/// Print characters over the picture, one per cell. `cell` gives a cell's character,
/// color and strength.
fn letters(s: &Src, size: i32, ground: impl Fn(f32, f32, C) -> C + Sync, ink: &[Vec<f32>], cell: impl Fn(i32, i32) -> (usize, C, f32) + Sync) -> RgbaImage {
    if ink.is_empty() {
        return s.shade(ground);
    }
    let (cols, rows) = (s.img.width() as i32 / size + 1, s.img.height() as i32 / size + 1);
    let cells: Vec<(usize, C, f32)> = (0..cols * rows).into_par_iter().map(|i| cell(i % cols, i / cols)).collect();
    s.shade(|x, y, c| {
        let (xi, yi) = (x as i32, y as i32);
        let (which, col, k) = cells[(yi / size * cols + xi / size) as usize];
        mix(ground(x, y, c), col, ink[which.min(ink.len() - 1)][((yi % size) * size + xi % size) as usize] * k)
    })
}

/// The same hue, brighter: letters leave most of the dark ground showing.
fn vivid(c: C) -> C {
    let top = c[0].max(c[1]).max(c[2]).max(0.02);
    times(c, (0.55 + 0.45 * top) / top)
}

pub(super) fn apply(s: &Src, id: &str, p: &P) -> Option<RgbaImage> {
    Some(match id {
        "ascii_art" => {
            let (n, k, inv, dark, own) = (p.i("cell_size"), p.pc("contrast"), p.on("invert"), p.on("dark_background"), p.on("use_source_color"));
            // From the most ink to none.
            let chars = format!("{} ", p.text("character_set").trim_end());
            let ink = glyphs(&chars, n);
            let (back, front) = if dark { ([0.05; 3], [0.92; 3]) } else { (WHITE, [0.08; 3]) };
            letters(s, n, |_, _, _| back, &ink, |cx, cy| {
                let c = mean(s, (cx as f32 + 0.5) * n as f32, (cy as f32 + 0.5) * n as f32, n as f32 * 0.6);
                let l = contrast(gray(lum(c)), k)[0];
                let light = if dark != inv { l } else { 1.0 - l };
                let i = ((1.0 - light) * (ink.len() - 1) as f32).round() as usize;
                (i, if own { if dark { vivid(c) } else { times(c, 0.8) } } else { front }, 1.0)
            })
        }
        "matrix_rain" => {
            let (n, dens, trail, glow, b, off, li) =
                (p.i("cell_size"), p.pc("density"), p.f("trail_length"), p.pc("glow"), p.pc("source_blend"), p.pc("rain_offset"), p.pc("luminance_influence"));
            let ink = glyphs(&p.text("character_set"), n);
            let rows = s.h / n as f32 + trail;
            letters(s, n, |_, _, c| plus(times(c, b), [0.0, lum(c) * glow * 0.45, 0.02], 1.0), &ink, |cx, cy| {
                let mut best = 0.0f32;
                let mut head = false;
                for drop in 0..3 {
                    if hash(cx, drop, 1) > dens {
                        continue;
                    }
                    let at = ((hash(cx, drop, 2) + off * (0.5 + hash(cx, drop, 3))) * rows).rem_euclid(rows);
                    let behind = at - cy as f32;
                    if (0.0..trail).contains(&behind) {
                        best = best.max(1.0 - behind / trail);
                        head |= behind < 1.0;
                    }
                }
                let l = lum(s.at((cx as f32 + 0.5) * n as f32, (cy as f32 + 0.5) * n as f32));
                let k = best * (1.0 - li + li * (0.35 + l));
                ((hash(cx, cy, 5) * ink.len() as f32) as usize, if head { [0.8, 1.0, 0.85] } else { [0.1, 0.95, 0.3] }, k)
            })
        }
        "color_halftone" => {
            let n = p.f("dot_size");
            s.shade(|x, y, _| cmyk_dots(s, x, y, n, 0.0, 0.0))
        }
        "halftone" => {
            let (n, soft, k, b, a) = (p.f("cell_size"), p.pc("softness"), p.pc("ink_strength"), p.pc("source_blend"), p.f("angle"));
            s.shade(|x, y, c| mix(mix(WHITE, cmyk_dots(s, x, y, n, a, soft), k), c, b))
        }
        "dot_matrix" => {
            let (n, r, own) = (p.f("cell_size"), p.f("dot_scale"), p.on("use_source_color"));
            let (ink, paper) = (p.color("dot_color"), p.color("paper_color"));
            s.shade(|x, y, _| {
                let (cx, cy) = (((x / n).floor() + 0.5) * n, ((y / n).floor() + 0.5) * n);
                let c = mean(s, cx, cy, n * 0.5);
                let d = (x + 0.5 - cx).hypot(y + 0.5 - cy);
                let size = if own { n * 0.5 * r } else { n * 0.5 * r * (1.0 - lum(c)).sqrt() * 1.2 };
                mix(paper, if own { c } else { ink }, step(d - 0.5, d + 0.5, size))
            })
        }
        "riso_print" => {
            let (k, fade, off, scale, n) = (p.pc("ink_strength"), p.pc("paper_fade"), p.f("offset"), 3.0 + p.pc("dot_scale") * 14.0, p.pc("noise"));
            let (a, b) = (p.color("first_ink"), p.color("second_ink"));
            s.shade(|x, y, _| {
                let paper = plus([0.96, 0.94, 0.88], [0.0, -0.03, -0.1], fade);
                let worn = |seed| 1.0 - n * 0.8 * noise(x * 0.7, y * 0.7, seed);
                let one = dot(x, y, scale, 45.0, 0.1, |x, y| 1.0 - s.at(x, y)[0] * 0.7 - s.at(x, y)[1] * 0.3) * k * worn(1);
                let (x2, y2) = (x + off, y + off * 0.5);
                let two = dot(x2, y2, scale, 75.0, 0.1, |x, y| 1.0 - s.at(x, y)[2] * 0.7 - s.at(x, y)[1] * 0.3) * k * worn(2);
                let ink = |c: C, i: C, k: f32| -> C { std::array::from_fn(|j| c[j] * (1.0 - k * (1.0 - i[j]))) };
                ink(ink(paper, b, one), a, two)
            })
        }
        "crosshatch" => {
            let (n, w, k, layers) = (p.f("line_spacing"), p.f("line_thickness") / 2.0, p.pc("contrast"), p.i("layers") as usize);
            s.shade(|x, y, c| {
                let l = contrast(gray(lum(c)), k)[0];
                let lines = [(x + y) * FRAC_1_SQRT_2, (x - y) * FRAC_1_SQRT_2, y, x, (x * 0.5 + y) * 0.894, (x * 0.5 - y) * 0.894];
                let mut ink = 0.0f32;
                for (i, v) in lines.into_iter().take(layers).enumerate() {
                    if 1.0 - l > 0.14 + 0.15 * i as f32 {
                        ink = ink.max((w + 0.5 - to_line(v, n)).clamp(0.0, 1.0));
                    }
                }
                gray(0.97 - ink * 0.87)
            })
        }
        "engraving" => {
            let (n, a, w) = (p.f("line_spacing"), p.f("angle").to_radians(), p.f("line_width"));
            let (ink, paper) = (p.color("line_color"), p.color("paper_color"));
            s.shade(|x, y, c| {
                let v = x * a.sin() + y * a.cos();
                let dark = 1.0 - lum(c);
                let r = (dark * w * 0.5 + (dark * dark) * w * 0.25).min(n * 0.5);
                mix(paper, ink, (r + 0.5 - to_line(v, n)).clamp(0.0, 1.0) * step(0.03, 0.12, dark))
            })
        }
        "embroidery" => {
            let (n, q, grid, cloth) = (p.f("stitch_size"), p.f("color_levels"), p.on("show_grid"), p.color("fabric_color"));
            let q = q.powf(0.6).max(2.0) - 1.0;
            s.shade(|x, y, _| {
                let (gx, gy) = ((x / n).floor(), (y / n).floor());
                let (u, v) = ((x + 0.5) / n - gx, (y + 0.5) / n - gy);
                let c = mean(s, (gx + 0.5) * n, (gy + 0.5) * n, n * 0.5).map(|v| (v * q).round() / q);
                let (a, b) = ((u - v).abs(), (u + v - 1.0).abs());
                let on = 1.0 - step(0.13, 0.22, a.min(b));
                // The upper thread, with light along its middle.
                let light = 0.75 + 0.35 * (1.0 - a.min(b) / 0.2) - if a < b { 0.0 } else { 0.12 };
                let hole = if grid && (u < 0.09 || v < 0.09) { 0.9 } else { 1.0 };
                mix(times(cloth, hole * (0.95 + 0.05 * ((x * 1.5).sin() * (y * 1.5).sin()))), times(c, light), on)
            })
        }
        "pointillism" => {
            let (n, dens, j, sat, b) = (p.f("dot_size"), p.pc("density"), p.pc("jitter"), 1.0 + p.pc("saturation") * 2.0, p.pc("source_blend"));
            s.shade(|x, y, c| {
                let mut out = mix([0.96, 0.94, 0.9], c, b);
                for layer in 0..3 {
                    let g = n * 1.15;
                    let (ox, oy) = (x + layer as f32 * g * 0.37, y + layer as f32 * g * 0.61);
                    let (cx, cy, d, _) = nearest(ox, oy, g, j, 20 + layer * 2);
                    if hash(cx as i32, cy as i32, layer) < dens {
                        let (cx, cy) = (cx - layer as f32 * g * 0.37, cy - layer as f32 * g * 0.61);
                        let col = plus(saturate(s.at(cx, cy), sat), WHITE, (hash(cx as i32, cy as i32, 30) - 0.5) * 0.12);
                        out = mix(out, col, n * 0.5 + 0.5 - d);
                    }
                }
                out
            })
        }
        "diamond_pixelate" => {
            let n = p.f("size");
            s.warp(|x, y| {
                let (u, v) = (((x + y) / n).floor() + 0.5, ((x - y) / n).floor() + 0.5);
                ((u + v) * n / 2.0, (u - v) * n / 2.0)
            })
        }
        "hexagonal_pixelate" => {
            let n = p.f("size");
            s.warp(|x, y| {
                let h = hexagon(x, y, n);
                (h.0, h.1)
            })
        }
        "triangle_pixelate" => {
            let n = p.f("size");
            s.warp(|x, y| {
                let t = triangle(x, y, n);
                (t.0, t.1)
            })
        }
        "mosaic_polygon" => {
            let (n, w, a, r, hex) = (p.f("cell_size"), p.f("border_width"), p.pc("border_opacity"), p.pc("randomness"), p.is("shape", "hexagon"));
            s.shade(|x, y, _| {
                let (cx, cy, d) = if hex { hexagon(x, y, n) } else { triangle(x, y, n) };
                let c = plus(mean(s, cx, cy, n * 0.4), WHITE, (hash(cx as i32, cy as i32, 1) - 0.5) * r * 0.6);
                mix(c, BLACK, (w - d + 0.5).clamp(0.0, 1.0) * a * (w > 0.0) as i32 as f32)
            })
        }
        "voronoi_mosaic" => {
            let n = (s.w * s.h / p.f("cells")).sqrt().max(2.0);
            let (on, w, col) = (p.on("edges"), p.f("edge_width"), p.color("edge_color"));
            s.shade(|x, y, _| {
                let (cx, cy, a, b) = nearest(x, y, n, 1.0, 1);
                let c = mean(s, cx, cy, n * 0.4);
                if on { mix(c, col, (w + 0.5 - (b - a) / 2.0).clamp(0.0, 1.0)) } else { c }
            })
        }
        "stained_glass" => {
            let (n, j, w, a, sat) = (p.f("tile_size"), p.pc("irregularity"), p.f("lead_width"), p.pc("lead_opacity"), 1.0 + p.pc("saturation") * 2.0);
            s.shade(|x, y, _| {
                let (cx, cy, d1, d2) = nearest(x, y, n, j, 3);
                let c = saturate(mean(s, cx, cy, n * 0.4), sat);
                let c = times(c, 0.9 + 0.25 * noise(x / 9.0, y / 9.0, 6) + 0.12 * (cy - y) / n);
                mix(c, [0.06, 0.06, 0.08], (w + 0.5 - (d2 - d1) / 2.0).clamp(0.0, 1.0) * a * (w > 0.0) as i32 as f32)
            })
        }
        "crystal_shards" => {
            let (n, j, e, shine) = (p.f("shard_size"), p.pc("jitter"), p.pc("edge_strength"), p.pc("shine"));
            s.shade(|x, y, c| {
                let (cx, cy, d1, d2) = nearest(x, y, n, j, 5);
                let base = mix(mean(s, cx, cy, n * 0.4), c, 0.15);
                let a = hash(cx as i32, cy as i32, 2) * TAU;
                let slope = ((x - cx) * a.cos() + (y - cy) * a.sin()) / n;
                let c = plus(base, WHITE, slope * (0.15 + shine * 0.6));
                plus(c, WHITE, (1.5 - (d2 - d1) / 2.0).clamp(0.0, 1.0) * e * 0.45)
            })
        }
        "crystal_prism" => {
            let (n, r, d, sp) = (p.f("facet_size"), p.f("refraction"), p.f("dispersion"), p.pc("sparkle"));
            s.shade(|x, y, _| {
                let (cx, cy, d1, d2) = nearest(x, y, n, 0.8, 7);
                let a = hash(cx as i32, cy as i32, 1) * TAU;
                let (dx, dy) = (a.cos(), a.sin());
                let at = |k: f32| s.at(x + dx * k, y + dy * k);
                let c = [at(r + d)[0], at(r)[1], at(r - d)[2]];
                let glint = (1.0 - (d2 - d1) / n * 4.0).max(0.0) * hash(cx as i32, cy as i32, 3).powi(3);
                plus(c, WHITE, glint * sp * 1.6 + (hash(cx as i32, cy as i32, 4) - 0.5) * 0.08)
            })
        }
        "block_glitch" => {
            let mut out = s.img.clone();
            let shift = p.f("channel_shift");
            for i in 0..p.i("block_count") {
                let r = |k: i32| hash(i, k, 77);
                let (w, h) = (4.0 + r(0) * (p.f("max_width") - 4.0), 2.0 + r(1) * (p.f("max_height") - 2.0));
                let (x0, y0) = (r(2) * s.w - w / 3.0, r(3) * s.h);
                let d = (r(4) - 0.5) * 2.0 * p.f("displacement");
                stamp(&mut out, (x0, y0, x0 + w, y0 + h), |x, y| ([s.at(x + d + shift, y)[0], s.at(x + d, y)[1], s.at(x + d - shift, y)[2]], 1.0));
            }
            let n = p.pc("noise");
            Src::new(&out).shade(|x, y, c| if hash(x as i32 / 3, y as i32, 5) < n * 0.4 { mix(c, gray(hash(x as i32, y as i32, 6)), 0.7) } else { c })
        }
        "glitch_shift" => {
            let (k, n) = (p.pc("intensity"), p.f("bands"));
            s.warp(|x, y| {
                let band = (y / s.h * n + noise(y * 0.05, 0.0, 1) * 0.8) as i32;
                let d = if hash(band, 0, 3) < 0.6 { (hash(band, 1, 3) - 0.5) * k * s.w * 0.5 } else { 0.0 };
                ((x + d).rem_euclid(s.w), y)
            })
        }
        "datamosh" => {
            let (k, cor, n, split, across) = (p.pc("amount"), p.pc("corruption"), p.f("block_size"), p.pc("channel_shift") * 12.0, p.is("direction", "horizontal"));
            s.shade(|x, y, c| {
                let (bx, by) = ((x / n) as i32, (y / n) as i32);
                if noise(bx as f32 * 0.3, by as f32 * 0.3, 1) > 0.25 + cor * 0.75 {
                    return c;
                }
                let d = noise(bx as f32 * 0.2, by as f32 * 0.6, 2) * k * s.w.min(s.h) * 0.5;
                // Smeared: the same place again and again along the way.
                let (x2, y2) = if across { (x - d * (0.4 + 0.6 * ((x / n).fract())), y) } else { (x, y - d * (0.4 + 0.6 * ((y / n).fract()))) };
                [s.at(x2 + split, y2)[0], s.at(x2, y2)[1], s.at(x2 - split, y2)[2]]
            })
        }
        "pixel_sorting" => pixel_sort(s, p),
        "minecraft_grass" => {
            let (n, gr, di, top) = (p.f("block_size"), p.f("grass_rows"), p.f("dirt_rows"), p.on("top_edge"));
            let (g, d) = (p.color("grass_color"), p.color("dirt_color"));
            paint(s.img.width(), s.img.height(), |x, y| {
                // Rows from the outer edge inwards, dirt first.
                let row = ((if top { y } else { s.h - 1.0 - y }) / n).floor();
                let col = (x / n) as i32;
                let ragged = |k: i32| (hash(col, k, 2) * 2.0).floor();
                if row >= di + gr - ragged(0) {
                    return s.at4(x, y);
                }
                let v = 0.82 + 0.36 * hash(col, row as i32, 4);
                let c = if row >= di - ragged(1) { g } else { d };
                let [r, g, b] = times(c, v);
                [r, g, b, 1.0]
            })
        }
        _ => return None,
    })
}

fn pixel_sort(s: &Src, p: &P) -> RgbaImage {
    let down = p.is("direction", "vertical");
    let (lo, hi, most, chance, hue) = (p.pc("low_threshold"), p.pc("high_threshold"), p.i("max_length") as usize, p.pc("probability"), p.is("metric", "hue"));
    let key = |c: &Px<u8>| {
        let c: C = std::array::from_fn(|i| c.0[i] as f32 / 255.0);
        if hue { to_hsv(c).0 / 360.0 } else { lum(c) }
    };
    let mut img = if down { image::imageops::rotate90(s.img) } else { s.img.clone() };
    let row = img.width() as usize * 4;
    img.par_chunks_mut(row).enumerate().for_each(|(y, line)| {
        let mut px: Vec<Px<u8>> = line.chunks_exact(4).map(|c| Px([c[0], c[1], c[2], c[3]])).collect();
        let mut i = 0;
        while i < px.len() {
            let mut end = i;
            let limit = (most as f32 * (0.4 + 0.6 * hash(i as i32, y as i32, 1))).max(2.0) as usize;
            while end < px.len() && end - i < limit && (lo..=hi).contains(&key(&px[end])) {
                end += 1;
            }
            if end - i > 1 && hash(i as i32, y as i32, 2) < chance {
                px[i..end].sort_by(|a, b| key(a).total_cmp(&key(b)));
            }
            i = end.max(i + 1);
        }
        for (to, from) in line.chunks_exact_mut(4).zip(px) {
            to.copy_from_slice(&from.0);
        }
    });
    if down { image::imageops::rotate270(&img) } else { img }
}
