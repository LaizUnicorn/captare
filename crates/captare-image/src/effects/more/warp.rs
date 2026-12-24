//! Bent, folded, mirrored and turned.

use super::*;

/// `f` within `radius` (percent of the smaller half) around the center options: given the
/// distance (0 to 1), what to scale it by and how far to turn (radians).
fn lens(s: &Src, p: &P, f: impl Fn(f32) -> (f32, f32) + Sync) -> RgbaImage {
    let (cx, cy) = s.center(p);
    let r = (p.pc("radius") * s.w.min(s.h) * 0.5).max(1.0);
    s.warp(|x, y| {
        let (dx, dy) = (x - cx, y - cy);
        let d = dx.hypot(dy) / r;
        if d >= 1.0 {
            return (x, y);
        }
        let (k, a) = f(d);
        let (sn, cs) = a.sin_cos();
        (cx + (dx * cs - dy * sn) * k, cy + (dx * sn + dy * cs) * k)
    })
}

type M = [f32; 9];

/// The projection that takes the unit square's corners to four points (clockwise from the
/// top left).
fn square_to(q: [(f32, f32); 4]) -> M {
    let [(x0, y0), (x1, y1), (x2, y2), (x3, y3)] = q;
    let (dx1, dx2, dx3) = (x1 - x2, x3 - x2, x0 - x1 + x2 - x3);
    let (dy1, dy2, dy3) = (y1 - y2, y3 - y2, y0 - y1 + y2 - y3);
    let det = dx1 * dy2 - dx2 * dy1;
    let det = if det.abs() < 1e-6 { 1e-6 } else { det };
    let (g, h) = ((dx3 * dy2 - dx2 * dy3) / det, (dx1 * dy3 - dx3 * dy1) / det);
    [x1 - x0 + g * x1, x3 - x0 + h * x3, x0, y1 - y0 + g * y1, y3 - y0 + h * y3, y0, g, h, 1.0]
}

fn inverse(m: M) -> M {
    let [a, b, c, d, e, f, g, h, i] = m;
    [e * i - f * h, c * h - b * i, b * f - c * e, f * g - d * i, a * i - c * g, c * d - a * f, d * h - e * g, b * g - a * h, a * e - b * d]
}

/// A picture on a quadrilateral, over what `under` has; smooth at the edges.
fn on_quad(s: &Src, back: &M, x: f32, y: f32) -> [f32; 4] {
    let at = |x: f32, y: f32| {
        let w = back[6] * x + back[7] * y + back[8];
        ((back[0] * x + back[1] * y + back[2]) / w * s.w - 0.5, (back[3] * x + back[4] * y + back[5]) / w * s.h - 0.5)
    };
    // Four places in the pixel.
    let mut sum = [0.0; 4];
    for (dx, dy) in [(0.25, 0.25), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)] {
        let (u, v) = at(x + dx, y + dy);
        let c = s.inside(u, v);
        for i in 0..3 {
            sum[i] += c[i] * c[3];
        }
        sum[3] += c[3];
    }
    if sum[3] <= 0.0 {
        return [0.0; 4];
    }
    [sum[0] / sum[3], sum[1] / sum[3], sum[2] / sum[3], sum[3] / 4.0]
}

/// The turned box's corners on the screen: the picture's (front) first, then the back's.
fn turned(s: &Src, p: &P, depth: f32) -> [(f32, f32, f32); 8] {
    let [(sx, cx), (sy, cy), (sz, cz)] = ["rotate_x", "rotate_y", "rotate_z"].map(|k| p.f(k).to_radians().sin_cos());
    let (hw, hh, far) = (s.w / 2.0, s.h / 2.0, s.w.max(s.h) * 2.0 + depth);
    std::array::from_fn(|i| {
        let (x, y) = ([-hw, hw, hw, -hw][i % 4], [-hh, -hh, hh, hh][i % 4]);
        let z = if i < 4 { -depth / 2.0 } else { depth / 2.0 };
        let (y, z) = (y * cx - z * sx, y * sx + z * cx);
        let (x, z) = (x * cy + z * sy, z * cy - x * sy);
        let (x, y) = (x * cz - y * sz, x * sz + y * cz);
        let k = far / (far + z).max(1.0);
        (x * k, y * k, z)
    })
}

