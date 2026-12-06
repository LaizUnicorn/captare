//! Screenshot framing: a window title bar around the image, inner shadow, feathered
//! edges and a gradient overlay (ShareX.ImageEditor's frame and overlay effects).

use super::*;
use captare_core::effects::FrameStyle;

/// The image as a window's content under a title bar (macOS traffic lights or the
/// Windows 11 caption buttons), with rounded corners all round.
pub(super) fn window_frame(img: RgbaImage, style: FrameStyle, dark: bool) -> RgbaImage {
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return img;
    }
    // The bar grows a little with big images so it does not look like a thin strip.
    let bar = ((w as f32 / 40.0).clamp(28.0, 48.0)).round() as u32;
    let s = bar as f32 / 32.0;
    let bar_color = match (style, dark) {
        (FrameStyle::Mac, false) => Px([0xe8, 0xe8, 0xea, 255]),
        (FrameStyle::Mac, true) => Px([0x2c, 0x2c, 0x2e, 255]),
        (FrameStyle::Windows, false) => Px([0xf3, 0xf3, 0xf3, 255]),
        (FrameStyle::Windows, true) => Px([0x20, 0x20, 0x20, 255]),
    };
    let mut out = RgbaImage::from_pixel(w, h + bar, bar_color);
    imageops::replace(&mut out, &img, 0, bar as i64);
    let Some(mut pm) = to_pixmap(&out) else { return out };
    let cy = bar as f32 / 2.0;
    match style {
        FrameStyle::Mac => {
            for (i, c) in [Rgba([0xff, 0x5f, 0x57, 255]), Rgba([0xfe, 0xbc, 0x2e, 255]), Rgba([0x28, 0xc8, 0x40, 255])].into_iter().enumerate() {
                let mut paint = Paint::default();
                paint.set_color(skia_color(c));
                paint.anti_alias = true;
                if let Some(p) = PathBuilder::from_circle(18.0 * s + i as f32 * 20.0 * s, cy, 6.0 * s) {
                    pm.fill_path(&p, &paint, FillRule::Winding, Transform::identity(), None);
                }
            }
        }
        FrameStyle::Windows => {
            let ink = if dark { Rgba([0xff, 0xff, 0xff, 230]) } else { Rgba([0x1a, 0x1a, 0x1a, 230]) };
            let mut paint = Paint::default();
            paint.set_color(skia_color(ink));
            paint.anti_alias = true;
            let stroke = Stroke { width: 1.0 * s.max(1.0), ..Default::default() };
            let g = 5.0 * s; // half a glyph
            let button = 46.0 * s;
            let right = w as f32;
            // Close, maximize, minimize from the right.
            let (xc, xm, xn) = (right - button / 2.0, right - button * 1.5, right - button * 2.5);
            let mut pb = PathBuilder::new();
            pb.move_to(xc - g, cy - g);
            pb.line_to(xc + g, cy + g);
            pb.move_to(xc + g, cy - g);
            pb.line_to(xc - g, cy + g);
            pb.move_to(xn - g, cy);
            pb.line_to(xn + g, cy);
            if let Some(r) = tiny_skia::Rect::from_xywh(xm - g, cy - g, 2.0 * g, 2.0 * g) {
                pb.push_rect(r);
            }
            if let Some(p) = pb.finish() {
                pm.stroke_path(&p, &paint, &stroke, Transform::identity(), None);
            }
        }
    }
    rounded_corners(from_pixmap(&pm), (8.0 * s).round())
}

/// Distance of (x, y) to the nearest edge.
fn edge_distance(x: u32, y: u32, w: u32, h: u32) -> f32 {
    x.min(y).min(w - 1 - x).min(h - 1 - y) as f32
}

