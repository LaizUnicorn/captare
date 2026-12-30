//! Light, lenses, old photographs, drawings and prints.

use super::*;

/// Dark towards the corners.
fn vignette(s: &Src, x: f32, y: f32, k: f32) -> f32 {
    1.0 - k * step(0.35, 1.05, s.out(x, y))
}

fn speck(x: f32, y: f32, seed: i32) -> f32 {
    hash(x as i32, y as i32, seed) - 0.5
}

/// Thin scratches from top to bottom, 0 to 1.
fn scratches(x: f32, y: f32, amount: f32, seed: i32) -> f32 {
    let bent = x + (noise(y * 0.01, 3.0, seed) - 0.5) * 14.0;
    let col = bent.floor() as i32;
    let here = hash(col, 0, seed) < amount * 0.03;
    if here && noise(y * 0.02, col as f32, seed + 1) > 0.45 { 0.4 + 0.6 * hash(col, 1, seed) } else { 0.0 }
}

pub(super) fn apply(s: &Src, id: &str, p: &P) -> Option<RgbaImage> {
    Some(match id {
        // ---- light
        "bloom" | "halation" => {
            let halation = id == "halation";
            let (knee, k) = if halation { (0.12, p.pc("strength")) } else { (p.pc("soft_knee") * 0.4, p.pc("intensity")) };
            let lights = blur(&s.lights(p.pc("threshold"), knee), p.f("radius") * 2.0);
            let lights = Src::new(&lights);
            let tint = if halation { mix(WHITE, [1.0, 0.35, 0.12], p.pc("warmth")) } else { WHITE };
            s.shade(|x, y, c| {
                let l = lights.near(x, y);
                screen(c, std::array::from_fn(|i| l[i] * tint[i] * k * 1.4))
            })
        }
        "dream_glow" => {
            let (soft, k) = (s.blurred(p.f("radius") * 2.0), p.pc("opacity"));
            let soft = Src::new(&soft);
            s.shade(|x, y, c| mix(c, screen(c, soft.near(x, y)), k))
        }
        "soft_diffusion" => {
            let (soft, k, b, f, w) = (s.blurred(p.f("radius") * 2.0), p.pc("amount"), p.pc("highlight_bloom"), p.pc("fade"), p.pc("warmth"));
            let soft = Src::new(&soft);
            s.shade(|x, y, c| {
                let g = soft.near(x, y);
                let t = mix(c, g, 0.5);
                let t = plus(t, g, b * 0.4 * step(0.5, 1.0, lum(g)));
                let t = mix(contrast(t, 1.0 - f * 0.4), plus(t, [0.1, 0.03, -0.08], 1.0), w);
                mix(c, t, k)
            })
        }
        "anamorphic_lens_flare" => {
            let (k, warm) = (p.pc("intensity"), p.pc("warmth"));
            let lights = s.lights(p.pc("threshold"), 0.05);
            let reach = (s.w * (0.05 + 0.5 * p.pc("length"))) as i32;
            // A running average along each row, twice, for a long soft streak.
            let streak = rows_blurred(&rows_blurred(&lights, reach), reach / 2 + 1);
            let streak = Src::new(&streak);
            let tint = mix([0.35, 0.6, 1.0], [1.0, 0.65, 0.3], warm);
            s.shade(|x, y, c| {
                let l = lum(streak.near(x, y)) * 2.5 + lum(streak.near(x, y - 1.0)) + lum(streak.near(x, y + 1.0));
                screen(c, times(tint, (l * k).min(1.0)))
            })
        }
        "star_filter" => {
            let lights = s.lights(p.pc("threshold"), 0.04);
            let lights = Src::new(&lights);
            let (n, k, a, warm) = (p.f("length"), p.pc("strength"), p.f("angle").to_radians(), p.pc("warmth"));
            let tint = mix([0.85, 0.92, 1.0], [1.0, 0.85, 0.6], warm);
            let dirs: Vec<(f32, f32)> = (0..8).map(|i| (a + i as f32 * PI / 4.0 + 0.2).sin_cos()).collect();
            s.shade(|x, y, c| {
                let mut sum = 0.0;
                for (i, (dy, dx)) in dirs.iter().enumerate() {
                    let reach = if i % 2 == 0 { n } else { n * 0.6 };
                    let mut d = 1.0;
                    while d < reach {
                        let (u, v) = (x + dx * d, y + dy * d);
                        if u >= 0.0 && v >= 0.0 && u < s.w && v < s.h {
                            sum += lum(lights.near(u, v)) * (1.0 - d / reach).powi(2) * 3.0 / reach;
                        }
                        d += 1.0;
                    }
                }
                screen(c, times(tint, (sum * k).min(1.0)))
            })
        }
        "glare" => {
            let (cx, cy) = s.center(p);
            let size = s.w.min(s.h);
            let (r, k, n, len) = (p.pc("radius") * size, p.pc("intensity"), p.f("rays"), p.pc("ray_length") * size);
            let col = p.color("color");
            s.shade(|x, y, c| {
                let (dx, dy) = (x - cx, y - cy);
                let d = dx.hypot(dy);
                let core = (1.0 - d / r).clamp(0.0, 1.0).powi(2);
                let ray = if n > 0.0 { ((dy.atan2(dx) * n / 2.0).cos().abs().powi(40)) * (1.0 - d / (r + len)).clamp(0.0, 1.0) * 0.7 } else { 0.0 };
                screen(c, times(col, ((core + ray) * k).min(1.0)))
            })
        }
        "light_leak" => {
            let (k, col) = (p.pc("intensity"), p.color("color"));
            let at = p.text("position");
            let (cx, cy) = (if at.ends_with("right") { s.w } else { 0.0 }, if at.starts_with("bottom") { s.h } else { 0.0 });
            let r = s.w.max(s.h) * 0.75;
            s.shade(|x, y, c| {
                let d = (x - cx).hypot((y - cy) * 0.8) / r + (noise(x / r * 3.0, y / r * 3.0, 5) - 0.5) * 0.3;
                let v = (1.0 - d).clamp(0.0, 1.0).powf(1.6);
                screen(c, mix(times(col, v * k * 1.5), times([1.0, 0.25, 0.15], v * k), 0.3))
            })
        }
        "lens_blur" => {
            let (r, t, b) = (p.i("radius"), p.pc("threshold"), p.pc("highlight_boost"));
            s.shade(|x, y, _| {
                let (mut sum, mut all) = (BLACK, 0.0);
                for dy in -r..=r {
                    for dx in -r..=r {
                        if dx * dx + dy * dy <= r * r + r / 2 {
                            let c = s.near(x + dx as f32, y + dy as f32);
                            // Lights grow into discs.
                            let k = 1.0 + b * 8.0 * step(t, 1.0, lum(c));
                            sum = plus(sum, c, k);
                            all += k;
                        }
                    }
                }
                times(sum, 1.0 / all)
            })
        }
        "chromatic_aberration" => {
            let (n, start, k) = (p.f("amount"), p.f("edge_start"), p.pc("strength"));
            let (cx, cy) = (s.w / 2.0, s.h / 2.0);
            s.shade(|x, y, c| {
                let (dx, dy) = ((x - cx) / cx.max(1.0), (y - cy) / cy.max(1.0));
                let m = n * step(start, 1.2, dx.hypot(dy));
                mix(c, [s.at(x + dx * m, y + dy * m)[0], c[1], s.at(x - dx * m, y - dy * m)[2]], k)
            })
        }
        "anaglyph_3d" => {
            let (dx, dy, g) = (p.f("separation_x") / 2.0, p.f("separation_y") / 2.0, p.pc("ghost_reduction") * 0.7);
            let left: C = match p.text("mode").as_str() {
                "amber_blue" => [1.0, 0.75, 0.0],
                "green_magenta" => [0.0, 1.0, 0.0],
                _ => [1.0, 0.0, 0.0],
            };
            s.shade(|x, y, _| {
                let soft = |c: C| mix(c, gray(lum(c)), g);
                let (a, b) = (soft(s.at(x - dx, y - dy)), soft(s.at(x + dx, y + dy)));
                std::array::from_fn(|i| a[i] * left[i] + b[i] * (1.0 - left[i]))
            })
        }
        "miniature" | "tilt_shift" => {
            let mini = id == "miniature";
            let soft = s.blurred(p.f("blur_radius") * 2.0);
            let soft = Src::new(&soft);
            let sat = 1.0 + p.pc("saturation") * 1.5;
            let half = p.pc("focus_size") / 2.0;
            let (cx, cy) = if mini { (0.5, p.pc("focus_position")) } else { (p.pc("center_x"), p.pc("center_y")) };
            let (fall, radial) = if mini { (0.25, false) } else { (p.pc("falloff"), p.is("mode", "radial")) };
            s.shade(|x, y, c| {
                let (dx, dy) = ((x + 0.5) / s.w - cx, (y + 0.5) / s.h - cy);
                let d = if radial { dx.hypot(dy) } else { dy.abs() };
                saturate(mix(c, soft.near(x, y), step(half, half + fall, d)), sat)
            })
        }
        "double_exposure" => {
            let soft = s.blurred(p.f("blur") * 2.0);
            let soft = Src::new(&soft);
            let (k, dx, dy, con) = (p.pc("blend"), p.f("offset_x"), p.f("offset_y"), p.pc("contrast"));
            s.shade(|x, y, c| contrast(mix(c, screen(times(c, 0.8), times(soft.at(s.w - 1.0 - x - dx, y - dy), 0.7)), k), con))
        }
        "ghost_trail" => {
            let (n, dx, dy, f) = (p.i("copies"), p.f("offset_x"), p.f("offset_y"), p.pc("fade"));
            s.shade(|x, y, c| {
                let (mut sum, mut all, mut k) = (c, 1.0, 1.0);
                for i in 1..=n {
                    k *= f;
                    sum = plus(sum, s.at(x - dx * i as f32, y - dy * i as f32), k);
                    all += k;
                }
                times(sum, 1.0 / all)
            })
        }
        "spin_blur" | "zoom_blur" => {
            let (cx, cy) = s.center(p);
            let n = p.i("samples");
            let spin = id == "spin_blur";
            let k = if spin { p.f("angle").to_radians() } else { p.pc("strength") };
            s.shade(|x, y, _| {
                let (dx, dy) = (x - cx, y - cy);
                let mut sum = BLACK;
                for i in 0..n {
                    let t = i as f32 / (n - 1).max(1) as f32;
                    let (sx, sy) = if spin {
                        let (sn, cs) = ((t - 0.5) * k).sin_cos();
                        (dx * cs - dy * sn, dx * sn + dy * cs)
                    } else {
                        (dx * (1.0 - t * k), dy * (1.0 - t * k))
                    };
                    sum = plus(sum, s.at(cx + sx, cy + sy), 1.0);
                }
                times(sum, 1.0 / n as f32)
            })
        }
        "surface_blur" => {
            let (r, t) = (p.i("radius"), p.f("threshold") / 255.0);
            s.shade(|x, y, c| {
                let (mut sum, mut all) = (BLACK, 0.0);
                for dy in -r..=r {
                    for dx in -r..=r {
                        let o = s.near(x + dx as f32, y + dy as f32);
                        let d = (o[0] - c[0]).abs().max((o[1] - c[1]).abs()).max((o[2] - c[2]).abs());
                        let k = (1.0 - d / (t * 2.5)).max(0.0);
                        sum = plus(sum, o, k);
                        all += k;
                    }
                }
                times(sum, 1.0 / all.max(1e-6))
            })
        }
        "wind_streaks" => {
            let (n, t, k) = (p.i("length"), p.f("threshold") / 255.0, p.pc("opacity"));
            let dir = if p.is("direction", "left") { 1.0 } else { -1.0 };
            s.shade(|x, y, c| {
                let mut best = c;
                for i in 1..=n {
                    let o = s.near(x + dir * i as f32, y);
                    if lum(o) >= t {
                        let f = k * (1.0 - i as f32 / (n + 1) as f32) * (0.5 + hash(0, y as i32, 4));
                        best = std::array::from_fn(|j| best[j].max(c[j] + (o[j] - c[j]) * f.min(1.0)));
                    }
                }
                best
            })
        }
        // ---- old photographs and screens
        "crt" | "hologram_scan" | "night_vision" | "vhs_tape" => screens(s, id, p),
        "cyanotype" => {
            let (con, tex, stain, grain, vig) = (p.pc("contrast"), p.pc("texture"), p.pc("stain"), p.pc("grain"), p.pc("vignette"));
            s.shade(|x, y, c| {
                let l = contrast(gray(lum(c)), con)[0];
                let l = l + speck(x, y, 1) * grain * 0.4 + (cloud(x / 3.0, y / 9.0, 2, 2) - 0.5) * tex * 0.3;
                let t = ramp(&[[0.02, 0.09, 0.24], [0.1, 0.36, 0.6], [0.93, 0.95, 0.92]], l);
                let spot = step(0.62, 0.75, cloud(x / 70.0, y / 70.0, 4, 11)) * stain;
                times(mix(t, [0.78, 0.74, 0.55], spot * 0.5), vignette(s, x, y, vig))
            })
        }
        "disposable_camera" => {
            let soft = s.blurred(p.f("softness"));
            let soft = Src::new(&soft);
            let (fl, grain, vig, warm) = (p.pc("flash"), p.pc("grain"), p.pc("vignette"), p.pc("warmth"));
            s.shade(|x, y, _| {
                let c = contrast(soft.near(x, y), 1.12);
                let c = plus(c, [0.14, 0.05, -0.1], warm);
                let c = screen(c, gray(fl * 0.45 * (1.0 - step(0.0, 0.8, s.out(x, y)))));
                times(plus(c, WHITE, speck(x, y, 8) * grain * 0.35), vignette(s, x, y, vig))
            })
        }
        "old_camera_flash" => {
            let (cx, cy) = s.center(p);
            let (fl, r, burn, warm, grain) = (p.pc("flash"), p.pc("radius") * s.w.max(s.h) * 0.7, p.pc("edge_burn"), p.pc("warmth"), p.pc("grain"));
            s.shade(|x, y, c| {
                let d = (x - cx).hypot(y - cy) / r;
                let c = mix(c, plus(saturate(c, 0.6), [0.12, 0.04, -0.1], 1.0), warm);
                let c = screen(c, times([1.0, 0.95, 0.82], fl * (1.0 - d).clamp(0.0, 1.0).powf(1.3)));
                let e = step(0.5, 1.1, s.out(x, y) + (cloud(x / 60.0, y / 60.0, 3, 6) - 0.5) * 0.35) * burn;
                plus(mix(c, [0.1, 0.04, 0.0], e), WHITE, speck(x, y, 2) * grain * 0.35)
            })
        }
        "vintage_print" => {
            let (sep, fade, grain, scr, dust) = (p.pc("sepia"), p.pc("fade"), p.pc("grain"), p.pc("scratches"), p.pc("dust"));
            s.shade(|x, y, c| {
                let c = mix(c, ramp(&[[0.12, 0.07, 0.03], [0.62, 0.47, 0.3], [1.0, 0.93, 0.78]], lum(c)), sep);
                let c = mix(c, plus([0.24, 0.2, 0.15], c, 0.72), fade);
                let c = plus(c, WHITE, speck(x, y, 5) * grain * 0.4);
                let c = mix(c, [0.96, 0.92, 0.84], scratches(x, y, scr, 21) * 0.8);
                let (_, _, d, _) = nearest(x, y, 34.0, 1.0, 13);
                let on = hash((x / 34.0) as i32, (y / 34.0) as i32, 14) < dust;
                mix(c, [0.15, 0.11, 0.07], if on { 1.0 - step(0.6, 1.8, d) } else { 0.0 })
            })
        }
        "wet_plate" => {
            let (con, stain, scr, silver, vig) = (p.pc("contrast"), p.pc("stain"), p.pc("scratches"), p.pc("silvering"), p.pc("vignette"));
            s.shade(|x, y, c| {
                // The plates hardly see red.
                let l = contrast(gray(c[0] * 0.12 + c[1] * 0.45 + c[2] * 0.43), con)[0];
                let c = ramp(&[[0.04, 0.035, 0.03], [0.44, 0.4, 0.36], [0.93, 0.89, 0.82]], l);
                let edge = s.out(x, y);
                let c = mix(c, [0.62, 0.66, 0.7], silver * step(0.5, 1.0, edge) * step(0.35, 0.8, cloud(x / 26.0, y / 26.0, 4, 31)));
                let c = times(c, 1.0 - stain * 0.8 * step(0.55, 0.8, cloud(x / 50.0, y / 110.0, 4, 17)));
                times(mix(c, WHITE, scratches(x, y, scr, 41) * 0.6), vignette(s, x, y, vig))
            })
        }
        // ---- drawings and prints
        "blueprint_drawing" => {
            let (k, grid, tex, glow) = (p.pc("line_strength"), p.pc("grid_intensity"), p.pc("texture"), p.pc("glow"));
            let lines = s.shade(|x, y, _| gray(step(0.12, 0.7, s.edge(x, y))));
            let soft = blur(&lines, 8.0);
            let (lines, soft) = (Src::new(&lines), Src::new(&soft));
            s.shade(|x, y, c| {
                let paper = plus([0.05, 0.2, 0.45], WHITE, (cloud(x / 4.0, y / 4.0, 3, 3) - 0.5) * tex * 0.25 + lum(c) * 0.06);
                let g = if x as i32 % 100 == 0 || y as i32 % 100 == 0 { 0.6 } else if x as i32 % 20 == 0 || y as i32 % 20 == 0 { 0.3 } else { 0.0 };
                let v = lines.near(x, y)[0] * k + soft.near(x, y)[0] * glow * 0.8;
                mix(mix(paper, [0.7, 0.85, 1.0], g * grid), [0.92, 0.97, 1.0], v)
            })
        }
        "chalk_drawing" => {
            let (d, r) = (p.pc("detail"), p.pc("roughness"));
            let ((ink, _), board) = (p.rgba("chalk_color"), p.color("board_color"));
            s.shade(|x, y, c| {
                let e = step(0.5 - d * 0.45, 1.1 - d * 0.6, s.edge(x, y)) + lum(c) * 0.22 * d;
                let dust = 1.0 - r * (0.35 + 0.65 * noise(x * 0.9, y * 0.9, 2));
                plus(mix(board, ink, e * dust), WHITE, (cloud(x / 40.0, y / 14.0, 3, 5) - 0.5) * 0.08)
            })
        }
        "pencil_sketch" => {
            // Dividing by a blurred negative leaves only the lines.
            let neg = s.shade(|_, _, c| gray(1.0 - lum(c)));
            let soft = blur(&neg, p.f("blur_radius") * 2.0);
            let soft = Src::new(&soft);
            let (e, d, b) = (p.pc("edge_strength"), p.pc("darkness"), p.pc("paper_brightness"));
            s.shade(|x, y, c| {
                let v = (lum(c) / (1.0 - soft.near(x, y)[0]).max(0.02)).min(1.0);
                let v = v.powf(1.0 + d * 3.0) - (s.edge(x, y) * e * 0.5).min(0.8);
                gray((v + (noise(x * 0.8, y * 0.8, 1) - 0.5) * 0.06) * b)
            })
        }
        "neon_edges" => {
            let (k, t, col) = (p.f("edge_strength"), p.f("threshold") / 255.0, p.color("color"));
            let lines = s.shade(|x, y, _| gray((s.edge(x, y) * k * 0.5 - t).clamp(0.0, 1.0)));
            let soft = blur(&lines, p.f("glow_radius") * 2.0);
            let (lines, soft) = (Src::new(&lines), Src::new(&soft));
            let (glow, dim) = (p.pc("glow"), p.pc("dim"));
            s.shade(|x, y, c| {
                let (l, g) = (lines.near(x, y)[0], soft.near(x, y)[0]);
                let c = screen(times(c, 1.0 - dim), times(col, (g * glow * 1.6 + l).min(1.0)));
                mix(c, WHITE, l * 0.5)
            })
        }
        "sobel_edges" => {
            let (k, t) = (p.f("strength"), p.f("threshold") / 255.0);
            s.shade(|x, y, _| {
                let v = s.edge(x, y) * k;
                gray(if v < t { 0.0 } else { v })
            })
        }
        "x_ray" => {
            let (con, glow, e, sc, n) = (p.pc("contrast"), p.pc("glow"), p.pc("edge_strength"), p.pc("scanline_strength"), p.pc("noise"));
            let soft = s.blurred(10.0);
            let soft = Src::new(&soft);
            s.shade(|x, y, c| {
                let v = contrast(gray(1.0 - lum(c)), 1.0 + con * 0.8)[0] * 0.75;
                let v = v + s.edge(x, y) * e * 0.5 + (1.0 - lum(soft.near(x, y))) * glow * 0.3 + speck(x, y, 3) * n * 0.4;
                let v = if y as i32 % 3 == 0 { v * (1.0 - sc * 0.4) } else { v };
                ramp(&[[0.0, 0.02, 0.06], [0.2, 0.45, 0.65], [0.9, 0.98, 1.0]], v)
            })
        }
        "woodcut" | "paper_stencil" => {
            let wood = id == "woodcut";
            if wood {
                let (t, e, g) = (p.pc("threshold"), p.pc("edge_strength"), p.pc("grain"));
                let (ink, paper) = (p.color("ink_color"), p.color("paper_color"));
                s.shade(|x, y, c| {
                    let grain = (noise(x * 0.02, y * 0.45 + 6.0 * noise(x * 0.01, y * 0.02, 4), 6) - 0.5) * g * 0.6;
                    // Carved lines in the middle tones.
                    let cut = ((y + 4.0 * noise(x * 0.03, y * 0.03, 8)) * 1.1).sin() * 0.12;
                    let v = lum(c) + grain + cut - (s.edge(x, y) * e * 0.4).min(0.6);
                    mix(ink, paper, step(t - 0.03, t + 0.03, v))
                })
            } else {
                let (t, inv, dim, e) = (p.f("threshold") / 255.0, p.on("invert"), p.pc("dim"), p.pc("edge_strength"));
                let (col, a) = p.rgba("color");
                let mask = s.shade(|_, _, c| gray(((lum(c) < t) != inv) as i32 as f32));
                let mask = blur(&mask, p.f("feather") / 4.0);
                let mask = Src::new(&mask);
                s.shade(|x, y, c| {
                    let m = mask.near(x, y)[0];
                    let c = mix(times(c, 1.0 - dim * 0.6 * (1.0 - m)), col, m * a);
                    // A light rim where the paper is cut.
                    plus(c, WHITE, e * 1.4 * (m * (1.0 - m)))
                })
            }
        }
        "contour_lines" => {
            let (n, w, k, back, inv, col) = (p.f("levels"), p.f("line_width"), p.pc("line_strength"), p.pc("background_strength"), p.on("invert"), p.color("line_color"));
            let soft = s.blurred(3.0);
            let soft = Src::new(&soft);
            let level = |x: f32, y: f32| (lum(soft.near(x, y)) * n).floor();
            s.shade(|x, y, c| {
                let here = level(x, y);
                let r = (w / 2.0).max(0.6);
                let mut on = 0.0f32;
                let reach = r.ceil() as i32;
                for dy in -reach..=reach {
                    for dx in -reach..=reach {
                        let d = (dx as f32).hypot(dy as f32);
                        if d <= r + 0.5 && level(x + dx as f32, y + dy as f32) != here {
                            on = on.max((r + 0.5 - d).min(1.0));
                        }
                    }
                }
                let ground = mix(WHITE, c, back);
                let (a, b) = if inv { (col, ground) } else { (ground, col) };
                mix(a, b, if inv { 1.0 - (1.0 - on) * k } else { on * k })
            })
        }
        "cartoon_sticker_cutout" => {
            let (n, t, ink) = (p.f("color_levels") - 1.0, p.f("edge_threshold") / 60.0, p.pc("ink_strength"));
            let b = p.f("border_size") * 2.0;
            let soft = s.blurred(2.0);
            let soft = Src::new(&soft);
            s.shade(|x, y, _| {
                let c = saturate(soft.near(x, y), 1.3).map(|v| (v.clamp(0.0, 1.0) * n).round() / n);
                let c = mix(c, [0.05, 0.05, 0.08], step(t, t * 1.5, soft.edge(x, y)) * ink);
                let edge = x.min(y).min(s.w - 1.0 - x).min(s.h - 1.0 - y);
                if edge < b { WHITE } else { c }
            })
        }
        "oil_paint" => {
            let (r, n) = (p.i("radius"), p.i("levels") as usize);
            s.shade(|x, y, _| {
                let mut bins = [(0u32, BLACK); 65];
                for dy in -r..=r {
                    for dx in -r..=r {
                        let c = s.near(x + dx as f32, y + dy as f32);
                        let b = &mut bins[(lum(c) * n as f32) as usize];
                        *b = (b.0 + 1, plus(b.1, c, 1.0));
                    }
                }
                let (k, sum) = bins.iter().max_by_key(|b| b.0).copied().unwrap_or((1, BLACK));
                times(sum, 1.0 / k.max(1) as f32)
            })
        }
        "watercolor" => {
            let (r, sat, b) = (p.i("radius"), 1.0 + p.pc("saturation") * 1.5, p.pc("source_blend"));
            s.shade(|x, y, c| {
                // The calmest of the four quarters around the pixel (a Kuwahara filter).
                let (mut best, mut calm) = (c, f32::MAX);
                for (qx, qy) in [(-r, -r), (0, -r), (-r, 0), (0, 0)] {
                    let (mut sum, mut sq, mut n) = (BLACK, 0.0, 0.0);
                    for dy in qy..=qy + r {
                        for dx in qx..=qx + r {
                            let o = s.near(x + dx as f32, y + dy as f32);
                            sum = plus(sum, o, 1.0);
                            sq += lum(o) * lum(o);
                            n += 1.0;
                        }
                    }
                    let mean = times(sum, 1.0 / n);
                    let var = sq / n - lum(mean).powi(2);
                    if var < calm {
                        (best, calm) = (mean, var);
                    }
                }
                let paper = 0.94 + 0.1 * cloud(x / 5.0, y / 5.0, 3, 2);
                mix(times(saturate(best, sat), paper), c, b)
            })
        }
        "claymation" => {
            let (n, smooth, rel, sat, grain) = (p.f("chunk_size"), p.pc("smoothness"), p.pc("relief"), 1.0 + p.pc("saturation"), p.pc("grain"));
            let lumps = |x: f32, y: f32| cloud(x / n / 1.5, y / n / 1.5, 2, 3);
            let soft = s.blurred(n * (0.3 + smooth * 1.5));
            let soft = Src::new(&soft);
            s.shade(|x, y, _| {
                let c = saturate(soft.near(x, y).map(|v| (v * 10.0).round() / 10.0), sat);
                let light = (lumps(x + 1.0, y + 1.0) - lumps(x - 1.0, y - 1.0)) * n * rel * 0.9;
                plus(plus(c, WHITE, light), WHITE, (noise(x / 1.5, y / 1.5, 7) - 0.5) * grain * 0.16)
            })
        }
        "bevel" => {
            let (n, k, a) = (p.f("size"), p.pc("strength"), p.f("light_angle").to_radians());
            let ((hi, ha), (sh, sa)) = (p.rgba("highlight_color"), p.rgba("shadow_color"));
            s.shade(|x, y, c| {
                let sides = [(x, (-1.0, 0.0)), (s.w - 1.0 - x, (1.0, 0.0)), (y, (0.0, -1.0)), (s.h - 1.0 - y, (0.0, 1.0))];
                let (d, normal) = sides.into_iter().min_by(|a, b| a.0.total_cmp(&b.0)).unwrap_or((0.0, (0.0, 0.0)));
                if d >= n {
                    return c;
                }
                let light = normal.0 * a.cos() + normal.1 * a.sin();
                let f = (1.0 - d / n) * k * light.abs();
                if light > 0.0 { mix(c, hi, f * ha) } else { mix(c, sh, f * sa) }
            })
        }
        "jpeg_artifacts" => {
            let (n, k, bleed, ring) = (p.f("block_size"), p.pc("compression"), p.pc("color_bleed"), p.pc("ringing"));
            s.shade(|x, y, c| {
                let (bx, by) = ((x / n).floor() * n, (y / n).floor() * n);
                let mid = s.at(bx + n / 2.0, by + n / 2.0);
                let far = s.at((x / n / 2.0).floor() * n * 2.0 + n, (y / n / 2.0).floor() * n * 2.0 + n);
                let q = 4.0 + 40.0 * (1.0 - k);
                let l = lum(mid) + ((lum(c) - lum(mid)) * q * 0.5).round() / (q * 0.5);
                // The colors are kept much coarser than the brightness.
                let hue = plus(mix(c, far, bleed), WHITE, -lum(mix(c, far, bleed)));
                let wave = ((x - bx) / n * TAU * 2.0).cos() * ((y - by) / n * TAU * 2.0).cos() * (s.edge(bx + n / 2.0, by + n / 2.0)).min(1.0) * ring * 0.2;
                mix(c, plus(plus(hue, WHITE, l), WHITE, wave), (k * 1.3).min(1.0).max(ring * 0.5))
            })
        }
        _ => return None,
    })
}

