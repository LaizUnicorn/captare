//! Effects that only change colors.

use super::*;

/// Ordered dithering: thresholds of an `n`×`n` pattern, 0 to 1.
fn bayer(mut x: i32, mut y: i32, n: i32) -> f32 {
    let (mut v, mut m) = (0, n);
    while m > 1 {
        v = v * 4 + [[0, 2], [3, 1]][(y & 1) as usize][(x & 1) as usize];
        (x, y, m) = (x >> 1, y >> 1, m / 2);
    }
    (v as f32 + 0.5) / (n * n) as f32
}

pub(super) fn apply(s: &Src, id: &str, p: &P) -> Option<RgbaImage> {
    Some(match id {
        "clarity" => {
            let (soft, k) = (s.blurred((s.w.min(s.h) * 0.05).clamp(4.0, 60.0)), p.pc("amount"));
            let soft = Src::new(&soft);
            s.shade(|x, y, c| {
                let l = lum(c);
                // The middle tones most.
                let d = (l - lum(soft.near(x, y))) * k * 1.5 * (1.0 - (2.0 * l - 1.0).powi(2));
                c.map(|v| v + d)
            })
        }
        "color_balance" => {
            let of = |n: &str| ["red", "green", "blue"].map(|c| p.pc(&format!("{n}_{c}")) * 0.4);
            let (sh, mi, hi) = (of("shadows"), of("midtones"), of("highlights"));
            s.shade(|_, _, c| {
                let l = lum(c);
                let (a, b) = (1.0 - step(0.0, 0.5, l), step(0.5, 1.0, l));
                let m = 1.0 - a - b;
                std::array::from_fn(|i| c[i] + sh[i] * a + mi[i] * m + hi[i] * b)
            })
        }
        "cross_process" => {
            let k = p.pc("strength");
            s.shade(|_, _, c| {
                let curve = |v: f32| step(-0.05, 1.05, v);
                mix(c, [curve(curve(c[0])), curve(c[1]) * 1.04, 0.12 + c[2] * 0.72], k)
            })
        }
        "dehaze" => {
            let k = p.pc("amount");
            let soft = s.blurred((s.w.min(s.h) * 0.04).clamp(3.0, 40.0));
            let soft = Src::new(&soft);
            s.shade(|x, y, c| {
                let b = soft.near(x, y);
                // The darkest channel nearby tells how much haze there is.
                let haze = b[0].min(b[1]).min(b[2]);
                if k >= 0.0 {
                    let t = (1.0 - 0.85 * k * haze).max(0.2);
                    c.map(|v| (v - 1.0) / t + 1.0 - 0.05 * k * (1.0 - v))
                } else {
                    mix(c, gray(0.9), -k * 0.7)
                }
            })
        }
        "duotone" => {
            let stops = [p.color("shadow_color"), p.color("midtone_color"), p.color("highlight_color")];
            let (k, g, b) = (p.pc("contrast"), 1.0 / p.f("gamma").max(0.05), p.pc("blend"));
            s.shade(|_, _, c| mix(c, ramp(&stops, contrast(gray(lum(c)), k)[0].powf(g)), b))
        }
        "film_emulation" => {
            let (shadow, light, sat) = match p.text("preset").as_str() {
                "warm" => ([0.08, 0.02, -0.04], [0.10, 0.04, -0.08], 1.05),
                "cool" => ([-0.05, 0.0, 0.09], [-0.05, 0.02, 0.07], 0.95),
                "faded" => ([0.09, 0.08, 0.10], [-0.04, -0.05, -0.08], 0.7),
                "cross_processed" => ([-0.06, 0.03, 0.12], [0.10, 0.08, -0.12], 1.25),
                _ => ([0.02, 0.0, 0.03], [0.04, 0.02, -0.04], 0.9),
            };
            let (k, grain, fade, con) = (p.pc("strength"), p.pc("grain"), p.pc("fade"), p.pc("contrast"));
            s.shade(|x, y, c| {
                let l = lum(c);
                let t = plus(plus(saturate(contrast(c, con), sat), shadow, 1.0 - l), light, l);
                let t = mix(t, plus(gray(0.14), t, 0.78), fade);
                let g = (hash(x as i32, y as i32, 7) - 0.5) * grain * 0.35;
                plus(mix(c, t, k), WHITE, g)
            })
        }
        "lomo" => {
            let k = p.pc("strength");
            s.shade(|x, y, c| {
                let t = saturate(contrast(c, 1.35), 1.3);
                let t = [t[0] * 1.08, t[1], t[2] * 0.88];
                mix(c, times(t, 1.0 - 0.75 * step(0.35, 1.0, s.out(x, y))), k)
            })
        }
        "shadows_highlights" => {
            let (a, b) = (p.pc("shadows") * 0.5, p.pc("highlights") * 0.5);
            s.shade(|_, _, c| {
                let l = lum(c);
                let d = a * (1.0 - step(0.0, 0.6, l)) + b * step(0.4, 1.0, l);
                if d >= 0.0 { mix(c, WHITE, d) } else { times(c, 1.0 + d) }
            })
        }
        "split_toning" => {
            let (a, b) = (p.color("shadow_color"), p.color("highlight_color"));
            let (k, m) = (p.pc("strength"), 0.5 - p.pc("balance") * 0.4);
            s.shade(|_, _, c| {
                let l = lum(c);
                let tint = mix(a, b, step(m - 0.35, m + 0.35, l));
                // As bright as it was.
                mix(c, plus(tint, WHITE, l - lum(tint)), k)
            })
        }
        "color_splash" => {
            let (hue, tol) = (p.f("hue"), p.f("tolerance"));
            s.shade(|_, _, c| {
                let (h, sat, _) = to_hsv(c);
                let d = (h - hue + 180.0).rem_euclid(360.0) - 180.0;
                let keep = (1.0 - step(tol * 0.8, tol * 1.2, d.abs())) * step(0.05, 0.2, sat);
                mix(gray(lum(c)), c, keep)
            })
        }
        "heat_map" => {
            let stops = [[0.0, 0.0, 0.0], [0.35, 0.0, 0.3], [0.85, 0.1, 0.05], [1.0, 0.6, 0.0], [1.0, 0.95, 0.4], WHITE];
            s.shade(|_, _, c| ramp(&stops, lum(c)))
        }
        "thermal_vision" => {
            let stops = [[0.02, 0.0, 0.2], [0.25, 0.0, 0.6], [0.75, 0.05, 0.55], [0.98, 0.35, 0.1], [1.0, 0.8, 0.15], [1.0, 1.0, 0.85]];
            let (n, k, glow, b, inv) = (p.f("levels"), p.pc("contrast"), p.pc("glow"), p.pc("blend"), p.on("invert"));
            let soft = s.blurred(8.0);
            let soft = Src::new(&soft);
            s.shade(|x, y, c| {
                let l = contrast(gray(lum(c) * (1.0 - glow * 0.5) + lum(soft.near(x, y)) * glow * 0.5), k)[0];
                let l = if inv { 1.0 - l } else { l };
                let q = (l * (n - 1.0)).round() / (n - 1.0).max(1.0);
                let warm = lum(soft.near(x, y)) * glow * 0.25;
                mix(c, plus(ramp(&stops, q), [1.0, 0.5, 0.2], warm), b)
            })
        }
        "palette_map" => {
            let n = p.f("levels") - 1.0;
            s.shade(|_, _, c| c.map(|v| (v * n).round() / n))
        }
        "radial_rainbow" => {
            let (k, n) = (p.pc("strength"), p.f("rotations"));
            s.shade(|x, y, c| {
                let a = (y - s.h / 2.0).atan2(x - s.w / 2.0) / TAU * 360.0 * n;
                let tint = hsv(a, 0.9, 1.0);
                mix(c, plus(times(tint, lum(c)), tint, 0.25), k)
            })
        }
        "pop_art_grid" => {
            let colors = [1, 2, 3, 4].map(|i| p.color(&format!("color_{i}")));
            let k = p.pc("strength");
            s.shade(|x, y, _| {
                let (hw, hh) = (s.w / 2.0, s.h / 2.0);
                let i = (x >= hw) as usize + 2 * (y >= hh) as usize;
                let c = s.at((x % hw) * 2.0, (y % hh) * 2.0);
                let l = (contrast(gray(lum(c)), 1.6)[0] * 3.0).round() / 3.0;
                mix(c, ramp(&[times(colors[i], 0.15), colors[i], WHITE], l), k)
            })
        }
        "dithering" => dither(s, p),
        "infrared" => {
            let (k, fol, sky, glow, con) = (p.pc("intensity"), p.pc("foliage"), p.pc("sky_darkening"), p.pc("glow"), p.pc("contrast"));
            let soft = s.blurred(14.0);
            let soft = Src::new(&soft);
            s.shade(|x, y, c| {
                let green = (c[1] - c[0].max(c[2]) * 0.8).max(0.0) * 2.5 * fol;
                let blue = (c[2] - c[0].max(c[1]) * 0.9).max(0.0) * 2.0 * sky;
                let l = (lum(c) + green * 0.6 - blue * 0.7 + lum(soft.near(x, y)) * glow * 0.35).clamp(0.0, 1.0);
                let t = [l + green * 0.25, l * (1.0 - fol * 0.25) + 0.05, l * (1.0 - fol * 0.1) + 0.08];
                mix(c, contrast(t, con), k)
            })
        }
        "retro_sunset" => {
            let (k, lines) = (p.pc("strength"), p.on("lines"));
            let stops = [[0.16, 0.02, 0.35], [0.75, 0.1, 0.55], [1.0, 0.35, 0.35], [1.0, 0.75, 0.25]];
            s.shade(|x, y, c| {
                let t = y / s.h;
                let mut sun = ramp(&stops, t);
                let gap = (s.h / 26.0).max(3.0);
                if lines && t > 0.5 && y.rem_euclid(gap) < gap * (t - 0.5) {
                    sun = times(sun, 0.35);
                }
                let _ = x;
                mix(c, plus(times(sun, 0.35 + lum(c) * 0.8), c, 0.12), k)
            })
        }
        "stripe_overlay" => {
            let (w, g, a, k) = (p.f("width"), p.f("gap"), p.f("angle").to_radians(), p.pc("opacity"));
            let (c2, alpha) = p.rgba("color");
            s.shade(|x, y, c| {
                let v = (x * a.sin() + y * a.cos()).rem_euclid(w + g);
                // Soft for half a pixel at the edges.
                let on = (v.min(w - v) + 0.5).clamp(0.0, 1.0);
                mix(c, c2, on * k * alpha)
            })
        }
        "tv_static" => {
            let k = p.pc("amount");
            s.shade(|x, y, c| mix(c, gray(hash(x as i32, y as i32, 3)), k))
        }
        "film_grain" => {
            let (k, mono) = (p.pc("amount") * 0.5, p.on("monochrome"));
            s.shade(|x, y, c| {
                let (xi, yi) = (x as i32, y as i32);
                let n = |i: i32| hash(xi, yi, i) + hash(xi / 2, yi / 2, i + 9) - 1.0;
                // Most in the middle tones, as on film.
                let m = k * (1.0 - 0.6 * (2.0 * lum(c) - 1.0).abs());
                if mono { plus(c, WHITE, n(1) * m) } else { [c[0] + n(1) * m, c[1] + n(2) * m, c[2] + n(3) * m] }
            })
        }
        "perlin_noise" => {
            let (size, oct, per, k, mono) = (p.f("scale"), p.i("octaves"), p.f("persistence"), p.pc("strength"), p.on("monochrome"));
            let v = |x: f32, y: f32, seed: i32| {
                let (mut sum, mut a, mut all, mut f) = (0.0, 1.0, 0.0, 1.0 / size);
                for o in 0..oct {
                    sum += noise(x * f, y * f, seed + o) * a;
                    all += a;
                    a *= per;
                    f *= 2.0;
                }
                sum / all
            };
            s.shade(|x, y, c| {
                let n = if mono { gray(v(x + 0.37, y + 0.61, 1)) } else { [v(x + 0.37, y + 0.61, 1), v(x + 0.37, y + 0.61, 40), v(x + 0.37, y + 0.61, 80)] };
                mix(c, n, k)
            })
        }
        "scanlines" => {
            let (n, k) = (p.i("line_spacing"), p.pc("opacity"));
            s.shade(|_, y, c| if (y as i32) % n < (n + 1) / 2 { c } else { times(c, 1.0 - k) })
        }
        _ => return None,
    })
}

