//! Borders and frames: the canvas grows and the picture stays whole.

use super::*;

/// A place in a border.
struct Edge {
    /// On the new canvas.
    x: f32,
    y: f32,
    /// From the picture (0) outwards (1), and the same in pixels.
    t: f32,
    d: f32,
    /// The side it is on (0 top, 1 right, 2 bottom, 3 left) and how far along it (px).
    side: usize,
    along: f32,
    /// The side's whole length.
    len: f32,
}

impl Edge {
    /// Light from the top left on a surface facing outwards.
    fn light(&self) -> f32 {
        [1.0, -0.6, -1.0, 0.6][self.side]
    }
    /// A rounded surface: how much light it gets, -1 to 1.
    fn round(&self) -> f32 {
        // The outer half faces outwards, the inner half inwards.
        self.light() * ((self.t - 0.5) * PI).sin()
    }
}

/// The picture in a border of `n` pixels on every side.
fn around(s: &Src, n: f32, f: impl Fn(&Edge) -> C + Sync) -> RgbaImage {
    framed(s, [n; 4], |e| {
        let c = f(e);
        [c[0], c[1], c[2], 1.0]
    })
}

/// The same with sides of different widths (top, right, bottom, left).
fn framed(s: &Src, n: [f32; 4], f: impl Fn(&Edge) -> [f32; 4] + Sync) -> RgbaImage {
    let (w, h) = crate::clamp_size((s.w + n[1] + n[3]) as u64, (s.h + n[0] + n[2]) as u64);
    let (wf, hf) = (w as f32, h as f32);
    paint(w, h, |x, y| {
        let (px, py) = (x - n[3], y - n[0]);
        let out = [-py, px - (s.w - 1.0), py - (s.h - 1.0), -px];
        // Relative to each side's width, so that corners meet on the diagonal.
        let (mut side, mut t) = (0, f32::MIN);
        for i in 0..4 {
            let v = if n[i] > 0.0 { out[i] / n[i] } else { f32::MIN };
            if v > t {
                (side, t) = (i, v);
            }
        }
        if t <= 0.0 {
            return s.px(px as i32, py as i32);
        }
        let (along, len) = if side % 2 == 0 { (x, wf) } else { (y, hf) };
        f(&Edge { x, y, t: t.min(1.0), d: out[side], side, along, len })
    })
}

/// A thin line at `at` pixels from the picture: how much it covers.
fn line(e: &Edge, at: f32, w: f32) -> f32 {
    (w / 2.0 + 0.5 - (e.d - at).abs()).clamp(0.0, 1.0)
}

/// Inner and outer lines around a metal border.
fn rims(p: &P, e: &Edge, n: f32, c: C, dark: C) -> C {
    let w = (n * 0.05).max(1.0);
    let inner = p.on("inner_line") as i32 as f32 * line(e, w, w);
    let outer = p.effect.params.iter().any(|(q, _)| q.key == "outer_line") && p.on("outer_line");
    mix(c, dark, inner.max(outer as i32 as f32 * line(e, n - w, w)) * 0.85)
}

