//! ShareX's newer effects (see `captare_core::effects::MoreEffect` for their options).
//!
//! Each is a small function of the pixel's place over the helpers here; rows run in
//! parallel. Everything random comes from hashes, so the same options give the same picture.

use std::collections::BTreeMap;
use std::f32::consts::{FRAC_1_SQRT_2, PI, SQRT_2, TAU};

use captare_core::effects::{MoreEffect, MoreValue};
use image::{Rgba as Px, RgbaImage};
use rayon::prelude::*;

use super::blur;
use crate::Rgba;

mod border;
mod cells;
mod film;
mod overlay;
mod tone;
mod warp;

/// A color, each part 0 to 1.
type C = [f32; 3];
const WHITE: C = [1.0; 3];
const BLACK: C = [0.0; 3];

/// The options of an effect.
struct P<'a> {
    effect: &'a MoreEffect,
    values: &'a BTreeMap<String, MoreValue>,
}

impl P<'_> {
    fn json(&self, key: &str) -> serde_json::Value {
        let v = self.effect.get(self.values, key);
        debug_assert!(v.is_some(), "{} has no option {key}", self.effect.id);
        v.unwrap_or_default()
    }
    fn f(&self, key: &str) -> f32 {
        self.json(key).as_f64().unwrap_or(0.0) as f32
    }
    /// A percentage as 0 to 1.
    fn pc(&self, key: &str) -> f32 {
        self.f(key) / 100.0
    }
    fn i(&self, key: &str) -> i32 {
        self.f(key) as i32
    }
    fn on(&self, key: &str) -> bool {
        self.json(key).as_bool().unwrap_or(false)
    }
    fn text(&self, key: &str) -> String {
        self.json(key).as_str().unwrap_or_default().to_string()
    }
    /// The color and its opacity.
    fn rgba(&self, key: &str) -> (C, f32) {
        let c = Rgba::parse(&self.text(key)).unwrap_or(Rgba::BLACK).0;
        ([c[0] as f32 / 255.0, c[1] as f32 / 255.0, c[2] as f32 / 255.0], c[3] as f32 / 255.0)
    }
    fn color(&self, key: &str) -> C {
        self.rgba(key).0
    }
    fn is(&self, key: &str, choice: &str) -> bool {
        self.json(key).as_str() == Some(choice)
    }
}

/// Apply the effect `id`; one this version doesn't know leaves the picture as it is.
pub(super) fn apply(img: RgbaImage, id: &str, values: &BTreeMap<String, MoreValue>) -> RgbaImage {
    let Some(effect) = MoreEffect::find(id) else {
        log::warn!("the image effect {id:?} is not known to this version");
        return img;
    };
    let p = P { effect, values };
    let s = Src::new(&img);
    tone::apply(&s, id, &p)
        .or_else(|| film::apply(&s, id, &p))
        .or_else(|| cells::apply(&s, id, &p))
        .or_else(|| overlay::apply(&s, id, &p))
        .or_else(|| warp::apply(&s, id, &p))
        .or_else(|| border::apply(&s, id, &p))
        .unwrap_or_else(|| {
            debug_assert!(false, "{id} is not drawn");
            img.clone()
        })
}

/// The picture an effect starts from.
struct Src<'a> {
    img: &'a RgbaImage,
    /// Size.
    w: f32,
    h: f32,
}

impl<'a> Src<'a> {
    fn new(img: &'a RgbaImage) -> Self {
        Src { img, w: img.width() as f32, h: img.height() as f32 }
    }

    fn px(&self, x: i32, y: i32) -> [f32; 4] {
        let p = self.img.get_pixel(x.clamp(0, self.img.width() as i32 - 1) as u32, y.clamp(0, self.img.height() as i32 - 1) as u32).0;
        p.map(|v| v as f32 / 255.0)
    }

