//! Things laid over the picture: weather, stains, sparks, scattered shapes.

use super::*;

/// A number of 0 to 1 for the `i`th thing's `k`th property.
fn r(i: i32, k: i32, seed: i32) -> f32 {
    hash(i, k, seed)
}

pub(super) fn apply(s: &Src, id: &str, p: &P) -> Option<RgbaImage> {
    let big = s.w.max(s.h);
    let small = s.w.min(s.h);
    Some(match id {
        "confetti" | "snowflakes" => {
            let snow = id == "snowflakes";
            let behind = p.on("background");
            let mut layer = if behind { RgbaImage::new(s.img.width(), s.img.height()) } else { s.img.clone() };
            let (lo, hi, a) = (p.f("min_size"), p.f("max_size"), p.pc("opacity"));
            let turned = !snow || p.on("random_angle");
            for i in 0..p.i("count") {
                let (cx, cy) = (r(i, 0, 51) * s.w, r(i, 1, 51) * s.h);
                let n = lo + r(i, 2, 51) * (hi - lo);
                let ang = if turned { r(i, 3, 51) * TAU } else { 0.0 };
                let (sn, cs) = ang.sin_cos();
                let col = if snow { WHITE } else { hsv((r(i, 4, 51) * 8.0).floor() * 45.0, 0.85, 1.0) };
                let round = r(i, 5, 51) < 0.25;
                let thin = 0.35 + 0.65 * r(i, 6, 51);
                stamp(&mut layer, (cx - n, cy - n, cx + n + 1.0, cy + n + 1.0), |x, y| {
                    let (dx, dy) = (x - cx, y - cy);
                    let (u, v) = (dx * cs + dy * sn, dy * cs - dx * sn);
                    let inside = if snow {
                        // Six arms, each with two pairs of twigs.
                        let sixth = PI / 3.0;
                        let t = (v.atan2(u) + sixth / 2.0).rem_euclid(sixth) - sixth / 2.0;
                        let d = u.hypot(v);
                        let q = (d * t.cos(), (d * t.sin()).abs());
                        let h = n / 2.0;
                        let twig = to_segment(q, (h * 0.55, 0.0), (h * 0.85, h * 0.28)).min(to_segment(q, (h * 0.3, 0.0), (h * 0.5, h * 0.2)));
                        let w = (n * 0.045).max(0.45);
                        w + 0.5 - to_segment(q, (0.0, 0.0), (h, 0.0)).min(if n >= 7.0 { twig } else { f32::MAX })
                    } else if round {
                        n * 0.4 - u.hypot(v / thin) + 0.5
                    } else {
                        (n * 0.5 - u.abs()).min(n * 0.5 * thin - v.abs()) + 0.5
                    };
                    (col, inside.clamp(0.0, 1.0) * a)
                });
            }
            if behind {
                let l = Src::new(&layer);
                paint(s.img.width(), s.img.height(), |x, y| {
                    let p = s.px(x as i32, y as i32);
                    lay(l.px(x as i32, y as i32), [p[0], p[1], p[2]], p[3])
                })
            } else {
                layer
            }
        }
        "fake_cursor" => {
            const SHAPE: [(f32, f32); 7] = [(0.0, 0.0), (0.0, 16.0), (3.8, 12.4), (6.4, 18.2), (8.9, 17.1), (6.3, 11.5), (11.4, 11.4)];
            let (fill, border) = (p.color("fill_color"), p.color("border_color"));
            let mut out = s.img.clone();
            for i in 0..p.i("count") {
                let k = if p.on("random_size") { 0.5 + r(i, 2, 61) * p.f("size") * 1.5 } else { p.f("size") };
                let (sn, cs) = if p.on("random_angle") { (r(i, 3, 61) * TAU).sin_cos() } else { (0.0, 1.0) };
                let (cx, cy) = (s.w * (0.1 + 0.75 * r(i, 0, 61)), s.h * (0.1 + 0.7 * r(i, 1, 61)));
                let reach = 20.0 * k;
                stamp(&mut out, (cx - reach, cy - reach, cx + reach, cy + reach), |x, y| {
                    let (dx, dy) = ((x - cx) / k, (y - cy) / k);
                    let q = (dx * cs + dy * sn, dy * cs - dx * sn);
                    let (mut d, mut inside) = (f32::MAX, false);
                    for (j, a) in SHAPE.iter().enumerate() {
                        let b = SHAPE[(j + 1) % SHAPE.len()];
                        d = d.min(to_segment(q, *a, b));
                        if (a.1 > q.1) != (b.1 > q.1) && q.0 < (b.0 - a.0) * (q.1 - a.1) / (b.1 - a.1) + a.0 {
                            inside = !inside;
                        }
                    }
                    let d = d * k;
                    if inside && d > 0.7 * k { (fill, 1.0) } else { (border, (0.7 * k + 0.5 - d).clamp(0.0, 1.0)) }
                });
            }
            out
        }
        "fake_hair" => {
            let (len, w, curl) = (p.f("length"), p.f("thickness") / 2.0, p.pc("curliness"));
            let (col, a) = p.rgba("color");
            let mut out = s.img.clone();
            for i in 0..p.i("count") {
                let mut at = (s.w * (0.2 + 0.6 * r(i, 0, 71)), s.h * (0.2 + 0.6 * r(i, 1, 71)));
                let mut dir = r(i, 2, 71) * TAU;
                let bend = (r(i, 3, 71) - 0.5) * 0.03;
                let mut points = vec![at];
                let steps = (len / 5.0) as i32;
                for k in 0..steps {
                    dir += bend + (noise(k as f32 * 0.12, i as f32, 72) - 0.5) * 0.9 * curl;
                    at = (at.0 + dir.cos() * 5.0, at.1 + dir.sin() * 5.0);
                    points.push(at);
                }
                // In one go, so that joints don't get darker.
                let edge = |f: fn(f32, f32) -> f32, g: fn(&(f32, f32)) -> f32| points.iter().map(g).reduce(f).unwrap_or(0.0);
                let m = w + 1.0;
                let area = (edge(f32::min, |q| q.0) - m, edge(f32::min, |q| q.1) - m, edge(f32::max, |q| q.0) + m, edge(f32::max, |q| q.1) + m);
                stamp(&mut out, area, |x, y| {
                    let mut ink = 0.0f32;
                    for (k, q) in points.windows(2).enumerate() {
                        if (q[0].0 - x).abs() < 8.0 + w && (q[0].1 - y).abs() < 8.0 + w {
                            let taper = w * (1.0 - (k as f32 / steps as f32).powi(3) * 0.7);
                            ink = ink.max((taper + 0.5 - to_segment((x, y), q[0], q[1])).clamp(0.0, 1.0));
                        }
                    }
                    (col, ink * a)
                });
            }
            out
        }
        "anime_speed_lines" => {
            let (dens, k, focus) = (p.pc("density"), p.pc("strength"), p.pc("focus_radius"));
            let (cx, cy) = s.center(p);
            s.shade(|x, y, c| {
                let (dx, dy) = (x - cx, y - cy);
                let a = (dy.atan2(dx) / TAU + 0.5) * 260.0;
                let ray = a.floor() as i32 % 260;
                let near = focus * small * 0.8 * (1.0 + 0.7 * hash(ray, 1, 1));
                let d = dx.hypot(dy);
                if hash(ray, 0, 1) > dens || d < near {
                    return c;
                }
                let w = step(near, near + big * 0.35, d) * (0.3 + 0.7 * hash(ray, 2, 1));
                let off = (a.fract() - 0.5).abs() * 2.0;
                let col = if hash(ray, 3, 1) < 0.65 { BLACK } else { WHITE };
                mix(c, col, (1.0 - step(w - 0.25, w + 0.05, off)) * k)
            })
        }
        "blood_splash" | "ink_splatter" => splatter(s, id == "blood_splash", p),
        "clouds" => {
            let (cov, size, bias, soft, sun) = (p.pc("coverage"), 30.0 + p.pc("scale") * big * 0.45, p.pc("height_bias"), p.pc("softness"), p.pc("sunlight"));
            s.shade(|x, y, c| {
                let n = |x: f32, y: f32| cloud(x / size, y / size * 1.7, 6, 81);
                let v = n(x, y) - (y / s.h) * bias * 0.45;
                let t = 0.62 - cov * 0.55;
                let a = step(t, t + 0.06 + soft * 0.25, v);
                // Lit from the top left.
                let light = 0.86 + (n(x - size * 0.06, y - size * 0.06) - n(x, y)) * -2.2 + sun * 0.12;
                mix(c, mix([0.72, 0.77, 0.86], [1.0, 0.98 + sun * 0.02, 0.97 - sun * 0.1], light.clamp(0.0, 1.0)), a * 0.95)
            })
        }
        "smoke" => {
            let (d, size, drift, soft, con) = (p.pc("density"), 24.0 + p.pc("scale") * big * 0.4, p.pc("drift"), p.pc("softness"), p.pc("contrast"));
            s.shade(|x, y, c| {
                let (u, v) = ((x + y * drift) / size, y / size);
                let bent = cloud(u + 3.0 * cloud(u * 0.7, v * 0.7, 3, 91), v + 2.0 * cloud(u * 0.6 + 7.0, v * 0.6, 3, 92), 5, 93);
                let w = 0.08 + soft * 0.3;
                let a = step(0.5 - w, 0.5 + w, bent) * d * 1.3;
                mix(c, gray(0.62 + (bent - 0.5) * con * 1.6), a)
            })
        }
        "snowfall" => {
            let (k, n, wind, fog, fh) = (p.pc("amount"), p.f("flake_size"), p.pc("wind"), p.pc("fog"), p.pc("fog_height"));
            s.shade(|x, y, c| {
                let h = step(1.0 - fh, 1.05, y / s.h + (cloud(x / 90.0, y / 40.0, 3, 3) - 0.5) * 0.25);
                let mut c = mix(c, [0.86, 0.89, 0.94], (h * fog * 0.9).min(1.0));
                // Three layers: the nearer, the larger.
                for l in 0..3 {
                    let q = (0.4 + 0.4 * l as f32) * n;
                    let gap = q * 5.0 + 7.0;
                    let (u, v) = (x - y * wind * 0.6, y + l as f32 * 31.0);
                    let (cx, cy, d, _) = nearest(u, v, gap, 1.0, 100 + l * 2);
                    if hash(cx as i32, cy as i32, l) < k * 0.8 {
                        c = mix(c, WHITE, (1.0 - step(q * 0.25, q * 0.6 + 0.6, d)) * 0.9);
                    }
                }
                c
            })
        }
        "rainy_window" => {
            let (dist, st, mist, drops) = (p.f("distortion"), p.pc("streaks"), p.pc("mist"), p.pc("droplets"));
            let soft = s.blurred(12.0 * mist + 1.0);
            let soft = Src::new(&soft);
            s.shade(|x, y, _| {
                let col = ((x + 5.0 * noise(y * 0.03, 0.0, 4)) / 11.0).floor() as i32;
                let run = hash(col, 0, 5) < st * 0.7 && noise(y * 0.015 + hash(col, 1, 5) * 50.0, 0.0, 6) > 0.45;
                let off = ((x + 5.0 * noise(y * 0.03, 0.0, 4)) / 11.0).fract() - 0.5;
                if run && off.abs() < 0.25 {
                    let c = s.at(x + off * dist * 8.0, y + dist);
                    return plus(c, WHITE, 0.1 - off.abs() * 0.3);
                }
                let (cx, cy, d, _) = nearest(x, y, 17.0, 1.0, 8);
                let q = 2.0 + 4.5 * hash(cx as i32, cy as i32, 9);
                if hash(cx as i32, cy as i32, 10) < drops && d < q {
                    // Upside down, as in a real drop.
                    let c = s.at(cx - (x - cx) * dist * 1.5, cy - (y - cy) * dist * 1.5);
                    return plus(c, WHITE, (cy - y) / q * 0.22 - step(q * 0.7, q, d) * 0.12);
                }
                mix(soft.near(x, y), [0.8, 0.84, 0.88], mist * 0.45)
            })
        }
        "nebula" => {
            let (k, size, hue, dens, big_star, tw, v) =
                (p.pc("intensity"), 40.0 + p.pc("scale") * big * 0.5, p.f("hue_shift"), p.pc("star_density"), p.pc("star_size"), p.pc("twinkle"), p.pc("vignette"));
            s.shade(|x, y, c| {
                let (u, w) = (x / size, y / size);
                let a = cloud(u + 1.5 * cloud(u, w, 3, 111), w, 5, 112);
                let b = cloud(u * 1.3 + 9.0, w * 1.3, 5, 113);
                let gas = plus(times(hsv(280.0 + hue, 0.8, 1.0), step(0.42, 0.85, a)), hsv(205.0 + hue, 0.85, 1.0), step(0.48, 0.85, b) * 0.8);
                let c = screen(times(c, 1.0 - k * 0.55), times(gas, k * 1.1));
                let c = times(c, 1.0 - v * step(0.4, 1.05, s.out(x, y)));
                stars(c, x, y, dens, 0.6 + big_star * 1.4, tw)
            })
        }
        "plasma_arcs" => {
            let (k, dens, glow, tur, th) = (p.pc("energy"), p.pc("density"), p.pc("glow"), p.pc("turbulence"), p.pc("thickness"));
            let n = 1 + (dens * 8.0) as i32;
            s.shade(|x, y, c| {
                let (mut hot, mut halo) = (0.0f32, 0.0);
                for i in 0..n {
                    let a = r(i, 0, 121) * PI;
                    let (sn, cs) = a.sin_cos();
                    let (dx, dy) = (x - s.w * (0.2 + 0.6 * r(i, 1, 121)), y - s.h * (0.2 + 0.6 * r(i, 2, 121)));
                    let (u, v) = (dx * cs + dy * sn, dy * cs - dx * sn);
                    let q = small * 0.25;
                    let path = (cloud(u / q, i as f32 * 7.0, 5, 122) - 0.5) * q * 3.0 * tur;
                    let d = (v - path).abs();
                    let w = 0.6 + th * 4.0;
                    hot = hot.max(1.0 - step(w * 0.4, w, d));
                    halo += (-d / (4.0 + glow * 22.0)).exp();
                }
                screen(screen(c, times([0.3, 0.45, 1.0], (halo * glow * k).min(1.0))), times([0.85, 0.92, 1.0], hot * (0.3 + k * 0.7)))
            })
        }
        "holographic_foil" | "oil_slick" => {
            let foil = id == "holographic_foil";
            let (k, size, shift, shine) =
                (p.pc("intensity"), if foil { p.f("scale") } else { 40.0 + p.f("scale") * 2.0 }, p.f("phase"), p.pc("shine"));
            let (grain, dark) = if foil { (p.pc("grain"), 0.0) } else { (0.0, p.pc("darkness")) };
            s.shade(|x, y, c| {
                let bent = cloud(x / size, y / size, if foil { 2 } else { 5 }, 131);
                let v = if foil { (x + y * 0.6) / size + bent * 1.5 + lum(c) * 0.4 } else { bent * 4.5 + lum(c) * 0.5 };
                let col = hsv(v * 360.0 + shift, if foil { 0.55 } else { 0.75 }, 1.0);
                let gloss = (v * TAU * 1.5).sin().max(0.0).powi(8) * shine * 0.55;
                let base = times(c, 1.0 - dark * 0.7);
                let g = (hash(x as i32, y as i32, 3) - 0.5) * grain * 0.25;
                let tinted = if foil { mix(screen(base, times(col, 0.55)), col, 0.2) } else { screen(base, times(col, 0.6 * (0.4 + lum(c)))) };
                plus(mix(base, tinted, k), WHITE, gloss + g)
            })
        }
        "rust" => {
            let (cor, pit, st, dirt, wear) = (p.pc("corrosion"), p.pc("pitting"), p.pc("streaks"), p.pc("dirt"), p.pc("edge_wear"));
            s.shade(|x, y, c| {
                let n = cloud(x / 45.0, y / 45.0, 6, 141);
                let edge = 1.0 - (x.min(y).min(s.w - 1.0 - x).min(s.h - 1.0 - y) / (small * 0.18)).min(1.0);
                let v = n + edge * wear * 0.3 + (noise(x / 6.0, y / 130.0, 142) - 0.5) * st * 0.4;
                let a = step(0.8 - cor * 0.5, 0.9 - cor * 0.42, v);
                let col = ramp(&[[0.24, 0.1, 0.04], [0.55, 0.25, 0.08], [0.78, 0.42, 0.16]], cloud(x / 7.0, y / 7.0, 4, 143) * 1.3 - 0.15);
                let hole = step(0.70, 0.78, noise(x / 2.5, y / 2.5, 144)) * pit * a;
                let c = mix(c, [0.3, 0.24, 0.17], step(0.45, 0.75, cloud(x / 80.0, y / 80.0, 4, 145)) * dirt * 0.8);
                times(mix(c, col, a * 0.92), 1.0 - hole * 0.75)
            })
        }
        "etched_glass" | "frosted_glass_ice" | "frosted_glass" => {
            let kind = id;
            let (d, soft_k) = match kind {
                "frosted_glass" => (p.f("radius"), 0.0),
                "etched_glass" => (1.0 + p.pc("refraction") * 14.0, p.pc("frost")),
                _ => (p.f("distortion"), p.pc("blur")),
            };
            let soft = s.blurred(soft_k * 16.0);
            let soft = Src::new(&soft);
            let (a, b, f) = match kind {
                "etched_glass" => (p.pc("engrave"), p.pc("shine"), p.pc("fade")),
                "frosted_glass_ice" => (p.pc("ice_strength"), 0.0, p.pc("tint")),
                _ => (0.0, 0.0, 0.0),
            };
            s.shade(|x, y, _| {
                let (xi, yi) = (x as i32, y as i32);
                let (dx, dy) = ((hash(xi, yi, 1) - 0.5) * 2.0 * d, (hash(xi, yi, 2) - 0.5) * 2.0 * d);
                let c = soft.near(x + dx, y + dy);
                match kind {
                    "etched_glass" => {
                        let e = step(0.15, 0.9, s.edge(x, y));
                        let c = mix(c, [0.86, 0.91, 0.93], f * 0.8);
                        let c = times(c, 1.0 - e * a * 0.55);
                        plus(c, WHITE, step(0.15, 0.9, s.edge(x + 1.5, y + 1.5)) * b * 0.6)
                    }
                    "frosted_glass_ice" => {
                        let c = mix(c, [0.72, 0.87, 1.0], f * 0.6);
                        // Ice creeps in from the edges.
                        let edge = 1.0 - (x.min(y).min(s.w - 1.0 - x).min(s.h - 1.0 - y) / (small * 0.22)).min(1.0);
                        let v = edge + (cloud(x / 16.0, y / 16.0, 5, 6) - 0.5) * 1.3;
                        mix(c, plus([0.86, 0.94, 1.0], WHITE, (noise(x / 2.0, y / 2.0, 7) - 0.5) * 0.25), step(0.35, 0.85, v) * a)
                    }
                    _ => c,
                }
            })
        }
        "remove_background" => cut_out(s, p),
        _ => return None,
    })
}

