//! Implementations of every [`ImageEffect`] (ShareX's ImageEffectsLib and more).
//!
//! Per-pixel work and blurs run in parallel with rayon. Blur is a three-pass box blur
//! (a close Gaussian approximation) on premultiplied pixels, so transparent edges do
//! not get dark halos. Effects that add decorations (shadow, border, background,
//! reflection, …) grow the canvas instead of cropping. Random effects (particles,
//! slices, torn edges) use a deterministic generator so re-applying a preset gives the
//! same result.

use image::{imageops, Rgba as Px, RgbaImage};
use rayon::prelude::*;
use tiny_skia::{
    FillRule, GradientStop, LinearGradient, Mask, Paint, PathBuilder, Pixmap, PixmapPaint, Point, RadialGradient,
    Shader, SpreadMode, Stroke, StrokeDash, Transform,
};

use crate::{clamp_size, from_pixmap, skia_color, to_pixmap, Anchor, ImageEffect, Rgba};
use captare_core::effects::{
    BorderType, CanvasMarginMode, DashStyle, Gradient, ImageSizeMode, ProportionsMethod, ResizeMode,
};

mod blur;
mod color;
mod draw;
mod filters;
mod frames;
mod geometry;
mod more;

pub use blur::{blur, pixelate};
pub(crate) use blur::blur_pixmap;
pub(crate) use geometry::rounded_rect;
use blur::*;
use color::*;
use draw::*;
use filters::*;
use frames::*;
use geometry::*;

/// Apply effects in order.
pub fn apply(img: RgbaImage, effects: &[ImageEffect]) -> RgbaImage {
    let start = std::time::Instant::now();
    let (w, h) = img.dimensions();
    let out = effects.iter().fold(img, |img, e| {
        let one = std::time::Instant::now();
        let out = apply_one(img, e);
        // The name only: the values can hold text.
        log::trace!("effect {}: now {}×{} ({} ms)", effect_name(e), out.width(), out.height(), one.elapsed().as_millis());
        out
    });
    // The effects window's preview applies them while a slider moves.
    let ms = start.elapsed().as_millis();
    if !effects.is_empty() {
        log::log!(
            if ms >= 100 { log::Level::Debug } else { log::Level::Trace },
            "{} effects applied ({}): {w}×{h} became {}×{} ({ms} ms)",
            effects.len(),
            effects.iter().map(effect_name).collect::<Vec<_>>().join(", "),
            out.width(),
            out.height()
        );
    }
    out
}

fn effect_name(e: &ImageEffect) -> String {
    if let ImageEffect::More { .. } = e {
        return e.name().into();
    }
    format!("{e:?}").chars().take_while(|c| c.is_alphanumeric()).collect()
}