/// Each row's running average over `reach` pixels to both sides.
fn rows_blurred(img: &RgbaImage, reach: i32) -> RgbaImage {
    let mut out = img.clone();
    let w = img.width() as i32;
    let row = w as usize * 4;
    out.par_chunks_mut(row).zip(img.par_chunks(row)).for_each(|(to, from)| {
        let mut sum = [0i64; 3];
        let at = |x: i32, i: usize| if (0..w).contains(&x) { from[x as usize * 4 + i] as i64 } else { 0 };
        for x in 0..=reach.min(w - 1) {
            for (i, v) in sum.iter_mut().enumerate() {
                *v += at(x, i);
            }
        }
        for x in 0..w {
            for (i, v) in sum.iter_mut().enumerate() {
                to[x as usize * 4 + i] = (*v / (2 * reach + 1) as i64).clamp(0, 255) as u8;
                *v += at(x + reach + 1, i) - at(x - reach, i);
            }
        }
    });
    out
}

/// Old screens and recorders.
fn screens(s: &Src, id: &str, p: &P) -> RgbaImage {
    let sc = p.pc("scanline_strength");
    let line = |y: f32| if y as i32 % 3 == 0 { 1.0 - sc * 0.75 } else { 1.0 };
    let split = |x: f32, y: f32, d: f32| [s.at(x + d, y)[0], s.at(x, y)[1], s.at(x - d, y)[2]];
    match id {
        "crt" => {
            let (d, n, v) = (p.f("channel_shift"), p.pc("noise"), p.pc("vignette"));
            s.shade(|x, y, _| {
                let mut c = split(x, y, d);
                // The glowing stripes of the tube.
                c[(x as i32 % 3) as usize] *= 1.12;
                times(plus(c, WHITE, speck(x, y, 1) * n * 0.6), line(y) * vignette(s, x, y, v))
            })
        }
        "hologram_scan" => {
            let (gl, d, g) = (p.pc("glitch"), p.f("channel_shift"), p.pc("glow"));
            let soft = s.blurred(12.0);
            let soft = Src::new(&soft);
            s.shade(|x, y, _| {
                let band = (y / 7.0) as i32;
                let off = if hash(band, 0, 9) < gl * 0.5 { (hash(band, 1, 9) - 0.5) * s.w * 0.12 * gl } else { 0.0 };
                let c = split(x + off, y, d);
                let l = lum(c) * 0.9 + lum(soft.near(x, y)) * g * 0.8;
                times(plus(times([0.25, 0.85, 1.0], l), c, 0.25), line(y))
            })
        }
        "night_vision" => {
            let (k, g, n, v) = (p.pc("intensity"), p.pc("glow"), p.pc("noise"), p.pc("vignette"));
            let soft = s.blurred(12.0);
            let soft = Src::new(&soft);
            s.shade(|x, y, c| {
                let l = (lum(c) * 1.3 + 0.08 + lum(soft.near(x, y)) * g * 0.6 + speck(x, y, 6) * n * 0.7).max(0.0);
                times(mix(c, [l * 0.25, l, l * 0.3], k), line(y) * vignette(s, x, y, v))
            })
        }
        _ => {
            let (dist, n, bleed, track) = (p.pc("distortion"), p.pc("noise"), p.pc("color_bleed"), p.pc("tracking"));
            s.shade(|x, y, _| {
                let wob = (noise(y * 0.06, 0.0, 1) - 0.5) * 14.0 * dist + speck(0.0, y, 2) * 3.0 * dist;
                // A torn band near the bottom.
                let band = 1.0 - step(0.0, 0.05, (y / s.h - 0.86).abs());
                let x2 = x + wob + band * track * 60.0 * (noise(y * 0.3, 1.0, 3) - 0.3);
                let sharp = s.at(x2, y);
                let mut far = BLACK;
                for i in 0..6 {
                    far = plus(far, s.at(x2 - i as f32 * (1.0 + bleed * 4.0), y), 1.0 / 6.0);
                }
                let hue = plus(mix(sharp, far, (bleed * 2.0).min(1.0)), WHITE, -lum(mix(sharp, far, (bleed * 2.0).min(1.0))));
                let c = plus(hue, WHITE, lum(sharp));
                let white = band * track * (noise(x * 0.15, y, 5) > 0.75) as i32 as f32;
                times(mix(plus(c, WHITE, speck(x / 2.0, y, 4) * n * 0.6), WHITE, white), line(y))
            })
        }
    }
}