pub(super) fn apply(s: &Src, id: &str, p: &P) -> Option<RgbaImage> {
    let n = if p.effect.params.iter().any(|(q, _)| q.key == "border_size") { p.f("border_size") } else { 0.0 };
    Some(match id {
        "golden_border" | "chrome_border" | "crimson_border" => {
            let col = p.color("color");
            let (bevel, refl) = match id {
                "golden_border" => (p.pc("bevel_strength"), 0.45),
                "chrome_border" => (p.pc("bevel_strength"), p.pc("reflectivity")),
                _ => (0.35, 0.1),
            };
            let glow = if id == "crimson_border" { p.pc("glow") } else { 0.0 };
            around(s, n, |e| {
                let c = plus(col, WHITE, e.round() * bevel * 0.45);
                // Bands of a room mirrored in the metal.
                let band = ((e.t * 2.2 + e.along / e.len * 1.5) * PI * 2.0).sin() * 0.5 + 0.5;
                let c = plus(c, WHITE, (band.powi(3) - 0.35) * refl * 0.5);
                let brushed = noise(if e.side % 2 == 0 { e.x / 40.0 } else { e.x }, if e.side % 2 == 0 { e.y } else { e.y / 40.0 }, 1) - 0.5;
                let c = plus(c, WHITE, brushed * 0.06);
                let c = mix(c, [1.0, 0.35, 0.3], glow * (1.0 - e.t).powi(2) * 0.8);
                rims(p, e, n, c, times(col, 0.3))
            })
        }
        "rainbow_border" => {
            let (sat, v, h, g) = (p.pc("saturation"), p.pc("brightness"), p.f("hue"), p.pc("glow"));
            around(s, n, |e| {
                let (cx, cy) = (s.w / 2.0 + n, s.h / 2.0 + n);
                let c = hsv((e.y - cy).atan2(e.x - cx).to_degrees() + h, sat, v);
                let c = plus(c, WHITE, g * 0.6 * (1.0 - (e.t * 2.0 - 1.0).abs()).powi(2));
                rims(p, e, n, c, [0.1; 3])
            })
        }
        "gradient_fade_border" => {
            let (a, b, c, m, g) = (p.color("inner_color"), p.color("middle_color"), p.color("outer_color"), 1.0 - p.pc("middle_position"), p.on("glow"));
            around(s, n, |e| {
                let col = if e.t < m { mix(a, b, e.t / m) } else { mix(b, c, (e.t - m) / (1.0 - m)) };
                if g { screen(col, times(a, (-e.d / 5.0).exp())) } else { col }
            })
        }
        "neon_border" => {
            let (col, back, g, w, two) = (p.color("color"), p.color("background_color"), p.pc("glow"), p.f("tube_width"), p.on("double_tube"));
            around(s, n, |e| {
                let one = |at: f32| {
                    let d = (e.d - n * at).abs();
                    (1.0 - step(w * 0.35, w * 0.75 + 0.5, d), (-d / (n * 0.05 + n * 0.28 * g)).exp())
                };
                let (mut tube, mut halo) = one(if two { 0.32 } else { 0.5 });
                if two {
                    let (t, h) = one(0.7);
                    (tube, halo) = (tube.max(t), halo.max(h));
                }
                mix(screen(back, times(col, halo * g)), mix(col, WHITE, 0.65), tube)
            })
        }
        "candy_cane_border" => {
            let (w, a, b, sh) = (p.f("stripe_width"), p.color("color"), p.color("second_color"), p.pc("shine"));
            around(s, n, |e| {
                let v = (e.x + e.y).rem_euclid(w * 2.0) * FRAC_1_SQRT_2;
                let edge = v.min((w * SQRT_2 - v).abs());
                let first = v < w * FRAC_1_SQRT_2;
                let c = if first { mix(b, a, 0.5 + (w * FRAC_1_SQRT_2 - v).abs().min(v).min(0.5)) } else { mix(a, b, 0.5 + edge.min(0.5)) };
                let glint = (1.0 - ((e.t - 0.68).abs() / 0.14)).max(0.0);
                plus(times(c, 0.72 + 0.28 * (e.t * PI).sin()), WHITE, glint * sh * 0.8)
            })
        }
        "wooden_frame" => {
            let (g, b, col) = (p.pc("grain"), p.pc("bevel_strength"), p.color("color"));
            around(s, n, |e| {
                let (u, v) = if e.side % 2 == 0 { (e.x, e.y) } else { (e.y + 500.0, e.x) };
                let rings = (v * 0.35 + cloud(u / 90.0, v / 14.0, 4, 1 + e.side as i32) * 18.0).sin();
                let fine = noise(u / 30.0, v * 1.3, 9) - 0.5;
                let c = times(col, 1.0 + (rings * 0.16 + fine * 0.35) * g);
                let c = plus(c, WHITE, e.round() * b * 0.22);
                // Mitred corners and the shadow at the picture.
                let corner = e.along.min(e.len - 1.0 - e.along);
                let joint = (1.0 - (corner - (n - e.d)).abs() / 1.2).max(0.0);
                times(c, (1.0 - joint * 0.45) * (1.0 - b * 0.5 * (-e.d / (n * 0.07)).exp()))
            })
        }
        "marble_border" => {
            let (base, vein, k, size, bevel) = (p.color("color"), p.color("vein_color"), p.pc("vein_strength"), p.f("vein_scale") * 2.0, p.on("bevel"));
            around(s, n, |e| {
                let bent = cloud(e.x / size, e.y / size, 5, 2);
                let v = 1.0 - ((e.x + e.y * 0.6) / size + bent * 5.0).sin().abs();
                let c = mix(base, vein, v.powi(5) * k + (bent - 0.5) * 0.25 * k);
                if bevel { plus(c, WHITE, e.light() * -0.25 * (-e.d / (n * 0.08).max(1.5)).exp()) } else { c }
            })
        }
        "brick_wall_border" => {
            let (a, m, w, var, b) = (p.color("brick_color"), p.color("mortar_color"), p.f("mortar_thickness"), p.pc("color_variation"), p.pc("bevel_strength"));
            let (bw, bh) = ((n * 0.75).max(12.0), (n * 0.33).max(6.0));
            around(s, n, |e| {
                let row = (e.y / bh).floor();
                let x = e.x + if row as i32 % 2 == 0 { 0.0 } else { bw / 2.0 };
                let (col, fx, fy) = ((x / bw).floor(), x.rem_euclid(bw), e.y.rem_euclid(bh));
                let d = fx.min(bw - fx).min(fy.min(bh - fy)) - w / 2.0;
                let rough = cloud(e.x / 4.0, e.y / 4.0, 3, 3) - 0.5;
                if d < 0.0 {
                    return plus(m, WHITE, rough * 0.2);
                }
                let c = times(a, 1.0 + (hash(col as i32, row as i32, 4) - 0.5) * var + rough * 0.3);
                let up = if fy < bh / 2.0 && fy <= fx.min(bw - fx) || fx < bw / 2.0 && fx <= fy.min(bh - fy) { 1.0 } else { -1.0 };
                plus(c, WHITE, up * b * 0.3 * (1.0 - d / (bh * 0.18)).max(0.0))
            })
        }
        "mosaic_tile_border" => {
            let (q, g, w, var, sat) = (p.f("tile_size"), p.color("grout_color"), p.f("grout_width"), p.pc("color_variation"), p.pc("saturation"));
            around(s, n, |e| {
                let (cx, cy) = ((e.x / q).floor(), (e.y / q).floor());
                let (fx, fy) = (e.x.rem_euclid(q), e.y.rem_euclid(q));
                let d = fx.min(q - fx).min(fy.min(q - fy)) - w / 2.0;
                let r = hash(cx as i32, cy as i32, 1);
                let c = hsv(200.0 + (r - 0.5) * 360.0 * var, sat * 0.8, 0.65 + 0.35 * hash(cx as i32, cy as i32, 2));
                let c = plus(c, WHITE, (0.5 - (fx + fy) / (2.0 * q)) * 0.25);
                mix(g, c, d + 0.5)
            })
        }
        "stained_glass_border" => {
            let (w, l, b, g, inner) = (p.f("panel_width"), p.f("lead_width"), p.pc("brightness"), p.on("glow"), p.on("inner_line"));
            const JEWELS: [f32; 6] = [355.0, 215.0, 130.0, 45.0, 285.0, 185.0];
            around(s, n, |e| {
                let panels = (e.len / w).round().max(1.0);
                let pw = e.len / panels;
                let i = (e.along / pw).floor();
                let f = e.along - i * pw;
                // Each panel is cut in two along a slanted line.
                let cut = if i as i32 % 2 == 0 { f / pw } else { 1.0 - f / pw } * n * 0.6 + n * 0.2;
                let which = (hash(i as i32, e.side as i32 * 2 + (e.d > cut) as i32, 3) * 6.0) as usize;
                let c = hsv(JEWELS[which.min(5)], 0.85, b * (0.75 + 0.4 * noise(e.x / 7.0, e.y / 7.0, 4)));
                let mid = (1.0 - (f / pw * 2.0 - 1.0).abs()) * (1.0 - (e.t * 2.0 - 1.0).abs());
                let c = if g { plus(c, WHITE, mid * 0.4) } else { c };
                let mut d = f.min(pw - f).min((e.d - cut).abs()).min(n - e.d);
                if inner {
                    d = d.min(e.d);
                }
                mix(c, [0.08, 0.08, 0.1], (l / 2.0 + 0.5 - d).clamp(0.0, 1.0))
            })
        }
        "zigzag_border" => {
            let (th, tw, a, b, stripe) = (p.pc("tooth_height") * n, p.f("tooth_width"), p.color("color"), p.color("accent_color"), p.on("accent_stripe"));
            // The teeth bite into the picture, so they are drawn after the border.
            let base = around(s, n, |e| if stripe { mix(a, b, line(e, n * 0.55, (n * 0.12).max(1.5))) } else { a });
            let q = Src::new(&base);
            let (w, h) = (q.w, q.h);
            q.shade(|x, y, c| {
                let d = [(y - n, x), (w - 1.0 - n - x, y), (h - 1.0 - n - y, x), (x - n, y)];
                let mut on = 0.0f32;
                for (depth, along) in d {
                    if depth >= -0.5 {
                        let tooth = th * (1.0 - to_line(along, tw) / (tw / 2.0));
                        on = on.max((tooth - depth + 0.5).clamp(0.0, 1.0));
                    }
                }
                if x < n || y < n || x > w - 1.0 - n || y > h - 1.0 - n { c } else { mix(c, a, on) }
            })
        }
        "rope_border" => {
            let (col, back, k, f) = (p.color("rope_color"), p.color("background_color"), p.pc("twist_density"), p.pc("fibers"));
            around(s, n, |e| {
                let v = (e.t - 0.5) * 2.2;
                if v.abs() > 1.0 {
                    return back;
                }
                let twist = n * (1.6 - k);
                let u = (e.along + v * twist * 0.45) / twist * 2.0;
                let strand = u.rem_euclid(1.0);
                let round = (strand * PI).sin();
                let fib = (noise(e.along * 0.4 + v * 9.0, v * 14.0 - e.along * 0.15, 5) - 0.5) * f * 0.5;
                times(col, (0.35 + 0.75 * round.powf(0.6)) * (1.0 - v * v * 0.55) * (1.0 + fib))
            })
        }
        "chain_link_border" => {
            let (col, back, q, w, hi) = (p.color("wire_color"), p.color("background_color"), p.f("cell_size"), p.f("wire_width"), p.on("shine"));
            around(s, n, |e| {
                let (u, v) = ((e.x + e.y) * FRAC_1_SQRT_2, (e.x - e.y) * FRAC_1_SQRT_2);
                let (a, b) = (to_line(u, q), to_line(v, q));
                // Over and under in turn.
                let over = ((u / q).round() as i32 + (v / q).round() as i32) % 2 == 0;
                let (d, hidden) = if a < b { (a, !over && b < w) } else { (b, over && a < w) };
                let round = (1.0 - (d / (w / 2.0)).powi(2)).max(0.0).sqrt();
                let c = times(col, 0.45 + 0.55 * round);
                let c = if hi { plus(c, WHITE, round.powi(6) * 0.35) } else { c };
                let rail = e.d < w || e.d > n - w;
                let c = mix(back, times(c, if hidden { 0.6 } else { 1.0 }), (w / 2.0 + 0.5 - d).clamp(0.0, 1.0));
                if rail { times(col, 0.85) } else { c }
            })
        }
        "celtic_knot_border" => {
            let (col, back, w, dark) = (p.color("knot_color"), p.color("background_color"), p.pc("strand_width") * n * 0.45, p.on("outline"));
            around(s, n, |e| {
                // Two waves that cross, the upper one changing at every crossing.
                let waves = (e.len / (n * 1.6)).round().max(1.0);
                let a = e.along / e.len * waves * TAU;
                let v = (e.t - 0.5) * n;
                let amp = n * 0.27;
                let slope = (amp * a.cos() * waves * TAU / e.len).abs();
                let k = 1.0 / (1.0 + slope * slope).sqrt();
                let (d1, d2) = ((v - a.sin() * amp).abs() * k, (v + a.sin() * amp).abs() * k);
                let first_up = (a / PI + 0.5).floor() as i32 % 2 == 0;
                let mut c = back;
                for (d, top) in if first_up { [(d2, false), (d1, true)] } else { [(d1, false), (d2, true)] } {
                    let half = w / 2.0;
                    let edge = if dark { 1.5 + n * 0.015 } else { 0.0 };
                    c = mix(c, times(back, 0.35), (half + edge + 0.5 - d).clamp(0.0, 1.0) * dark as i32 as f32);
                    let shade = 0.75 + 0.4 * (1.0 - (d / half).min(1.0).powi(2)) - if top { 0.0 } else { 0.08 };
                    c = mix(c, times(col, shade), (half + 0.5 - d).clamp(0.0, 1.0));
                }
                mix(c, col, line(e, 1.5, 2.0).max(line(e, n - 1.5, 2.0)))
            })
        }
        "art_deco_border" => {
            let (back, col, gap, rays, lines) = (p.color("background_color"), p.color("accent_color"), p.f("fan_spacing"), p.f("fan_rays"), p.on("inner_lines"));
            around(s, n, |e| {
                let fans = (e.len / gap).round().max(1.0);
                let w = e.len / fans;
                let u = e.along.rem_euclid(w) - w / 2.0;
                // Fans open outwards from the inner lines.
                let v = e.d - n * 0.3;
                let d = u.hypot(v);
                let r = (n * 0.6).min(w * 0.48);
                let mut on = 0.0f32;
                if v > 0.0 && d < r + 1.0 {
                    let a = v.atan2(u) / PI * (rays + 1.0);
                    on = on.max((1.1 - (a - a.round()).abs() * d * PI / (rays + 1.0)).clamp(0.0, 1.0));
                    on = on.max((1.6 - (d - r).abs()).clamp(0.0, 1.0)).max((1.2 - (d - r * 0.35).abs()).clamp(0.0, 1.0));
                }
                if lines {
                    for at in [0.05, 0.12, 0.21] {
                        on = on.max(line(e, n * at, 1.2 + (0.05 / at)));
                    }
                }
                on = on.max(line(e, n - 2.0, 2.5));
                mix(back, plus(col, WHITE, 0.12 * ((e.x + e.y) / 38.0).sin()), on)
            })
        }
        "ornate_border" => {
            let (back, col, w, shadow) = (p.color("frame_color"), p.color("ornament_color"), p.f("line_thickness"), p.on("shadow"));
            around(s, n, |e| {
                let waves = (e.len / (n * 1.3)).round().max(1.0);
                let a = e.along / e.len * waves;
                let i = a.floor();
                let up = if i as i32 % 2 == 0 { 1.0 } else { -1.0 };
                let q = e.len / waves;
                let (u, v) = ((a - i - 0.5) * q, (e.t - 0.5) * n * up);
                // A scroll in each field, on a wavy stem.
                let (r, t) = (u.hypot(v - n * 0.03), (v - n * 0.03).atan2(u));
                let turn = (r / (n * 0.085) - t / TAU).rem_euclid(1.0);
                let scroll = if r < n * 0.27 { turn.min(1.0 - turn) * n * 0.085 } else { f32::MAX };
                let stem = (v + (a * PI).sin().abs() * n * 0.27 - n * 0.02).abs();
                let leaf = ((u.abs() - q * 0.36).hypot((v + n * 0.02) * 1.8) - n * 0.055).max(0.0);
                let d = scroll.min(stem).min(leaf);
                let c = mix(back, col, (w / 2.0 + 0.5 - d).clamp(0.0, 1.0));
                let c = mix(c, col, line(e, w * 1.5, w).max(line(e, n - w * 1.5, w)).max(line(e, n - w * 4.0, w * 0.5)));
                if shadow { times(c, 1.0 - 0.45 * (-e.d / (n * 0.08)).exp()) } else { c }
            })
        }
        "circuit_board_border" => {
            let (back, col, dens, glow, inner) = (p.color("board_color"), p.color("trace_color"), p.pc("trace_density"), p.on("glow"), p.on("inner_line"));
            let q = (n / 5.0).max(6.0);
            around(s, n, |e| {
                let (gx, gy) = ((e.x / q).floor() as i32, (e.y / q).floor() as i32);
                let (cx, cy) = ((gx as f32 + 0.5) * q, (gy as f32 + 0.5) * q);
                // Whether a trace joins two neighbouring points of the grid.
                let right = |x: i32, y: i32| hash(x, y, 1) < dens * 0.72;
                let down = |x: i32, y: i32| hash(x, y, 2) < dens * 0.5;
                let at = (e.x, e.y);
                let mut d = f32::MAX;
                let ways = [(right(gx, gy), (q, 0.0)), (right(gx - 1, gy), (-q, 0.0)), (down(gx, gy), (0.0, q)), (down(gx, gy - 1), (0.0, -q))];
                let joined = ways.iter().filter(|w| w.0).count();
                for (on, (dx, dy)) in ways {
                    if on {
                        d = d.min(to_segment(at, (cx, cy), (cx + dx, cy + dy)));
                    }
                }
                let w = q * 0.11;
                let c = plus(back, WHITE, (noise(e.x / 3.0, e.y / 3.0, 3) - 0.5) * 0.03);
                let c = if glow { screen(c, times(col, 0.35 * (-d.min(99.0) / (q * 0.35)).exp())) } else { c };
                let mut c = mix(c, col, (w + 0.5 - d).clamp(0.0, 1.0));
                let r = (e.x - cx).hypot(e.y - cy);
                // A pad where a trace ends.
                if joined == 1 {
                    c = mix(c, plus(col, WHITE, 0.15), (q * 0.3 + 0.5 - r).clamp(0.0, 1.0));
                    c = mix(c, times(back, 0.4), (q * 0.13 + 0.5 - r).clamp(0.0, 1.0));
                }
                if inner { mix(c, col, line(e, 2.5, 2.0)) } else { c }
            })
        }
        "lava_border" => {
            let (rock, hot, dens, g, sparks) = (p.color("rock_color"), p.color("lava_color"), p.pc("crack_density"), p.pc("glow"), p.on("sparks"));
            let q = n * (0.75 - dens * 0.5);
            around(s, n, |e| {
                let bent = (cloud(e.x / 13.0, e.y / 13.0, 3, 1) - 0.5) * q * 0.5;
                let (cx, cy, d1, d2) = nearest(e.x + bent, e.y - bent, q.max(4.0), 0.95, 2);
                let crack = (d2 - d1) / 2.0;
                let stone = times(rock, 0.7 + 0.6 * hash(cx as i32, cy as i32, 4) + (cloud(e.x / 4.0, e.y / 4.0, 4, 3) - 0.5) * 1.1);
                let heat = (-crack / (0.8 + g * n * 0.05)).exp();
                let core = 1.0 - step(0.4, 1.6 + g, crack);
                let c = screen(stone, times(hot, heat * (0.4 + g * 0.8)));
                let c = mix(c, mix(hot, [1.0, 0.95, 0.6], 0.6), core);
                let (_, _, d, _) = nearest(e.x, e.y, 23.0, 1.0, 5);
                if sparks { screen(c, times([1.0, 0.75, 0.3], 1.0 - step(0.5, 1.7, d))) } else { c }
            })
        }
        "frost_border" => {
            let (col, k, clear, sparkle) = (p.color("color"), p.pc("crystallization"), p.pc("transparency"), p.on("sparkle"));
            framed(s, [n; 4], |e| {
                let (cx, cy, d1, d2) = nearest(e.x, e.y, 9.0 + 10.0 * (1.0 - k), 1.0, 1);
                let edge = 1.0 - step(0.3, 2.2, (d2 - d1) / 2.0);
                let a = hash(cx as i32, cy as i32, 2) * TAU;
                // Needles in each crystal, in its own direction.
                let needle = ((e.x * a.cos() + e.y * a.sin()) * 1.4).sin() * 0.5 + 0.5;
                let c = plus(times(col, 0.82 + 0.16 * hash(cx as i32, cy as i32, 3)), WHITE, (edge * 0.22 + needle.powi(4) * 0.12) * k * 1.6);
                let (_, _, d, _) = nearest(e.x, e.y, 27.0, 1.0, 5);
                let c = if sparkle { plus(c, WHITE, 1.0 - step(0.4, 1.8, d)) } else { c };
                // Thinner towards the picture.
                let alpha = 1.0 - clear * (0.35 + 0.65 * (1.0 - e.t)) * (1.0 - edge * k);
                [c[0], c[1], c[2], alpha]
            })
        }
        "starfield_border" => {
            let (back, neb, dens, k, bright) = (p.color("background_color"), p.color("nebula_color"), p.pc("star_density"), p.pc("nebula_intensity"), p.on("bright_stars"));
            around(s, n, |e| {
                let v = cloud(e.x / 60.0 + 2.0 * cloud(e.x / 90.0, e.y / 90.0, 3, 1), e.y / 60.0, 5, 2);
                let c = plus(back, neb, step(0.4, 0.8, v) * k * 2.2);
                overlay::stars(c, e.x, e.y, dens, if bright { 1.0 } else { 0.55 }, bright as i32 as f32 * 0.7)
            })
        }
        "watercolor_border" => {
            let (col, rough, bleed, a) = (p.color("color"), p.pc("roughness"), p.pc("bleed"), p.pc("opacity"));
            let paper = around(s, n, |_| [0.98, 0.97, 0.95]);
            let q = Src::new(&paper);
            q.shade(|x, y, c| {
                let d = (x - n).min(y - n).min(q.w - 1.0 - n - x).min(q.h - 1.0 - n - y);
                let wavy = d + (cloud(x / 24.0, y / 24.0, 4, 1) - 0.5) * n * rough * 1.1;
                let reach = n * bleed * 0.6;
                let wash = 1.0 - step(reach - 2.0, reach + 2.0 + n * 0.08, wavy);
                // Pigment gathers at the edge of a wash.
                let rim = (1.0 - ((wavy - reach).abs() / (n * 0.07 + 1.0))).max(0.0) * 0.35;
                let outer = step(-n * 0.98, -n * 0.8, d - (cloud(x / 15.0, y / 15.0, 3, 2)) * n * rough * 0.25);
                let tone = 0.7 + 0.6 * cloud(x / 45.0, y / 45.0, 5, 3) + rim;
                mix(c, mix(WHITE, col, tone), wash * outer * a)
            })
        }
        "film_strip_frame" => {
            let (hole, col, sides, scratch) = (p.pc("hole_size") * n, p.color("frame_color"), p.on("side_strips"), p.on("scratches"));
            let m = if sides { n } else { 0.0 };
            framed(s, [n, m, n, m], |e| {
                let gap = hole * 1.45;
                let holes = (e.len / gap).floor().max(1.0);
                let u = e.along.rem_euclid(e.len / holes) - e.len / holes / 2.0;
                let v = (e.t - 0.5) * n;
                // A rounded hole; none in the corners of a strip all around.
                let r = hole * 0.16;
                let (dx, dy) = ((u.abs() - hole * 0.36 + r).max(0.0), (v.abs() - hole * 0.5 + r).max(0.0));
                let corner = sides && e.along.min(e.len - e.along) < n;
                let on = if corner { 0.0 } else { (r + 0.5 - dx.hypot(dy)).clamp(0.0, 1.0) };
                let c = if scratch { plus(col, WHITE, step(0.72, 0.8, noise(e.x / 60.0, e.y * 1.7, 1)) * 0.12 + (hash(e.x as i32, e.y as i32, 2) - 0.5) * 0.04) } else { col };
                let [r, g, b] = c;
                [r, g, b, 1.0 - on]
            })
        }
        "polaroid_frame" => {
            let (bottom, col, shadow) = (p.f("bottom_size"), p.color("frame_color"), p.f("shadow_size"));
            let mut card = framed(s, [n, n, bottom, n], |e| {
                let c = plus(col, WHITE, (noise(e.x / 2.0, e.y / 2.0, 1) - 0.5) * 0.015 - 0.12 * (-e.d / 1.5).exp());
                [c[0], c[1], c[2], 1.0]
            });
            let caption = p.text("caption");
            if !caption.trim().is_empty() && let Some(mut pm) = crate::to_pixmap(&card) {
                let room = card.width() as f32 - 2.0 * n;
                let mut size = bottom * 0.42;
                let wide = crate::text::measure(&caption, size, "cursive", false).0;
                size *= (room / wide.max(1.0)).min(1.0);
                let (w, h) = crate::text::measure(&caption, size, "cursive", false);
                let (x, y) = ((card.width() as f32 - w) / 2.0, card.height() as f32 - bottom / 2.0 - h / 2.0);
                let l = crate::text::layout(&caption, size, "cursive", false, false, None);
                if let Some(path) = l.path {
                    let mut ink = tiny_skia::Paint::default();
                    ink.set_color_rgba8(45, 45, 60, 255);
                    ink.anti_alias = true;
                    pm.fill_path(&path, &ink, tiny_skia::FillRule::Winding, tiny_skia::Transform::from_translate(x, y), None);
                }
                card = crate::from_pixmap(&pm);
            }
            let mut fx = Vec::new();
            if p.f("angle").abs() > 0.01 {
                fx.push(crate::ImageEffect::Rotate { degrees: p.f("angle"), upsize: true, clip: false });
            }
            if shadow > 0.0 {
                fx.push(crate::ImageEffect::Shadow { radius: shadow, offset_x: 0, offset_y: (shadow * 0.4) as i32, color: Rgba([0, 0, 0, 120]) });
            }
            super::super::apply(card, &fx)
        }
        _ => return None,
    })
}