fn dither(s: &Src, p: &P) -> RgbaImage {
    let gb = [[0.06, 0.22, 0.06], [0.19, 0.38, 0.19], [0.55, 0.67, 0.06], [0.61, 0.74, 0.06]];
    let palette = p.text("palette");
    let near = move |c: C| -> C {
        let q = |v: f32, n: f32| (v.clamp(0.0, 1.0) * n).round() / n;
        match palette.as_str() {
            "gray_4" => gray(q(lum(c), 3.0)),
            "rgb_8" => c.map(|v| q(v, 1.0)),
            "web_safe" => c.map(|v| q(v, 5.0)),
            "game_boy" => gb[(lum(c).clamp(0.0, 1.0) * 3.0).round() as usize],
            _ => gray(q(lum(c), 1.0)),
        }
    };
    let k = p.pc("strength");
    let method = p.text("method");
    if let Some(n) = method.strip_prefix("bayer_").and_then(|n| n.split('x').next()).and_then(|n| n.parse::<i32>().ok()) {
        let spread = if p.is("palette", "web_safe") { 0.2 } else if p.is("palette", "gray_4") || p.is("palette", "game_boy") { 0.33 } else { 1.0 };
        return s.shade(|x, y, c| mix(c, near(plus(c, WHITE, (bayer(x as i32, y as i32, n) - 0.5) * spread)), k));
    }
    // What a pixel's color is off by goes to its neighbours, so these run in order.
    let spread: &[(i32, usize, f32)] = if method == "atkinson" {
        &[(1, 0, 0.125), (2, 0, 0.125), (-1, 1, 0.125), (0, 1, 0.125), (1, 1, 0.125), (0, 2, 0.125)]
    } else {
        &[(1, 0, 7.0 / 16.0), (-1, 1, 3.0 / 16.0), (0, 1, 5.0 / 16.0), (1, 1, 1.0 / 16.0)]
    };
    let w = s.img.width() as usize;
    let mut off = vec![vec![BLACK; w + 4]; 3];
    let mut out = s.img.clone();
    for (y, line) in out.rows_mut().enumerate() {
        // Every other row runs backwards, which avoids patterns.
        let back = y % 2 == 1;
        let mut line: Vec<&mut Px<u8>> = line.collect();
        for i in 0..w {
            let x = if back { w - 1 - i } else { i };
            let p = &mut line[x];
            let c: C = std::array::from_fn(|i| p.0[i] as f32 / 255.0);
            let want = plus(c, off[0][x + 2], 1.0);
            let got = near(want);
            let e: C = std::array::from_fn(|i| (want[i] - got[i]).clamp(-1.0, 1.0));
            for (dx, dy, f) in spread {
                let at = (x as i32 + 2 + if back { -dx } else { *dx }) as usize;
                off[*dy][at] = plus(off[*dy][at], e, *f);
            }
            let c = mix(c, got, k);
            for i in 0..3 {
                p.0[i] = (c[i].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            }
        }
        off.rotate_left(1);
        off[2].fill(BLACK);
    }
    out
}