/// Stars over a color.
pub(super) fn stars(c: C, x: f32, y: f32, density: f32, size: f32, twinkle: f32) -> C {
    let mut c = c;
    for l in 0..2 {
        let gap = 13.0 + l as f32 * 22.0;
        let (cx, cy, d, _) = nearest(x, y, gap, 1.0, 150 + l * 2);
        let h = hash(cx as i32, cy as i32, l + 5);
        if h < density * 0.8 {
            let q = size * (0.5 + l as f32 * 0.8) * (0.6 + hash(cx as i32, cy as i32, 9));
            let cross = twinkle * l as f32 * (1.0 - ((x - cx).abs().min((y - cy).abs()) / 0.8)).max(0.0) * (1.0 - d / (q * 7.0)).max(0.0);
            let light = (1.0 - step(q * 0.4, q * 1.2 + 0.4, d)).max(cross) * (1.0 - twinkle * 0.6 * hash(cx as i32, cy as i32, 11));
            c = screen(c, times(mix([0.75, 0.85, 1.0], [1.0, 0.92, 0.8], h * 2.0), light));
        }
    }
    c
}

/// Blots with drops around them that run down.
fn splatter(s: &Src, blood: bool, p: &P) -> RgbaImage {
    let small = s.w.min(s.h);
    let (k, len, spread) = (p.pc("amount"), p.pc("drip_length"), p.pc("spread"));
    let mut blots: Vec<(f32, f32, f32, f32)> = Vec::new();
    for i in 0..(k * 14.0).ceil() as i32 {
        let (cx, cy) = (r(i, 0, 161) * s.w, r(i, 1, 161).powf(1.5) * s.h * 0.8);
        let size = small * (0.02 + 0.07 * r(i, 2, 161)) * (0.5 + k);
        blots.push((cx, cy, size, size * len * (3.0 + 9.0 * r(i, 3, 161))));
        for j in 0..(5.0 + spread * 14.0) as i32 {
            let a = r(i * 97 + j, 4, 161) * TAU;
            let d = size * (1.1 + r(i * 97 + j, 5, 161).powi(2) * (1.0 + spread * 5.0));
            blots.push((cx + a.cos() * d, cy + a.sin() * d, size * (0.05 + 0.22 * r(i * 97 + j, 6, 161)), 0.0));
        }
    }
    // The wet surface as a height, to give it a rim and light.
    let mut wet = RgbaImage::from_pixel(s.img.width(), s.img.height(), Px([0, 0, 0, 255]));
    for (cx, cy, q, drip) in blots {
        stamp(&mut wet, (cx - q * 1.5, cy - q * 1.5, cx + q * 1.5 + 1.0, cy + drip + q * 1.5), |x, y| {
            let bumpy = q * (0.75 + 0.5 * cloud(x / (q + 2.0) * 1.3, y / (q + 2.0) * 1.3, 3, 162));
            let blot = bumpy - (x - cx).hypot(y - cy);
            let run = if y > cy && y < cy + drip { q * 0.22 * (1.0 - 0.4 * (y - cy) / drip) - (x - cx).abs() } else { -1.0 };
            let end = q * 0.3 - (x - cx).hypot(y - cy - drip);
            (WHITE, (blot.max(run).max(if drip > 0.0 { end } else { -1.0 }) + 0.5).clamp(0.0, 1.0))
        });
    }
    let thick = blur(&wet, 5.0);
    let (wet, thick) = (Src::new(&wet), Src::new(&thick));
    let (dark, shine, fade) = if blood { (p.pc("darkness"), p.pc("shine"), 0.0) } else { (1.0, 0.15, p.pc("paper_fade")) };
    let ink = if blood { mix([0.75, 0.02, 0.03], [0.22, 0.0, 0.01], dark) } else { [0.03, 0.03, 0.06] };
    s.shade(|x, y, c| {
        let c = mix(c, [0.95, 0.92, 0.85], fade * 0.8);
        let h = |dx: f32, dy: f32| thick.near(x + dx, y + dy)[0];
        let light = ((h(1.0, 1.0) - h(-1.0, -1.0)) * 4.0).clamp(0.0, 1.0);
        mix(c, plus(times(ink, 1.15 - 0.35 * h(0.0, 0.0)), WHITE, light * shine), wet.near(x, y)[0] * if blood { 0.95 } else { 0.98 })
    })
}