/// The area all points lie in, moved to begin at 0, 0: (offset, size).
fn fit(points: &[(f32, f32, f32)]) -> ((f32, f32), (u32, u32)) {
    let edge = |f: fn(f32, f32) -> f32, g: fn(&(f32, f32, f32)) -> f32| points.iter().map(g).reduce(f).unwrap_or(0.0);
    let (x0, y0) = (edge(f32::min, |q| q.0), edge(f32::min, |q| q.1));
    let (w, h) = (edge(f32::max, |q| q.0) - x0, edge(f32::max, |q| q.1) - y0);
    ((x0, y0), crate::clamp_size(w.ceil().max(1.0) as u64, h.ceil().max(1.0) as u64))
}

pub(super) fn apply(s: &Src, id: &str, p: &P) -> Option<RgbaImage> {
    let (iw, ih) = s.img.dimensions();
    let half = (s.w / 2.0, s.h / 2.0);
    Some(match id {
        "fisheye" => {
            let k = p.pc("strength");
            lens(s, p, |d| (1.0 - k + k * (d.asin() / (PI / 2.0) / d.max(1e-4)), 0.0))
        }
        "pinch_bulge" => {
            let k = p.pc("strength");
            lens(s, p, |d| (if k >= 0.0 { d.powf(k) } else { (1.0 + -k * (1.0 - d).powi(2)).min(1.0 / d.max(1e-3)) }, 0.0))
        }
        "twirl" => {
            let a = p.f("angle").to_radians();
            lens(s, p, |d| (1.0, a * (1.0 - d).powi(2)))
        }
        "glass_sphere" => {
            let r = p.pc("radius") * s.w.min(s.h) / 2.0;
            s.shade(|x, y, c| {
                let (dx, dy) = ((x - half.0) / r, (y - half.1) / r);
                let d = dx.hypot(dy);
                if d >= 1.0 {
                    return c;
                }
                let z = (1.0 - d * d).sqrt();
                // Seen through a ball everything is upside down.
                let k = -0.9 * (1.0 + (1.0 - z) * 0.9);
                let c = s.at(half.0 + dx * k * r, half.1 + dy * k * r);
                let light = (1.0 - (dx + 0.4).hypot(dy + 0.45) / 0.3).max(0.0).powi(2);
                plus(times(c, 0.72 + 0.32 * z), WHITE, light * 0.7)
            })
        }
        "ripple" => {
            let (cx, cy) = s.center(p);
            let (a, w, ph) = (p.f("amplitude"), p.f("wavelength"), p.f("phase").to_radians());
            s.warp(|x, y| {
                let (dx, dy) = (x - cx, y - cy);
                let d = dx.hypot(dy).max(1e-3);
                let k = (d / w * TAU + ph).sin() * a / d;
                (x + dx * k, y + dy * k)
            })
        }
        "wave" => {
            let (a, w, across) = (p.f("amplitude"), p.f("wavelength"), p.is("direction", "horizontal"));
            s.warp(|x, y| if across { (x + (y / w * TAU).sin() * a, y) } else { (x, y + (x / w * TAU).sin() * a) })
        }
        "heat_haze" => {
            let (k, f, ph, li) = (p.pc("strength") * 9.0, 0.02 + p.pc("frequency") * 0.12, p.f("phase") * 0.05, p.pc("luminance_influence"));
            let soft = s.blurred(p.f("blur"));
            let soft = Src::new(&soft);
            soft.warp(|x, y| {
                let m = 1.0 - li + li * lum(s.near(x, y)) * 1.5;
                let n = noise(x * f * 0.6, y * f + ph, 1) - 0.5 + (y * f * 2.0 + ph + noise(x * f, 0.0, 2) * 5.0).sin() * 0.3;
                (x + n * k * m * 1.6, y + (noise(x * f, y * f + ph, 3) - 0.5) * k * m)
            })
        }
        "liquid_glass" => {
            let (k, refr, split, shine, size) = (p.f("distortion"), 1.0 + p.pc("refraction") * 2.0, p.f("channel_shift"), p.pc("shine"), p.f("scale"));
            let h = |x: f32, y: f32| cloud(x / size, y / size, 3, 171);
            s.shade(|x, y, _| {
                let (gx, gy) = ((h(x + 2.0, y) - h(x - 2.0, y)) * size * 0.25, (h(x, y + 2.0) - h(x, y - 2.0)) * size * 0.25);
                let at = |e: f32| s.at(x + gx * (k * refr + e), y + gy * (k * refr + e));
                let c = [at(split * 2.0)[0], at(0.0)[1], at(-split * 2.0)[2]];
                plus(c, WHITE, ((-gx - gy) * 0.7).clamp(0.0, 1.0).powi(2) * shine * 1.6)
            })
        }
        "liquid_mercury" => {
            let (refl, rip, shine, depth) = (p.pc("reflection"), p.pc("ripple"), p.pc("shine"), p.pc("depth"));
            let soft = s.blurred(5.0);
            let soft = Src::new(&soft);
            let size = 34.0;
            let h = |x: f32, y: f32| lum(soft.at(x, y)) * depth + cloud(x / size, y / size, 3, 181) * rip * 1.2;
            s.shade(|x, y, c| {
                let (gx, gy) = ((h(x + 1.5, y) - h(x - 1.5, y)) * 9.0, (h(x, y + 1.5) - h(x, y - 1.5)) * 9.0);
                // What a mirror with this slope would show: bands of sky and ground.
                let sky = 0.5 + 0.5 * ((gy * 2.2 + gx * 1.1 + h(x, y) * 5.0) * 1.7).sin();
                let v = 0.12 + sky * 0.68;
                let spot = ((-gx - gy) * 0.8).clamp(0.0, 1.0).powi(3) * shine;
                mix(gray(lum(c)), plus([v * 0.96, v * 0.98, v * 1.03], WHITE, spot), refl)
            })
        }
        "displacement_map" => {
            // Without a map the picture bends itself.
            let path = p.text("map");
            let map = if path.is_empty() { None } else { crate::encode::open(std::path::Path::new(&path)).ok() };
            let map = Src::new(map.as_ref().unwrap_or(s.img));
            let (ax, ay) = (p.f("amount_x"), p.f("amount_y"));
            s.warp(|x, y| {
                let m = map.at(x / s.w * map.w, y / s.h * map.h);
                (x + (m[0] - 0.5) * 2.0 * ax, y + (m[1] - 0.5) * 2.0 * ay)
            })
        }
        "liquify" => {
            let (cx, cy) = s.center(p);
            let (a, d, r, sm) = (p.f("angle").to_radians(), p.f("distance"), (p.pc("radius") * s.w.max(s.h)).max(1.0), p.pc("smudge"));
            let (dx, dy) = (a.cos() * d, a.sin() * d);
            s.shade(|x, y, c| {
                let q = (x - cx).hypot(y - cy) / r;
                if q >= 1.0 {
                    return c;
                }
                let k = (1.0 - q * q).powi(2);
                let moved = s.at(x - dx * k, y - dy * k);
                let mut trail = BLACK;
                for i in 0..12 {
                    let t = i as f32 / 11.0;
                    trail = plus(trail, s.at(x - dx * k * t, y - dy * k * t), 1.0 / 12.0);
                }
                mix(moved, trail, sm)
            })
        }
        "polar_warp" => {
            let (cx, cy) = s.center(p);
            let (a, k, to) = (p.f("angle").to_radians(), p.pc("scale"), p.is("mode", "to_polar"));
            let r = s.w.min(s.h) / 2.0 * k;
            s.warp(|x, y| {
                if to {
                    let (dx, dy) = (x - cx, y - cy);
                    (((dy.atan2(dx) + a) / TAU + 0.25).rem_euclid(1.0) * (s.w - 1.0), dx.hypot(dy) / r * s.h)
                } else {
                    let (t, d) = (x / s.w * TAU + a, y / s.h * r);
                    (cx + t.cos() * d, cy + t.sin() * d)
                }
            })
        }
        "kaleidoscope" => {
            let (cx, cy) = s.center(p);
            let (n, a, z) = (p.f("segments"), p.f("angle").to_radians(), p.pc("zoom").max(0.01));
            let slice = TAU / n;
            s.warp(|x, y| {
                let (dx, dy) = (x - half.0, y - half.1);
                let d = dx.hypot(dy) / z;
                let t = (dy.atan2(dx) - a).rem_euclid(slice);
                let t = t.min(slice - t) + a;
                let fold = |v: f32, n: f32| {
                    let m = v.rem_euclid(2.0 * n.max(1.0));
                    if m > n { 2.0 * n - m } else { m }
                };
                (fold(cx + t.cos() * d, s.w - 1.0), fold(cy + t.sin() * d, s.h - 1.0))
            })
        }
        "symmetry" => {
            let d = p.text("direction");
            s.warp(|x, y| {
                let (mx, my) = (s.w - 1.0 - x, s.h - 1.0 - y);
                match d.as_str() {
                    "right_to_left" => (x.max(mx), y),
                    "top_to_bottom" => (x, y.min(my)),
                    "bottom_to_top" => (x, y.max(my)),
                    _ => (x.min(mx), y),
                }
            })
        }
        "tile_repeat" => {
            let (c, r) = (p.f("columns"), p.f("rows"));
            let small = image::imageops::resize(s.img, ((s.w / c).ceil() as u32).max(1), ((s.h / r).ceil() as u32).max(1), image::imageops::FilterType::Triangle);
            paint(iw, ih, |x, y| small.get_pixel(x as u32 % small.width(), y as u32 % small.height()).0.map(|v| v as f32 / 255.0))
        }
        "mirror_tiles" => {
            let (c, r, mc, mr) = (p.f("columns"), p.f("rows"), p.on("mirror_columns"), p.on("mirror_rows"));
            s.warp(|x, y| {
                let (u, v) = (x / s.w * c, y / s.h * r);
                let (fu, fv) = (u.fract(), v.fract());
                let fu = if mc && u as i32 % 2 == 1 { 1.0 - fu } else { fu };
                let fv = if mr && v as i32 % 2 == 1 { 1.0 - fv } else { fv };
                (fu * s.w, fv * s.h)
            })
        }
        "tile_shuffle" => {
            let (c, r, gap, col) = (p.i("columns"), p.i("rows"), p.f("gap"), p.color("gap_color"));
            let mut order: Vec<i32> = (0..c * r).collect();
            order.sort_by(|a, b| hash(*a, 0, 191).total_cmp(&hash(*b, 0, 191)));
            let (tw, th) = (s.w / c as f32, s.h / r as f32);
            s.shade(|x, y, _| {
                let (cx, cy) = (((x / tw) as i32).min(c - 1), ((y / th) as i32).min(r - 1));
                let (fx, fy) = (x - cx as f32 * tw, y - cy as f32 * th);
                if gap > 0.0 && (fx < gap / 2.0 || fy < gap / 2.0 || fx > tw - gap / 2.0 || fy > th - gap / 2.0) {
                    return col;
                }
                let from = order[(cy * c + cx) as usize];
                s.near((from % c) as f32 * tw + fx, (from / c) as f32 * th + fy)
            })
        }
        "cylinder_wrap" => {
            let (k, sh, up) = (p.pc("curvature"), p.pc("shading"), p.is("direction", "vertical"));
            s.shade(|x, y, _| {
                let v = if up { x / half.0 - 1.0 } else { y / half.1 - 1.0 };
                let w = v * (1.0 - k) + k * (v.clamp(-1.0, 1.0).asin() / (PI / 2.0));
                let c = if up { s.at((w + 1.0) * half.0, y) } else { s.at(x, (w + 1.0) * half.1) };
                times(c, 1.0 - sh * v.abs().powi(3))
            })
        }
        "fold_crease" => {
            let (n, d, sh, up) = (p.f("folds") + 1.0, p.pc("depth"), p.pc("shading"), p.is("direction", "vertical"));
            s.shade(|x, y, _| {
                let t = if up { x / s.w } else { y / s.h } * n;
                let (i, f) = (t.floor(), t.fract());
                let side = if i as i32 % 2 == 0 { 1.0 } else { -1.0 };
                // Parts lean towards the viewer and away in turn.
                let lean = side * (f - 0.5) * d * 0.25;
                let c = if up { s.at(x, half.1 + (y - half.1) * (1.0 + lean)) } else { s.at(half.0 + (x - half.0) * (1.0 + lean), y) };
                let crease = 1.0 - step(0.0, 0.05, f.min(1.0 - f));
                times(c, 1.0 - sh * (0.35 * (0.5 + side * (f - 0.5)) + crease * 0.35))
            })
        }
        "page_curl" => {
            let (size, sh, back) = (p.pc("size") * s.w.min(s.h) * 1.2, p.pc("shading"), p.color("back_color"));
            let at = p.text("corner");
            let (right, bottom) = (at.ends_with("right"), at.starts_with("bottom"));
            paint(iw, ih, |x, y| {
                // Distance from the corner along the diagonal; the fold is at `size`.
                let (u, v) = (if right { s.w - 1.0 - x } else { x }, if bottom { s.h - 1.0 - y } else { y });
                let d = (u + v) * FRAC_1_SQRT_2 - size * FRAC_1_SQRT_2;
                let here = s.px(x as i32, y as i32);
                let c = [here[0], here[1], here[2]];
                let flap = size * 0.42;
                if d < 0.0 {
                    // Lifted off: only the shadow of the curl is left.
                    return [0.0, 0.0, 0.0, sh * 0.5 * (1.0 + d / (flap * 0.5)).clamp(0.0, 1.0)];
                }
                let along = (u - v).abs() * FRAC_1_SQRT_2;
                if d < flap && along < size * FRAC_1_SQRT_2 - d * 0.9 {
                    // The back of the page, round at the fold.
                    let t = d / flap;
                    let light = 0.72 + 0.4 * (t * PI).sin() - 0.12 * t;
                    let [r, g, b] = times(mix(back, c, 0.06), light.min(1.05));
                    return [r, g, b, 1.0];
                }
                let shade = if along < size * 0.75 { (1.0 - (d - flap).max(0.0) / (flap * 0.7)).clamp(0.0, 1.0) * sh * 0.45 * (1.0 - along / (size * 0.75)) } else { 0.0 };
                let [r, g, b] = times(c, 1.0 - shade);
                [r, g, b, here[3]]
            })
        }
        "perspective_warp" => {
            let at = |k: &str, x: f32, y: f32| (x + p.f(&format!("{k}_x")), y + p.f(&format!("{k}_y")), 0.0);
            let q = [at("top_left", 0.0, 0.0), at("top_right", s.w, 0.0), at("bottom_right", s.w, s.h), at("bottom_left", 0.0, s.h)];
            let ((x0, y0), (w, h)) = fit(&q);
            let back = inverse(square_to(q.map(|c| (c.0 - x0, c.1 - y0))));
            paint(w, h, |x, y| on_quad(s, &back, x, y))
        }
        "rotate_3d" => {
            let q = turned(s, p, 0.0);
            let (off, size) = if p.on("auto_resize") { fit(&q[..4]) } else { ((-half.0, -half.1), (iw, ih)) };
            let back = inverse(square_to(std::array::from_fn(|i| (q[i].0 - off.0, q[i].1 - off.1))));
            paint(size.0, size.1, |x, y| on_quad(s, &back, x, y))
        }
        "rotate_3d_box" => {
            let q = turned(s, p, p.f("depth"));
            let (off, size) = fit(&q);
            let at = |i: usize| (q[i].0 - off.0, q[i].1 - off.1);
            // The picture is on the front; the sides show its edges, darker, and the far
            // faces come first.
            let faces = [([0, 1, 2, 3], 1.0, 0), ([5, 4, 7, 6], 0.45, 0), ([4, 5, 1, 0], 0.8, 1), ([3, 2, 6, 7], 0.5, 2), ([4, 0, 3, 7], 0.65, 3), ([1, 5, 6, 2], 0.6, 4)];
            let mut order: Vec<_> = faces
                .iter()
                .filter(|(c, ..)| {
                    let (a, b, d) = (at(c[0]), at(c[1]), at(c[2]));
                    (b.0 - a.0) * (d.1 - a.1) - (b.1 - a.1) * (d.0 - a.0) > 0.5
                })
                .map(|(c, light, side)| (c.iter().map(|i| q[*i].2).sum::<f32>(), inverse(square_to(c.map(at))), *light, *side))
                .collect();
            order.sort_by(|a, b| b.0.total_cmp(&a.0));
            // Each visible side is the picture's nearest edge, stretched over it.
            let mut strips: [Option<RgbaImage>; 5] = [None, None, None, None, None];
            for &(_, _, _, side) in &order {
                if side > 0 && strips[side].is_none() {
                    strips[side] = Some(s.warp(|x, y| match side {
                        1 => (x, 0.0),
                        2 => (x, s.h - 1.0),
                        3 => (0.0, y),
                        _ => (s.w - 1.0, y),
                    }));
                }
            }
            paint(size.0, size.1, |x, y| {
                let mut out = [0.0; 4];
                for (_, back, light, side) in &order {
                    let c = match &strips[*side] {
                        Some(img) => on_quad(&Src::new(img), back, x, y),
                        None => on_quad(s, back, x, y),
                    };
                    out = lay(out, times([c[0], c[1], c[2]], *light), c[3]);
                }
                out
            })
        }
        _ => return None,
    })
}