/// A shadow falling inward from every edge.
pub(super) fn inner_shadow(img: RgbaImage, size: f32, color: Rgba) -> RgbaImage {
    let (w, h) = img.dimensions();
    let size = size.max(1.0);
    let strength = color.0[3] as f32 / 255.0;
    let mut out = img;
    out.par_chunks_mut(4).enumerate().for_each(|(i, p)| {
        let (x, y) = ((i as u32) % w, (i as u32) / w);
        let d = edge_distance(x, y, w, h);
        if d < size {
            let a = (1.0 - d / size).powi(2) * strength;
            for c in 0..3 {
                p[c] = (p[c] as f32 * (1.0 - a) + color.0[c] as f32 * a).round() as u8;
            }
        }
    });
    out
}

/// The edges fade out to transparent over `size` pixels.
pub(super) fn edge_feather(img: RgbaImage, size: f32) -> RgbaImage {
    let (w, h) = img.dimensions();
    let size = size.max(1.0);
    let mut out = img;
    out.par_chunks_mut(4).enumerate().for_each(|(i, p)| {
        let (x, y) = ((i as u32) % w, (i as u32) / w);
        let t = (edge_distance(x, y, w, h) / size).min(1.0);
        let k = t * t * (3.0 - 2.0 * t);
        p[3] = (p[3] as f32 * k).round() as u8;
    });
    out
}

/// A linear gradient laid over the image (its colours' alpha sets how strongly).
pub(super) fn gradient_overlay(img: RgbaImage, from: Rgba, to: Rgba, angle: f32) -> RgbaImage {
    let (w, h) = img.dimensions();
    let (dx, dy) = (angle.to_radians().cos(), angle.to_radians().sin());
    // Project the corners to find the gradient's extent along the direction.
    let proj = |x: f32, y: f32| x * dx + y * dy;
    let corners = [proj(0.0, 0.0), proj(w as f32, 0.0), proj(0.0, h as f32), proj(w as f32, h as f32)];
    let lo = corners.iter().cloned().fold(f32::MAX, f32::min);
    let hi = corners.iter().cloned().fold(f32::MIN, f32::max);
    let span = (hi - lo).max(1.0);
    let mut out = img;
    out.par_chunks_mut(4).enumerate().for_each(|(i, p)| {
        let (x, y) = (((i as u32) % w) as f32 + 0.5, ((i as u32) / w) as f32 + 0.5);
        let t = ((proj(x, y) - lo) / span).clamp(0.0, 1.0);
        let lerp = |a: u8, b: u8| a as f32 + (b as f32 - a as f32) * t;
        let a = lerp(from.0[3], to.0[3]) / 255.0;
        for c in 0..3 {
            p[c] = (p[c] as f32 * (1.0 - a) + lerp(from.0[c], to.0[c]) * a).round() as u8;
        }
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn framing_effects() {
        let img = RgbaImage::from_pixel(200, 100, Px([255, 255, 255, 255]));
        let f = window_frame(img.clone(), FrameStyle::Mac, false);
        assert!(f.height() > 100 && f.width() == 200);
        assert_eq!(f.get_pixel(0, 0)[3], 0, "rounded corner");
        assert_eq!(*f.get_pixel(100, f.height() - 20), Px([255, 255, 255, 255]), "content kept");
        let w = window_frame(img.clone(), FrameStyle::Windows, true);
        assert_eq!(w.dimensions(), f.dimensions());

        let s = inner_shadow(img.clone(), 10.0, Rgba([0, 0, 0, 255]));
        assert!(s.get_pixel(0, 50)[0] < 10 && s.get_pixel(100, 50)[0] == 255);
        let e = edge_feather(img.clone(), 10.0);
        assert_eq!(e.get_pixel(0, 50)[3], 0);
        assert_eq!(e.get_pixel(100, 50)[3], 255);
        let g = gradient_overlay(img, Rgba([255, 0, 0, 255]), Rgba([0, 0, 255, 255]), 0.0);
        assert!(g.get_pixel(1, 50)[0] > 240 && g.get_pixel(198, 50)[2] > 240);
    }
}