/// Apply a single effect. Never panics; effects that cannot apply return the input.
pub fn apply_one(img: RgbaImage, e: &ImageEffect) -> RgbaImage {
    if img.width() == 0 || img.height() == 0 {
        return img;
    }
    use ImageEffect::*;
    match e {
        More { effect, values } => more::apply(img, effect, values),
        // ---- Manipulations
        Resize { width, height, keep_aspect, mode } => resize(&img, *width, *height, *keep_aspect, *mode),
        Scale { percent } => {
            let p = if percent.is_finite() { percent.clamp(1.0, 1000.0) } else { 100.0 } / 100.0;
            let (w, h) = clamp_size((img.width() as f32 * p).round() as u64, (img.height() as f32 * p).round() as u64);
            crate::ops::resize(&img, w, h, imageops::FilterType::Lanczos3)
        }
        Rotate { degrees, upsize, clip } => rotate_ex(&img, *degrees, *upsize, *clip),
        FlipHorizontal => imageops::flip_horizontal(&img),
        FlipVertical => imageops::flip_vertical(&img),
        Crop { left, top, right, bottom } => {
            let w = img.width().saturating_sub(left.saturating_add(*right));
            let h = img.height().saturating_sub(top.saturating_add(*bottom));
            if w == 0 || h == 0 {
                return img;
            }
            imageops::crop_imm(&img, *left, *top, w, h).to_image()
        }
        AutoCrop { tolerance } => auto_crop(&img, *tolerance),
        RoundedCorners { radius } => rounded_corners(img, *radius as f32),
        Canvas { left, top, right, bottom, margin_mode, color } => canvas(&img, [*left, *top, *right, *bottom], *margin_mode, *color),
        ForceProportions { proportional_width, proportional_height, method, grow_fill_color } => {
            force_proportions(&img, *proportional_width, *proportional_height, *method, *grow_fill_color)
        }
        Skew { horizontally, vertically } => skew(&img, *horizontally, *vertically),
        // ---- Drawings
        Border { width, color } => expand(&img, *width, *color, 0.0),
        Padding { size, color } => expand(&img, *size, *color, 0.0),
        DrawBorder { border_type, size, dash_style, color, use_gradient, gradient } => {
            draw_border(&img, *border_type, *size, *dash_style, *color, use_gradient.then_some(gradient))
        }
        Background { color, padding, radius } => background(&img, Fill::Solid(*color), *padding, *radius as f32),
        BackgroundGradient { from, to, angle, padding, radius } => {
            background(&img, Fill::Gradient(*from, *to, *angle), *padding, *radius as f32)
        }
        DrawBackgroundImage { path, center, tile } => background_image(img, path, *center, *tile),
        DrawCheckerboard { size, color, color2 } => checkerboard(img, *size, *color, *color2),
        Watermark { text, color, size, anchor, margin } => watermark_text(img, text, *color, *size, *anchor, *margin),
        WatermarkImage { path, anchor, margin, opacity } => watermark_image(img, path, *anchor, *margin, *opacity),
        DrawImage { path, placement, offset_x, offset_y, size_mode, width, height, opacity, tile, auto_hide } => draw_image(
            img,
            path,
            *placement,
            (*offset_x, *offset_y),
            *size_mode,
            (*width, *height),
            *opacity,
            *tile,
            *auto_hide,
        ),
        DrawText { .. } => draw_text(img, e),
        DrawTextEx { .. } => draw_text_ex(img, e),
        DrawParticles { .. } => particles(img, e),
        // ---- Adjustments
        Alpha { value, addition } => {
            let v = finite(*value, 1.0).clamp(0.0, 10.0);
            let add = finite(*addition, 0.0).clamp(-1.0, 1.0) * 255.0;
            map_px(img, |p| p[3] = (p[3] as f32 * v + add).round().clamp(0.0, 255.0) as u8)
        }
        BlackWhite => color_matrix(img, &BLACK_WHITE),
        Brightness { value } => {
            let v = (finite(*value, 0.0).clamp(-1.0, 1.0) * 255.0) as i32;
            map_rgb(img, |c| (c as i32 + v).clamp(0, 255) as u8)
        }
        Colorize { color, strength } => {
            let s = finite(*strength, 0.5).clamp(0.0, 1.0);
            let [cr, cg, cb, _] = color.0;
            map_px(img, |p| {
                let l = luma(p) / 255.0;
                let t = [cr as f32 * l, cg as f32 * l, cb as f32 * l];
                for i in 0..3 {
                    p[i] = (p[i] as f32 * (1.0 - s) + t[i] * s).round().clamp(0.0, 255.0) as u8;
                }
            })
        }
        Contrast { value } => {
            let f = (1.0 + finite(*value, 0.0)).clamp(0.0, 10.0);
            map_rgb(img, |c| ((c as f32 - 128.0) * f + 128.0).round().clamp(0.0, 255.0) as u8)
        }
        Gamma { value } => {
            let g = finite(*value, 1.0).clamp(0.01, 10.0);
            let lut: Vec<u8> = (0..256).map(|i| ((i as f32 / 255.0).powf(1.0 / g) * 255.0).round() as u8).collect();
            map_rgb(img, |c| lut[c as usize])
        }
        Grayscale => map_px(img, |p| {
            let l = luma(p).round() as u8;
            p[0] = l;
            p[1] = l;
            p[2] = l;
        }),
        Hue { degrees } => hue_rotate(img, finite(*degrees, 0.0)),
        Invert => map_rgb(img, |c| 255 - c),
        MatrixColor { rr, rg, rb, ra, ro, gr, gg, gb, ga, go, br, bg, bb, ba, bo, ar, ag, ab, aa, ao } => {
            // Rows: output channel; columns: R, G, B, A, offset (offset in 0-1 units).
            let m = [[*rr, *rg, *rb, *ra, *ro], [*gr, *gg, *gb, *ga, *go], [*br, *bg, *bb, *ba, *bo], [*ar, *ag, *ab, *aa, *ao]];
            color_matrix(img, &m)
        }
        Polaroid => color_matrix(img, &POLAROID),
        ReplaceColor { source_color, auto_source_color, target_color, threshold } => {
            replace_color(img, *source_color, *auto_source_color, *target_color, *threshold)
        }
        Saturation { value } => {
            let f = (1.0 + finite(*value, 0.0)).clamp(0.0, 10.0);
            map_px(img, |p| {
                let l = luma(p);
                for c in &mut p[..3] {
                    *c = (l + (*c as f32 - l) * f).round().clamp(0.0, 255.0) as u8;
                }
            })
        }
        SelectiveColor { light_color, dark_color, palette_size } => selective_color(img, *light_color, *dark_color, *palette_size),
        Sepia => map_px(img, |p| {
            let (r, g, b) = (p[0] as f32, p[1] as f32, p[2] as f32);
            p[0] = (0.393 * r + 0.769 * g + 0.189 * b).min(255.0) as u8;
            p[1] = (0.349 * r + 0.686 * g + 0.168 * b).min(255.0) as u8;
            p[2] = (0.272 * r + 0.534 * g + 0.131 * b).min(255.0) as u8;
        }),
        // ---- Filters
        Blur { radius } => blur(&img, *radius),
        ColorDepth { bits_per_channel } => {
            let levels = (1u32 << (*bits_per_channel).clamp(1, 8)) - 1;
            if levels >= 255 {
                return img;
            }
            let step = 255.0 / levels as f32;
            map_rgb(img, |c| ((c as f32 / step).round() * step).round().clamp(0.0, 255.0) as u8)
        }
        EdgeDetect => convolve3(&img, [-1.0, -1.0, -1.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0], 1.0, 127.0),
        Emboss => convolve3(&img, [-1.0, 0.0, -1.0, 0.0, 4.0, 0.0, -1.0, 0.0, -1.0], 1.0, 127.0),
        GaussianBlur { radius } => gaussian_blur(&img, *radius),
        Glow { size, strength, color, use_gradient, gradient, offset_x, offset_y } => {
            glow(&img, *size, *strength, *color, use_gradient.then_some(gradient), (*offset_x, *offset_y))
        }
        MatrixConvolution { x0y0, x1y0, x2y0, x0y1, x1y1, x2y1, x0y2, x1y2, x2y2, factor, offset } => {
            let k = [*x0y0, *x1y0, *x2y0, *x0y1, *x1y1, *x2y1, *x0y2, *x1y2, *x2y2].map(|v| v as f32);
            let f = finite(*factor, 1.0);
            convolve3(&img, k, if f.abs() < 1e-6 { 1.0 } else { f }, *offset as f32)
        }
        MeanRemoval => convolve3(&img, [-1.0, -1.0, -1.0, -1.0, 9.0, -1.0, -1.0, -1.0, -1.0], 1.0, 0.0),
        Outline { size, padding, color, outline_only } => outline(&img, *size, *padding, *color, *outline_only),
        Pixelate { size, border_size, border_color } => {
            let out = pixelate(&img, *size);
            if *border_size == 0 { out } else { pixel_grid(out, *size, *border_size, *border_color) }
        }
        Reflection { percent, alpha, min_alpha, offset, skew, skew_size } => {
            reflection(&img, *percent, *alpha, *min_alpha, *offset, if *skew { *skew_size } else { 0 })
        }
        RgbSplit { red_x, red_y, green_x, green_y, blue_x, blue_y } => {
            rgb_split(&img, [(*red_x, *red_y), (*green_x, *green_y), (*blue_x, *blue_y)])
        }
        Shadow { radius, offset_x, offset_y, color } => shadow(&img, *radius, *offset_x, *offset_y, *color),
        Sharpen => convolve3(&img, [0.0, -2.0, 0.0, -2.0, 11.0, -2.0, 0.0, -2.0, 0.0], 3.0, 0.0),
        Slice { min_slice_height, max_slice_height, min_slice_shift, max_slice_shift } => {
            slice(&img, *min_slice_height, *max_slice_height, *min_slice_shift, *max_slice_shift)
        }
        Smooth => convolve3(&img, [1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0], 9.0, 0.0),
        TornEdge { depth, step, top, bottom, left, right, curved_edges } => {
            torn_edge(img, *depth, *step, [*top, *right, *bottom, *left], *curved_edges)
        }
        WaveEdge { depth, range, top, bottom, left, right } => wave_edge(img, *depth, *range, [*top, *right, *bottom, *left]),
        // ---- From ShareX's newer image editor
        AutoContrast => auto_contrast(img),
        Exposure { stops } => {
            let f = 2f32.powf(finite(*stops, 0.0).clamp(-10.0, 10.0));
            let lut: Vec<u8> = (0..256).map(|i| (srgb_to_lin(i as f32 / 255.0) * f).min(1.0)).map(|l| (lin_to_srgb(l) * 255.0).round() as u8).collect();
            map_rgb(img, |c| lut[c as usize])
        }
        Levels { input_black, input_white, gamma, output_black, output_white } => {
            let (ib, iw) = (*input_black as f32, (*input_white).max(input_black.saturating_add(1)) as f32);
            let g = finite(*gamma, 1.0).clamp(0.05, 10.0);
            let (ob, ow) = (*output_black as f32, *output_white as f32);
            let lut: Vec<u8> = (0..256)
                .map(|i| {
                    let t = ((i as f32 - ib) / (iw - ib)).clamp(0.0, 1.0).powf(1.0 / g);
                    (ob + (ow - ob) * t).round().clamp(0.0, 255.0) as u8
                })
                .collect();
            map_rgb(img, |c| lut[c as usize])
        }
        Posterize { levels } => {
            let n = (*levels).clamp(2, 256) as f32 - 1.0;
            map_rgb(img, |c| ((c as f32 / 255.0 * n).round() / n * 255.0).round() as u8)
        }
        Solarize { threshold } => {
            let t = *threshold;
            map_rgb(img, |c| if c >= t { 255 - c } else { c })
        }
        Threshold { level } => {
            let l = *level as f32;
            map_px(img, |p| {
                let v = if luma(p) >= l { 255 } else { 0 };
                p[0] = v;
                p[1] = v;
                p[2] = v;
            })
        }
        Vibrance { value } => {
            let v = finite(*value, 0.0).clamp(-1.0, 1.0);
            map_px(img, |p| {
                let (r, g, b) = (p[0] as f32, p[1] as f32, p[2] as f32);
                let mx = r.max(g).max(b);
                let avg = (r + g + b) / 3.0;
                // Boost less-saturated pixels more (vibrance), protecting saturated ones.
                let sat = if mx > 0.0 { (mx - r.min(g).min(b)) / mx } else { 0.0 };
                let k = v * (1.0 - sat) * 1.5;
                for ch in &mut p[..3] {
                    let x = *ch as f32;
                    *ch = (x + (x - avg) * k).round().clamp(0.0, 255.0) as u8;
                }
            })
        }
        TemperatureTint { temperature, tint } => {
            let t = finite(*temperature, 0.0).clamp(-100.0, 100.0) / 100.0 * 40.0;
            let n = finite(*tint, 0.0).clamp(-100.0, 100.0) / 100.0 * 40.0;
            map_px(img, |p| {
                p[0] = (p[0] as f32 + t + n * 0.5).round().clamp(0.0, 255.0) as u8;
                p[1] = (p[1] as f32 - n).round().clamp(0.0, 255.0) as u8;
                p[2] = (p[2] as f32 - t + n * 0.5).round().clamp(0.0, 255.0) as u8;
            })
        }
        ChannelSwap { red, green, blue } => {
            let idx = |c: &captare_core::effects::Channel| match c {
                captare_core::effects::Channel::Red => 0,
                captare_core::effects::Channel::Green => 1,
                captare_core::effects::Channel::Blue => 2,
                captare_core::effects::Channel::Alpha => 3,
            };
            let (r, g, b) = (idx(red), idx(green), idx(blue));
            map_px(img, |p| {
                let o = [p[r], p[g], p[b]];
                p[..3].copy_from_slice(&o);
            })
        }
        Vignette { strength, size, color } => vignette(img, finite(*strength, 0.6), finite(*size, 0.5), *color),
        AddNoise { amount, monochrome, seed } => {
            let a = finite(*amount, 0.1).clamp(0.0, 1.0) * 255.0;
            let mono = *monochrome;
            let base = *seed as u64 ^ image_seed(&img);
            let mut img = img;
            img.par_chunks_mut(4).enumerate().for_each(|(i, p)| {
                let mut rng = Rng::new(base ^ (i as u64).wrapping_mul(0x2545_F491_4F6C_DD1D));
                let mut n = || (rng.next_u32() as f32 / u32::MAX as f32 - 0.5) * 2.0 * a;
                let m = n();
                for ch in &mut p[..3] {
                    let d = if mono { m } else { n() };
                    *ch = (*ch as f32 + d).round().clamp(0.0, 255.0) as u8;
                }
            });
            img
        }
        MotionBlur { distance, angle } => motion_blur(&img, *distance, finite(*angle, 0.0)),
        WindowFrame { style, dark, title, corner_radius, shadow_size, padding } => window_frame(img, *style, *dark, title, *corner_radius, *shadow_size, *padding),
        DrawLine { x1, y1, x2, y2, width, color, dash_style } => draw_line(img, *x1, *y1, *x2, *y2, *width, *color, *dash_style),
        DrawShape { shape, x, y, width, height, stroke_width, stroke_color, fill_color, corner_radius } => {
            draw_shape(img, *shape, *x, *y, *width, *height, *stroke_width, *stroke_color, *fill_color, *corner_radius)
        }
        InnerShadow { size, color } => inner_shadow(img, (*size).min(5000) as f32, *color),
        EdgeFeather { size } => edge_feather(img, (*size).min(5000) as f32),
        GradientOverlay { from, to, angle } => gradient_overlay(img, *from, *to, finite(*angle, 0.0)),
        MedianFilter { radius } => median(&img, (*radius).clamp(1, 10)),
        UnsharpMask { radius, amount, threshold } => {
            let blurred = blur(&img, finite(*radius, 2.0).clamp(0.5, 200.0));
            let a = finite(*amount, 1.0).clamp(0.0, 5.0);
            let t = *threshold as f32;
            let mut out = img;
            out.par_chunks_mut(4).zip(blurred.par_chunks(4)).for_each(|(p, b)| {
                for c in 0..3 {
                    let d = p[c] as f32 - b[c] as f32;
                    if d.abs() >= t {
                        p[c] = (p[c] as f32 + d * a).round().clamp(0.0, 255.0) as u8;
                    }
                }
            });
            out
        }
    }
}