    /// The pixel nearest to a place (the edge's outside the picture).
    fn near(&self, x: f32, y: f32) -> C {
        let p = self.px(x.round() as i32, y.round() as i32);
        [p[0], p[1], p[2]]
    }

    /// The color between pixels (the edge's outside the picture).
    fn at4(&self, x: f32, y: f32) -> [f32; 4] {
        let (x, y) = (x.clamp(0.0, self.w - 1.0), y.clamp(0.0, self.h - 1.0));
        let (ix, iy) = (x.floor(), y.floor());
        let (fx, fy) = (x - ix, y - iy);
        let (ix, iy) = (ix as i32, iy as i32);
        if fx < 1e-3 && fy < 1e-3 {
            return self.px(ix, iy);
        }
        let mut out = [0.0; 4];
        for (dx, dy, k) in [(0, 0, (1.0 - fx) * (1.0 - fy)), (1, 0, fx * (1.0 - fy)), (0, 1, (1.0 - fx) * fy), (1, 1, fx * fy)] {
            let p = self.px(ix + dx, iy + dy);
            for i in 0..3 {
                out[i] += p[i] * p[3] * k;
            }
            out[3] += p[3] * k;
        }
        if out[3] > 0.0 {
            for i in 0..3 {
                out[i] /= out[3];
            }
        }
        out
    }

    fn at(&self, x: f32, y: f32) -> C {
        let p = self.at4(x, y);
        [p[0], p[1], p[2]]
    }

    /// Nothing outside the picture.
    fn inside(&self, x: f32, y: f32) -> [f32; 4] {
        if x < -0.5 || y < -0.5 || x > self.w - 0.5 || y > self.h - 0.5 { [0.0; 4] } else { self.at4(x, y) }
    }

    /// Change every pixel's color, keeping what is see-through.
    fn shade(&self, f: impl Fn(f32, f32, C) -> C + Sync) -> RgbaImage {
        paint(self.img.width(), self.img.height(), |x, y| {
            let p = self.px(x as i32, y as i32);
            let c = f(x, y, [p[0], p[1], p[2]]);
            [c[0], c[1], c[2], p[3]]
        })
    }

    /// Take every pixel from another place.
    fn warp(&self, f: impl Fn(f32, f32) -> (f32, f32) + Sync) -> RgbaImage {
        paint(self.img.width(), self.img.height(), |x, y| {
            let (x, y) = f(x, y);
            self.at4(x, y)
        })
    }

    /// How strong the edge at a pixel is, 0 to about 4.
    fn edge(&self, x: f32, y: f32) -> f32 {
        let l = |dx: i32, dy: i32| lum(self.near(x + dx as f32, y + dy as f32));
        let gx = l(1, -1) + 2.0 * l(1, 0) + l(1, 1) - l(-1, -1) - 2.0 * l(-1, 0) - l(-1, 1);
        let gy = l(-1, 1) + 2.0 * l(0, 1) + l(1, 1) - l(-1, -1) - 2.0 * l(0, -1) - l(1, -1);
        gx.hypot(gy)
    }

    /// Distance from the center: 1 in the corners.
    fn out(&self, x: f32, y: f32) -> f32 {
        ((x / self.w - 0.5).hypot(y / self.h - 0.5)) * SQRT_2
    }

    /// The point the options `center_x` and `center_y` (percent) name.
    fn center(&self, p: &P) -> (f32, f32) {
        (p.pc("center_x") * (self.w - 1.0), p.pc("center_y") * (self.h - 1.0))
    }

    /// The light parts only, over `threshold` (0 to 1), softly from `knee` below it.
    fn lights(&self, threshold: f32, knee: f32) -> RgbaImage {
        self.shade(|_, _, c| {
            let k = step(threshold - knee, threshold + 0.02 + knee, lum(c));
            c.map(|v| v * k)
        })
    }

    fn blurred(&self, radius: f32) -> RgbaImage {
        blur(self.img, radius)
    }
}