/// Make the plain ground around a subject see-through: what is like the colors at the
/// picture's edges and connected with them.
fn cut_out(s: &Src, p: &P) -> RgbaImage {
    let (w, h) = (s.img.width() as usize, s.img.height() as usize);
    let (sens, keep) = (0.02 + p.pc("sensitivity") * 0.3, p.pc("center_protection"));
    let mut ground = vec![false; w * h];
    let mut todo: Vec<(usize, C)> = Vec::new();
    let color = |i: usize| -> C { s.near((i % w) as f32, (i / w) as f32) };
    let far = |a: C, b: C| ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt() / 1.732;
    // The usual color of the edge: subjects that touch it don't start a fill.
    let edge: Vec<usize> = (0..w).flat_map(|x| [x, (h - 1) * w + x]).chain((0..h).flat_map(|y| [y * w, y * w + w - 1])).collect();
    let mut bins: BTreeMap<[u8; 3], (u32, C)> = BTreeMap::new();
    for i in &edge {
        let c = color(*i);
        let b = bins.entry(c.map(|v| (v * 8.0) as u8)).or_insert((0, BLACK));
        *b = (b.0 + 1, plus(b.1, c, 1.0));
    }
    let common: Vec<C> = bins.values().filter(|b| b.0 as usize * 12 >= edge.len()).map(|b| times(b.1, 1.0 / b.0 as f32)).collect();
    for i in edge {
        let c = color(i);
        if !ground[i] && common.iter().any(|g| far(*g, c) < sens) {
            ground[i] = true;
            todo.push((i, c));
        }
    }
    while let Some((i, start)) = todo.pop() {
        let (x, y) = (i % w, i / w);
        let here = color(i);
        let mut go = |j: usize| {
            if ground[j] {
                return;
            }
            let c = color(j);
            let (dx, dy) = ((j % w) as f32 / s.w - 0.5, (j / w) as f32 / s.h - 0.5);
            let strict = 1.0 - keep * 0.8 * (1.0 - step(0.1, 0.5, dx.hypot(dy)));
            // Like where the fill began, and no step from the pixel before.
            if far(start, c) < sens * strict * 1.5 && far(here, c) < sens * strict * 0.6 {
                ground[j] = true;
                todo.push((j, start));
            }
        };
        if x > 0 { go(i - 1) }
        if x + 1 < w { go(i + 1) }
        if y > 0 { go(i - w) }
        if y + 1 < h { go(i + w) }
    }
    let mask = RgbaImage::from_fn(w as u32, h as u32, |x, y| if ground[y as usize * w + x as usize] { Px([0, 0, 0, 255]) } else { Px([255; 4]) });
    let mask = blur(&mask, p.f("feather") / 2.0);
    let mask = Src::new(&mask);
    paint(w as u32, h as u32, |x, y| {
        let c = s.px(x as i32, y as i32);
        let m = mask.near(x, y)[0];
        [c[0], c[1], c[2], if ground[y as usize * w + x as usize] { c[3] * (m * 2.0 - 1.0).max(0.0) } else { c[3] * (m * 2.0).min(1.0) }]
    })
}