fn srgb_to_lin(c: f32) -> f32 {
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

fn lin_to_srgb(l: f32) -> f32 {
    if l <= 0.003_130_8 { l * 12.92 } else { 1.055 * l.powf(1.0 / 2.4) - 0.055 }
}

fn finite(v: f32, default: f32) -> f32 {
    if v.is_finite() { v } else { default }
}

fn luma(p: &[u8]) -> f32 {
    0.2126 * p[0] as f32 + 0.7152 * p[1] as f32 + 0.0722 * p[2] as f32
}

fn map_px(mut img: RgbaImage, f: impl Fn(&mut [u8]) + Sync) -> RgbaImage {
    img.par_chunks_mut(4).for_each(&f);
    img
}

fn map_rgb(img: RgbaImage, f: impl Fn(u8) -> u8 + Sync) -> RgbaImage {
    map_px(img, |p| {
        p[0] = f(p[0]);
        p[1] = f(p[1]);
        p[2] = f(p[2]);
    })
}

/// Deterministic xorshift generator (re-applying a preset gives the same output).
pub(crate) struct Rng(u64);

impl Rng {
    pub(crate) fn new(seed: u64) -> Rng {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    pub(crate) fn next_u32(&mut self) -> u32 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        (x >> 32) as u32
    }
    /// Uniform in [lo, hi] (inclusive; order-insensitive).
    pub(crate) fn range(&mut self, a: i64, b: i64) -> i64 {
        let (lo, hi) = (a.min(b), a.max(b));
        lo + (self.next_u32() as i64 % (hi - lo + 1))
    }
}

fn image_seed(img: &RgbaImage) -> u64 {
    (img.width() as u64) << 32 | img.height() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checker(w: u32, h: u32) -> RgbaImage {
        RgbaImage::from_fn(w, h, |x, y| if (x / 4 + y / 4) % 2 == 0 { Px([255, 255, 255, 255]) } else { Px([0, 0, 0, 255]) })
    }

    #[test]
    fn every_effect_runs_on_small_and_tiny_images() {
        for img in [checker(32, 24), checker(1, 1), RgbaImage::new(0, 0)] {
            for e in ImageEffect::catalog() {
                let out = apply_one(img.clone(), &e);
                if img.width() > 0 {
                    assert!(out.width() > 0 && out.height() > 0, "{} produced empty image", e.name());
                }
            }
        }
    }

    /// Every catalog effect on a transparent image and on odd shapes.
    #[test]
    fn every_effect_runs_on_transparent_and_odd_shapes() {
        for img in [RgbaImage::new(16, 16), checker(1, 300), checker(300, 1), checker(2, 2)] {
            for e in ImageEffect::catalog() {
                let out = apply_one(img.clone(), &e);
                assert!(out.width() > 0 && out.height() > 0, "{} produced empty image from {:?}", e.name(), img.dimensions());
                assert!((out.width() as u64) * (out.height() as u64) <= 100_000_000, "{} blew up {:?}", e.name(), img.dimensions());
            }
        }
    }

    /// Push every numeric parameter of every catalog effect to extremes (via serde) and
    /// check nothing panics or produces an empty/huge image.
    #[test]
    fn every_effect_clamps_extreme_parameters() {
        fn mutate(v: &serde_json::Value, extreme: f64) -> serde_json::Value {
            match v {
                serde_json::Value::Number(n) if n.is_f64() => serde_json::json!(extreme),
                serde_json::Value::Number(_) => serde_json::json!(extreme.trunc()),
                serde_json::Value::Object(m) => serde_json::Value::Object(m.iter().map(|(k, v)| (k.clone(), mutate(v, extreme))).collect()),
                serde_json::Value::Array(a) => serde_json::Value::Array(a.iter().map(|v| mutate(v, extreme)).collect()),
                other => other.clone(),
            }
        }
        let img = checker(24, 16);
        let mut tried = 0;
        for e in ImageEffect::catalog() {
            let json = serde_json::to_value(&e).unwrap();
            for extreme in [0.0, -1.0, 1.0, -1e9, 1e9, 4_294_967_295.0, 255.0, 1e30] {
                let Ok(m) = serde_json::from_value::<ImageEffect>(mutate(&json, extreme)) else { continue };
                tried += 1;
                let out = apply_one(img.clone(), &m);
                assert!(out.width() > 0 && out.height() > 0, "{} with {extreme} produced an empty image", e.name());
                assert!((out.width() as u64) * (out.height() as u64) <= 100_000_000, "{} with {extreme} produced {:?}", e.name(), out.dimensions());
            }
        }
        assert!(tried > 100, "only {tried} variants deserialized");
    }

    /// Every catalog effect on a 4000×3000 screenshot-sized image (slow: run with
    /// `cargo test -p captare-image --release -- --ignored`).
    #[test]
    #[ignore]
    fn every_effect_runs_on_large_image() {
        let img = checker(4000, 3000);
        for e in ImageEffect::catalog() {
            let t = std::time::Instant::now();
            let out = apply_one(img.clone(), &e);
            assert!(out.width() > 0 && out.height() > 0, "{}", e.name());
            eprintln!("{:<28} {:>7.1} ms -> {:?}", e.name(), t.elapsed().as_secs_f64() * 1000.0, out.dimensions());
        }
    }

    #[test]
    fn geometry_effects() {
        let img = checker(40, 20);
        assert_eq!(apply_one(img.clone(), &ImageEffect::Rotate { degrees: 90.0, upsize: true, clip: false }).dimensions(), (20, 40));
        let r = apply_one(img.clone(), &ImageEffect::Rotate { degrees: 45.0, upsize: true, clip: false });
        assert!(r.width() > 40 && r.height() > 20);
        assert_eq!(apply_one(img.clone(), &ImageEffect::Scale { percent: 50.0 }).dimensions(), (20, 10));
        assert_eq!(
            apply_one(img.clone(), &ImageEffect::Resize { width: 100, height: 100, keep_aspect: true, mode: ResizeMode::ResizeAll }).dimensions(),
            (100, 50)
        );
        assert_eq!(
            apply_one(img.clone(), &ImageEffect::Crop { left: 5, top: 5, right: 5, bottom: 5 }).dimensions(),
            (30, 10)
        );
        // Over-cropping is a no-op, not a panic.
        assert_eq!(
            apply_one(img.clone(), &ImageEffect::Crop { left: 50, top: 0, right: 0, bottom: 0 }).dimensions(),
            (40, 20)
        );
        let flipped = apply_one(img.clone(), &ImageEffect::FlipHorizontal);
        assert_eq!(flipped.get_pixel(0, 0), img.get_pixel(39, 0));
    }

    #[test]
    fn canvas_growing_effects_keep_alpha() {
        let img = RgbaImage::from_pixel(10, 10, Px([200, 0, 0, 255]));
        let s = apply_one(img.clone(), &ImageEffect::Shadow { radius: 8.0, offset_x: 2, offset_y: 4, color: Rgba([0, 0, 0, 128]) });
        assert!(s.width() > 10 && s.height() > 14);
        assert_eq!(s.get_pixel(0, 0)[3], 0, "far corner is transparent");
        let b = apply_one(img.clone(), &ImageEffect::Border { width: 3, color: Rgba::BLACK });
        assert_eq!(b.dimensions(), (16, 16));
        assert_eq!(b.get_pixel(0, 0).0, [0, 0, 0, 255]);
        assert_eq!(b.get_pixel(8, 8).0, [200, 0, 0, 255]);
        let rc = apply_one(RgbaImage::from_pixel(40, 40, Px([1, 2, 3, 255])), &ImageEffect::RoundedCorners { radius: 10 });
        assert_eq!(rc.get_pixel(0, 0)[3], 0);
        assert_eq!(rc.get_pixel(20, 20)[3], 255);
        let refl = apply_one(img.clone(), &ImageEffect::Reflection { percent: 50.0, alpha: 128, min_alpha: 0, offset: 0, skew: false, skew_size: 0 });
        assert_eq!(refl.dimensions(), (10, 15));
        let bg = apply_one(
            img.clone(),
            &ImageEffect::BackgroundGradient { from: Rgba::WHITE, to: Rgba::BLACK, angle: 0.0, padding: 5, radius: 0 },
        );
        assert_eq!(bg.dimensions(), (20, 20));
        assert!(bg.get_pixel(0, 10)[0] > bg.get_pixel(19, 10)[0], "gradient goes white→black");
        let torn = apply_one(RgbaImage::from_pixel(50, 50, Px([9, 9, 9, 255])), &ImageEffect::TornEdge { depth: 10, step: 8, top: false, right: false, left: false, bottom: true, curved_edges: false });
        assert!((0..50).any(|x| torn.get_pixel(x, 49)[3] == 0));
        assert_eq!(torn.get_pixel(25, 5)[3], 255);
    }

    #[test]
    fn color_effects() {
        let img = RgbaImage::from_pixel(4, 4, Px([100, 150, 200, 255]));
        let g = apply_one(img.clone(), &ImageEffect::Grayscale);
        let p = g.get_pixel(0, 0);
        assert!(p[0] == p[1] && p[1] == p[2]);
        assert_eq!(apply_one(img.clone(), &ImageEffect::Invert).get_pixel(0, 0).0, [155, 105, 55, 255]);
        assert_eq!(apply_one(img.clone(), &ImageEffect::Alpha { value: 0.5, addition: 0.0 }).get_pixel(0, 0)[3], 128);
        let b = apply_one(img.clone(), &ImageEffect::Brightness { value: 1.0 });
        assert_eq!(b.get_pixel(0, 0).0, [255, 255, 255, 255]);
        let h = apply_one(img.clone(), &ImageEffect::Hue { degrees: 360.0 });
        assert!(h.get_pixel(0, 0)[0].abs_diff(100) <= 1);
        let s = apply_one(img.clone(), &ImageEffect::Saturation { value: -1.0 });
        let p = s.get_pixel(0, 0);
        assert!(p[0].abs_diff(p[2]) <= 1);
    }

    #[test]
    fn auto_crop_trims_border() {
        let mut img = RgbaImage::from_pixel(20, 20, Px([255, 255, 255, 255]));
        for y in 5..10 {
            for x in 3..15 {
                img.put_pixel(x, y, Px([0, 0, 0, 255]));
            }
        }
        assert_eq!(apply_one(img, &ImageEffect::AutoCrop { tolerance: 4 }).dimensions(), (12, 5));
    }

    #[test]
    fn blur_and_pixelate() {
        let img = checker(32, 32);
        let b = blur(&img, 8.0);
        let p = b.get_pixel(16, 16);
        assert!(p[0] > 60 && p[0] < 200, "blur mixes black and white: {p:?}");
        assert_eq!(blur(&img, 0.0), img);
        assert_eq!(blur(&img, 1e9).dimensions(), (32, 32));
        let px = pixelate(&img, 8);
        assert_eq!(px.get_pixel(0, 0), px.get_pixel(7, 7));
        assert_eq!(pixelate(&img, 10_000).dimensions(), (32, 32));
        // Transparent pixels don't darken the blur.
        let mut t = RgbaImage::new(16, 16);
        t.put_pixel(8, 8, Px([255, 255, 255, 255]));
        let bt = blur(&t, 4.0);
        let c = bt.get_pixel(8, 8);
        assert!(c[3] > 0 && c[0] > 240);
    }

    fn opaque(w: u32, h: u32) -> RgbaImage {
        RgbaImage::from_fn(w, h, |x, y| Px([(x * 7 % 256) as u8, (y * 11 % 256) as u8, 128, 255]))
    }

    #[test]
    fn sharex_manipulations() {
        let i = opaque(40, 20);
        let c = apply_one(i.clone(), &ImageEffect::Canvas { left: 5, top: 0, right: 5, bottom: 10, margin_mode: CanvasMarginMode::AbsoluteSize, color: Rgba::WHITE });
        assert_eq!(c.dimensions(), (50, 30));
        let c = apply_one(i.clone(), &ImageEffect::Canvas { left: 50, top: 50, right: 0, bottom: 0, margin_mode: CanvasMarginMode::PercentageOfCanvas, color: Rgba::WHITE });
        assert_eq!(c.dimensions(), (60, 30));
        let g = apply_one(i.clone(), &ImageEffect::ForceProportions { proportional_width: 1, proportional_height: 1, method: ProportionsMethod::Grow, grow_fill_color: Rgba::BLACK });
        assert_eq!(g.dimensions(), (40, 40));
        let cr = apply_one(i.clone(), &ImageEffect::ForceProportions { proportional_width: 1, proportional_height: 1, method: ProportionsMethod::Crop, grow_fill_color: Rgba::BLACK });
        assert_eq!(cr.dimensions(), (20, 20));
        let sk = apply_one(i.clone(), &ImageEffect::Skew { horizontally: 10, vertically: -6 });
        assert_eq!(sk.dimensions(), (50, 26));
        let r = apply_one(i.clone(), &ImageEffect::Rotate { degrees: 30.0, upsize: false, clip: true });
        assert_eq!(r.dimensions(), (40, 20));
        let r = apply_one(i.clone(), &ImageEffect::Rotate { degrees: 30.0, upsize: false, clip: false });
        assert_eq!(r.dimensions(), (40, 20));
        let small = apply_one(i.clone(), &ImageEffect::Resize { width: 100, height: 0, keep_aspect: true, mode: ResizeMode::ResizeIfBigger });
        assert_eq!(small.dimensions(), (40, 20), "ResizeIfBigger does not enlarge");
    }

    #[test]
    fn sharex_drawings() {
        let i = opaque(30, 30);
        let b = apply_one(i.clone(), &ImageEffect::DrawBorder { border_type: BorderType::Outside, size: 3, dash_style: DashStyle::Dash, color: Rgba::BLACK, use_gradient: false, gradient: Gradient::default() });
        assert_eq!(b.dimensions(), (36, 36));
        let b = apply_one(i.clone(), &ImageEffect::DrawBorder { border_type: BorderType::Inside, size: 3, dash_style: DashStyle::Solid, color: Rgba::BLACK, use_gradient: true, gradient: Gradient::default() });
        assert_eq!(b.dimensions(), (30, 30));
        assert_ne!(b.get_pixel(1, 15), i.get_pixel(1, 15));
        let t = RgbaImage::new(20, 20);
        let cb = apply_one(t, &ImageEffect::DrawCheckerboard { size: 5, color: Rgba::BLACK, color2: Rgba::WHITE });
        assert_eq!(cb.get_pixel(0, 0).0, [0, 0, 0, 255]);
        assert_eq!(cb.get_pixel(5, 0).0, [255, 255, 255, 255]);
        let mut parts = ImageEffect::catalog().into_iter().find(|e| matches!(e, ImageEffect::DrawParticles { .. })).unwrap();
        parts.set_param("count", serde_json::json!(50));
        parts.set_param("color", serde_json::json!("#ff0000"));
        let white = RgbaImage::from_pixel(80, 80, Px([255, 255, 255, 255]));
        let p = apply_one(white.clone(), &parts);
        assert!(p.pixels().any(|q| q[1] < 200), "particles drawn");
        assert_eq!(apply_one(white.clone(), &parts), p, "deterministic");
        // Missing files never panic.
        assert_eq!(apply_one(white.clone(), &ImageEffect::DrawBackgroundImage { path: "/nonexistent.png".into(), center: true, tile: false }), white);
    }

    #[test]
    fn sharex_adjustments() {
        let i = RgbaImage::from_pixel(4, 4, Px([100, 150, 200, 255]));
        let id = ImageEffect::catalog().into_iter().find(|e| matches!(e, ImageEffect::MatrixColor { .. })).unwrap();
        assert_eq!(apply_one(i.clone(), &id), i, "identity matrix");
        let pol = apply_one(i.clone(), &ImageEffect::Polaroid);
        assert_ne!(pol, i);
        let bw = apply_one(i.clone(), &ImageEffect::BlackWhite);
        let q = bw.get_pixel(0, 0);
        assert!(q[0] == q[1] && q[1] == q[2]);
        let rc = apply_one(i.clone(), &ImageEffect::ReplaceColor { source_color: Rgba([100, 150, 200, 255]), auto_source_color: false, target_color: Rgba::BLACK, threshold: 0 });
        assert_eq!(rc.get_pixel(0, 0).0, [0, 0, 0, 255]);
        let rc = apply_one(i.clone(), &ImageEffect::ReplaceColor { source_color: Rgba::WHITE, auto_source_color: true, target_color: Rgba::TRANSPARENT, threshold: 10 });
        assert_eq!(rc.get_pixel(2, 2)[3], 0);
        let sc = apply_one(i.clone(), &ImageEffect::SelectiveColor { light_color: Rgba::WHITE, dark_color: Rgba::BLACK, palette_size: 2 });
        assert!(matches!(sc.get_pixel(0, 0).0, [255, 255, 255, 255] | [0, 0, 0, 255]));
        let a = apply_one(i.clone(), &ImageEffect::Alpha { value: 0.0, addition: 0.5 });
        assert_eq!(a.get_pixel(0, 0)[3], 128);
    }

    #[test]
    fn sharex_filters() {
        let i = opaque(32, 32);
        let cd = apply_one(i.clone(), &ImageEffect::ColorDepth { bits_per_channel: 1 });
        assert!(cd.pixels().all(|p| p[0] == 0 || p[0] == 255));
        let gb = apply_one(checker(32, 32), &ImageEffect::GaussianBlur { radius: 6 });
        let p = gb.get_pixel(16, 16);
        assert!(p[0] > 40 && p[0] < 215, "{p:?}");
        let mut shape = RgbaImage::new(30, 30);
        for y in 10..20 {
            for x in 10..20 {
                shape.put_pixel(x, y, Px([255, 0, 0, 255]));
            }
        }
        let o = apply_one(shape.clone(), &ImageEffect::Outline { size: 2, padding: 1, color: Rgba::BLACK, outline_only: true });
        assert_eq!(o.get_pixel(15, 15)[3], 0, "outline only: interior empty");
        assert!(o.get_pixel(15, 7)[3] > 0, "ring outside the shape");
        let g = apply_one(shape.clone(), &ImageEffect::Glow { size: 5, strength: 1.0, color: Rgba::WHITE, use_gradient: false, gradient: Gradient::default(), offset_x: 3, offset_y: 0 });
        assert_eq!(g.dimensions(), (43, 40));
        let s = apply_one(i.clone(), &ImageEffect::RgbSplit { red_x: -2, red_y: 0, green_x: 0, green_y: 0, blue_x: 2, blue_y: 0 });
        assert_eq!(s.get_pixel(10, 10)[0], i.get_pixel(12, 10)[0]);
        assert_eq!(s.get_pixel(10, 10)[2], i.get_pixel(8, 10)[2]);
        let sl = apply_one(i.clone(), &ImageEffect::Slice { min_slice_height: 4, max_slice_height: 8, min_slice_shift: 1, max_slice_shift: 4 });
        assert_eq!(sl.dimensions(), (32, 32));
        let we = apply_one(i.clone(), &ImageEffect::WaveEdge { depth: 4, range: 8, top: true, bottom: true, left: true, right: true });
        assert_eq!(we.get_pixel(0, 0)[3], 0);
        assert_eq!(we.get_pixel(16, 16)[3], 255);
        let te = apply_one(opaque(80, 80), &ImageEffect::TornEdge { depth: 8, step: 10, top: true, bottom: true, left: true, right: true, curved_edges: true });
        assert_eq!(te.get_pixel(40, 40)[3], 255);
        assert!((0..80).any(|x| te.get_pixel(x, 0)[3] < 255));
        let px = apply_one(i.clone(), &ImageEffect::Pixelate { size: 8, border_size: 1, border_color: Rgba::BLACK });
        assert_eq!(px.get_pixel(0, 0).0, [0, 0, 0, 255]);
        let refl = apply_one(i.clone(), &ImageEffect::Reflection { percent: 50.0, alpha: 255, min_alpha: 0, offset: 4, skew: true, skew_size: 10 });
        assert_eq!(refl.dimensions(), (42, 52));
        let mc = apply_one(i.clone(), &ImageEffect::MatrixConvolution { x0y0: 0, x1y0: 0, x2y0: 0, x0y1: 0, x1y1: 1, x2y1: 0, x0y2: 0, x1y2: 0, x2y2: 0, factor: 1.0, offset: 0 });
        assert_eq!(mc, i, "identity kernel");
        for e in [ImageEffect::MeanRemoval, ImageEffect::Smooth, ImageEffect::EdgeDetect, ImageEffect::Emboss, ImageEffect::Sharpen] {
            assert_eq!(apply_one(i.clone(), &e).dimensions(), (32, 32));
        }
    }

    #[test]
    fn extreme_params_do_not_panic() {
        let i = opaque(16, 16);
        for mut e in ImageEffect::catalog() {
            for p in e.params() {
                let v = match p.kind {
                    captare_core::effects::ParamKind::Int { max, .. } => serde_json::json!(max),
                    captare_core::effects::ParamKind::Float { max, .. } => serde_json::json!(max),
                    _ => continue,
                };
                e.set_param(p.key, v);
            }
            let _ = apply_one(i.clone(), &e);
            let _ = apply_one(RgbaImage::new(1, 1), &e);
        }
    }

    #[test]
    fn newer_editor_effects() {
        use captare_core::effects::Channel;
        let i = opaque(24, 24);
        let p = apply_one(i.clone(), &ImageEffect::Posterize { levels: 2 });
        assert!(p.pixels().all(|q| q[0] == 0 || q[0] == 255));
        let t = apply_one(i.clone(), &ImageEffect::Threshold { level: 128 });
        assert!(t.pixels().all(|q| q[0] == q[1] && (q[0] == 0 || q[0] == 255)));
        let id = apply_one(i.clone(), &ImageEffect::Levels { input_black: 0, input_white: 255, gamma: 1.0, output_black: 0, output_white: 255 });
        assert_eq!(id, i);
        let sw = apply_one(i.clone(), &ImageEffect::ChannelSwap { red: Channel::Blue, green: Channel::Green, blue: Channel::Red });
        assert_eq!(sw.get_pixel(3, 4)[0], i.get_pixel(3, 4)[2]);
        let ex = apply_one(i.clone(), &ImageEffect::Exposure { stops: 0.0 });
        assert!(ex.pixels().zip(i.pixels()).all(|(a, b)| a[0].abs_diff(b[0]) <= 1));
        assert!(apply_one(i.clone(), &ImageEffect::Exposure { stops: 1.0 }).get_pixel(5, 5)[2] > i.get_pixel(5, 5)[2]);
        let low = RgbaImage::from_fn(10, 10, |x, _| Px([100 + x as u8 * 5, 100, 100, 255]));
        let ac = apply_one(low.clone(), &ImageEffect::AutoContrast);
        assert!(ac.get_pixel(9, 0)[0] > 240 && ac.get_pixel(0, 0)[0] < 15);
        let white = RgbaImage::from_pixel(40, 40, Px([255, 255, 255, 255]));
        let v = apply_one(white.clone(), &ImageEffect::Vignette { strength: 1.0, size: 0.3, color: Rgba::BLACK });
        assert!(v.get_pixel(0, 0)[0] < 60 && v.get_pixel(20, 20)[0] == 255);
        for (x, y) in [(39, 0), (0, 39), (39, 39)] {
            assert!(v.get_pixel(x, y)[0] < 60, "corner {x},{y}: {:?}", v.get_pixel(x, y));
        }
        let wide = apply_one(RgbaImage::from_pixel(80, 30, Px([255, 255, 255, 255])), &ImageEffect::Vignette { strength: 1.0, size: 0.3, color: Rgba::BLACK });
        for (x, y) in [(0, 0), (79, 0), (0, 29), (79, 29)] {
            assert!(wide.get_pixel(x, y)[0] < 90, "wide corner {x},{y}: {:?}", wide.get_pixel(x, y));
        }
        let n1 = apply_one(i.clone(), &ImageEffect::AddNoise { amount: 0.3, monochrome: false, seed: 3 });
        assert_ne!(n1, i);
        assert_eq!(n1, apply_one(i.clone(), &ImageEffect::AddNoise { amount: 0.3, monochrome: false, seed: 3 }));
        assert_eq!(apply_one(white.clone(), &ImageEffect::MedianFilter { radius: 2 }), white);
        assert_eq!(apply_one(i.clone(), &ImageEffect::UnsharpMask { radius: 2.0, amount: 0.0, threshold: 0 }), i);
        assert_eq!(apply_one(i.clone(), &ImageEffect::MotionBlur { distance: 6, angle: 45.0 }).dimensions(), (24, 24));
        let s = apply_one(white, &ImageEffect::Solarize { threshold: 128 });
        assert_eq!(s.get_pixel(0, 0)[0], 0);
    }
}

#[cfg(test)]
mod param_tests;