/// Draw a picture from a function of the place.
fn paint(w: u32, h: u32, f: impl Fn(f32, f32) -> [f32; 4] + Sync) -> RgbaImage {
    let mut out = RgbaImage::new(w.max(1), h.max(1));
    let row = out.width() as usize * 4;
    out.par_chunks_mut(row).enumerate().for_each(|(y, line)| {
        for (x, p) in line.chunks_exact_mut(4).enumerate() {
            let c = f(x as f32, y as f32);
            for i in 0..4 {
                p[i] = (c[i].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            }
        }
    });
    out
}

/// Lay a color over a pixel.
fn lay(under: [f32; 4], c: C, a: f32) -> [f32; 4] {
    let a = a.clamp(0.0, 1.0);
    let out = a + under[3] * (1.0 - a);
    if out <= 0.0 {
        return [0.0; 4];
    }
    let m = |i: usize| (c[i] * a + under[i] * under[3] * (1.0 - a)) / out;
    [m(0), m(1), m(2), out]
}

fn lum(c: C) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

fn mix(a: C, b: C, t: f32) -> C {
    let t = t.clamp(0.0, 1.0);
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

fn plus(a: C, b: C, k: f32) -> C {
    [a[0] + b[0] * k, a[1] + b[1] * k, a[2] + b[2] * k]
}

fn times(a: C, k: f32) -> C {
    a.map(|v| v * k)
}

/// Lighten without burning out.
fn screen(a: C, b: C) -> C {
    std::array::from_fn(|i| 1.0 - (1.0 - a[i].clamp(0.0, 1.0)) * (1.0 - b[i].clamp(0.0, 1.0)))
}

fn gray(v: f32) -> C {
    [v; 3]
}

fn contrast(c: C, k: f32) -> C {
    c.map(|v| ((v - 0.5) * k + 0.5).clamp(0.0, 1.0))
}

fn saturate(c: C, k: f32) -> C {
    let l = lum(c);
    c.map(|v| l + (v - l) * k)
}

/// 0 below `a`, 1 above `b`, smooth between.
fn step(a: f32, b: f32, v: f32) -> f32 {
    let t = ((v - a) / (b - a).max(1e-6)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// The color between the stops of a ramp.
fn ramp(stops: &[C], t: f32) -> C {
    let t = t.clamp(0.0, 1.0) * (stops.len() - 1) as f32;
    let i = (t as usize).min(stops.len() - 2);
    mix(stops[i], stops[i + 1], t - i as f32)
}

fn hsv(h: f32, s: f32, v: f32) -> C {
    let f = |n: f32| {
        let k = (n + h.rem_euclid(360.0) / 60.0) % 6.0;
        v - v * s * k.min(4.0 - k).clamp(0.0, 1.0)
    };
    [f(5.0), f(3.0), f(1.0)]
}

/// Hue in degrees, saturation, value.
fn to_hsv(c: C) -> (f32, f32, f32) {
    let (max, min) = (c[0].max(c[1]).max(c[2]), c[0].min(c[1]).min(c[2]));
    let d = max - min;
    let h = if d <= 1e-6 {
        0.0
    } else if max == c[0] {
        60.0 * ((c[1] - c[2]) / d).rem_euclid(6.0)
    } else if max == c[1] {
        60.0 * ((c[2] - c[0]) / d + 2.0)
    } else {
        60.0 * ((c[0] - c[1]) / d + 4.0)
    };
    (h, if max > 0.0 { d / max } else { 0.0 }, max)
}

/// A random number from 0 to 1 that is always the same for the same place.
fn hash(x: i32, y: i32, seed: i32) -> f32 {
    let mut h = (x as u32).wrapping_mul(0x8da6_b343) ^ (y as u32).wrapping_mul(0xd816_3841) ^ (seed as u32).wrapping_mul(0xcb1a_b31f);
    h = (h ^ (h >> 15)).wrapping_mul(0x2c1b_3c6d);
    h = (h ^ (h >> 12)).wrapping_mul(0x297a_2d39);
    (h ^ (h >> 15)) as f32 / u32::MAX as f32
}

/// Smooth noise, 0 to 1, that changes over about one unit.
fn noise(x: f32, y: f32, seed: i32) -> f32 {
    let (ix, iy) = (x.floor(), y.floor());
    let (fx, fy) = (x - ix, y - iy);
    let (ux, uy) = (fx * fx * (3.0 - 2.0 * fx), fy * fy * (3.0 - 2.0 * fy));
    let (ix, iy) = (ix as i32, iy as i32);
    let h = |dx, dy| hash(ix.wrapping_add(dx), iy.wrapping_add(dy), seed);
    let (top, bottom) = (h(0, 0) + (h(1, 0) - h(0, 0)) * ux, h(0, 1) + (h(1, 1) - h(0, 1)) * ux);
    top + (bottom - top) * uy
}

/// Noise with finer noise on it.
fn cloud(x: f32, y: f32, octaves: i32, seed: i32) -> f32 {
    let (mut sum, mut k, mut all, mut f) = (0.0, 0.5, 0.0, 1.0);
    for o in 0..octaves {
        sum += noise(x * f, y * f, seed + o) * k;
        all += k;
        k *= 0.5;
        f *= 2.03;
    }
    sum / all.max(1e-6)
}

/// The nearest of points strewn over a grid of `size`: its place, and the distances to it
/// and to the second nearest.
fn nearest(x: f32, y: f32, size: f32, jitter: f32, seed: i32) -> (f32, f32, f32, f32) {
    let (gx, gy) = ((x / size).floor() as i32, (y / size).floor() as i32);
    let (mut best, mut second) = ((0.0, 0.0, f32::MAX), f32::MAX);
    for j in -1..=1 {
        for i in -1..=1 {
            let (cx, cy) = (gx + i, gy + j);
            let px = (cx as f32 + 0.5 + (hash(cx, cy, seed) - 0.5) * jitter) * size;
            let py = (cy as f32 + 0.5 + (hash(cx, cy, seed + 1) - 0.5) * jitter) * size;
            let d = (px - x).hypot(py - y);
            if d < best.2 {
                second = best.2;
                best = (px, py, d);
            } else if d < second {
                second = d;
            }
        }
    }
    (best.0, best.1, best.2, second)
}

/// How close `v` is to a line of a set `gap` apart (0: on it).
fn to_line(v: f32, gap: f32) -> f32 {
    let m = v.rem_euclid(gap);
    m.min(gap - m)
}

/// Distance from a point to the line between two others.
fn to_segment(p: (f32, f32), a: (f32, f32), b: (f32, f32)) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let t = (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / (dx * dx + dy * dy).max(1e-6)).clamp(0.0, 1.0);
    (p.0 - a.0 - dx * t).hypot(p.1 - a.1 - dy * t)
}

/// Color a box of pixels, on top of what is there.
fn stamp(img: &mut RgbaImage, (x0, y0, x1, y1): (f32, f32, f32, f32), f: impl Fn(f32, f32) -> (C, f32)) {
    let (w, h) = (img.width() as f32, img.height() as f32);
    let (x0, y0, x1, y1) = (x0.floor().clamp(0.0, w), y0.floor().clamp(0.0, h), x1.ceil().clamp(0.0, w), y1.ceil().clamp(0.0, h));
    for y in y0 as u32..y1 as u32 {
        for x in x0 as u32..x1 as u32 {
            let (c, a) = f(x as f32, y as f32);
            if a > 0.0 {
                let p = img.get_pixel_mut(x, y);
                *p = Px(lay(p.0.map(|v| v as f32 / 255.0), c, a).map(|v| (v * 255.0 + 0.5) as u8));
            }
        }
    }
}

/// Characters drawn into cells of `size` pixels: how much ink each pixel has.
fn glyphs(text: &str, size: i32) -> Vec<Vec<f32>> {
    text.chars()
        .map(|ch| {
            let mut ink = vec![0.0; (size * size) as usize];
            let l = crate::text::layout(&ch.to_string(), size as f32 * 0.95, "monospace", true, false, None);
            if let (Some(path), Some(mut pm)) = (l.path, tiny_skia::Pixmap::new(size as u32, size as u32)) {
                let mut paint = tiny_skia::Paint::default();
                paint.set_color(tiny_skia::Color::WHITE);
                let at = tiny_skia::Transform::from_translate((size as f32 - l.width) / 2.0, (size as f32 - l.height) / 2.0);
                pm.fill_path(&path, &paint, tiny_skia::FillRule::Winding, at, None);
                for (i, p) in pm.pixels().iter().enumerate() {
                    ink[i] = p.alpha() as f32 / 255.0;
                }
            }
            ink
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use captare_core::effects::ImageEffect;

    #[test]
    fn every_effect_is_drawn_whatever_the_size() {
        for (w, h) in [(1, 1), (3, 40), (61, 2), (90, 60)] {
            let img = RgbaImage::from_fn(w, h, |x, y| Px([(x * 3) as u8, (y * 4) as u8, 90, 255]));
            for e in MoreEffect::all() {
                let values = BTreeMap::new();
                let out = apply(img.clone(), e.id, &values);
                assert!(out.width() > 0 && out.height() > 0, "{}", e.id);
                assert_eq!(out, apply(img.clone(), e.id, &values), "{} is not the same twice", e.id);
                if (w, h) == (90, 60) {
                    assert_ne!(out, img, "{} does nothing", e.id);
                }
            }
        }
    }

    #[test]
    fn extreme_options_are_survived() {
        let img = RgbaImage::from_fn(40, 30, |x, y| Px([(x * 6) as u8, (y * 8) as u8, 90, (x * 6) as u8]));
        for e in MoreEffect::all() {
            for most in [false, true] {
                let mut all = ImageEffect::catalog().into_iter().find(|c| c.name() == e.name).unwrap();
                for (p, _) in &e.params {
                    use captare_core::effects::ParamKind::*;
                    let v = match p.kind {
                        Int { min, max, .. } => serde_json::json!(if most { max } else { min }),
                        Float { min, max, .. } => serde_json::json!(if most { max } else { min }),
                        _ => continue,
                    };
                    assert!(all.set_param(p.key, v));
                }
                let out = super::super::apply_one(img.clone(), &all);
                assert!(out.width() > 0 && out.height() > 0, "{}", e.id);
            }
        }
    }

    #[test]
    fn a_background_is_cut_out() {
        // A ground that gets lighter, and a subject in the middle.
        let img = RgbaImage::from_fn(80, 60, |x, y| if (30..50).contains(&x) && (20..40).contains(&y) { Px([180, 30, 30, 255]) } else { Px([60 + x as u8 * 2, 90 + x as u8, 200, 255]) });
        let cut = |sensitivity: f64, center: f64| {
            let set = |n: f64| MoreValue::Number(n);
            let values = BTreeMap::from([("sensitivity".to_string(), set(sensitivity)), ("center_protection".to_string(), set(center)), ("feather".to_string(), set(0.0))]);
            let out = apply(img.clone(), "remove_background", &values);
            assert_eq!(out.get_pixel(40, 30).0, [180, 30, 30, 255], "the subject stays");
            out.pixels().filter(|p| p.0[3] == 0).count()
        };
        assert_eq!(cut(60.0, 0.0), 80 * 60 - 20 * 20);
        assert!(cut(0.0, 0.0) < cut(60.0, 0.0));
        assert!(cut(4.0, 100.0) <= cut(4.0, 0.0));
    }
}
