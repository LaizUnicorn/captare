//! Low-level painting helpers: dimming, the animated selection border, selection
//! handles and the magnifier.

use super::*;

pub(super) fn mag_origin(cur: Point<Pixels>, mag: f32, mon: Rect) -> (f32, f32) {
    let cx: f32 = cur.x.into();
    let cy: f32 = cur.y.into();
    let mut x = cx + 24.0;
    let mut y = cy + 24.0;
    if x + mag > mon.w as f32 - 4.0 {
        x = cx - 24.0 - mag;
    }
    if y + mag + 34.0 > mon.h as f32 - 4.0 {
        y = cy - 24.0 - mag - 34.0;
    }
    (x.max(2.0), y.max(2.0))
}

pub(super) fn paint_dim(window: &mut Window, bounds: Bounds<Pixels>, clear: &[Bounds<Pixels>], dim: Rgba, none: bool) {
    if none {
        return;
    }
    if clear.is_empty() {
        window.paint_quad(fill(bounds, dim));
        return;
    }
    // Dim the four bands around the holes' union bounding box.
    let hole = clear.iter().skip(1).fold(clear[0], |a, b| a.union(b));
    let hole = hole.intersect(&bounds);
    let (l, t) = (hole.origin.x, hole.origin.y);
    let (r, b) = (hole.origin.x + hole.size.width, hole.origin.y + hole.size.height);
    let (bl, bt) = (bounds.origin.x, bounds.origin.y);
    let (br, bb) = (bounds.origin.x + bounds.size.width, bounds.origin.y + bounds.size.height);
    if hole.size.width <= px(0.0) || hole.size.height <= px(0.0) {
        window.paint_quad(fill(bounds, dim));
        return;
    }
    window.paint_quad(fill(Bounds::from_corners(point(bl, bt), point(br, t)), dim));
    window.paint_quad(fill(Bounds::from_corners(point(bl, b), point(br, bb)), dim));
    window.paint_quad(fill(Bounds::from_corners(point(bl, t), point(l, b)), dim));
    window.paint_quad(fill(Bounds::from_corners(point(r, t), point(br, b)), dim));
}

pub(super) fn paint_handles(window: &mut Window, s: Bounds<Pixels>, accent: Rgba) {
    let (l, t) = (s.origin.x, s.origin.y);
    let (r, b) = (l + s.size.width, t + s.size.height);
    let (mx, my) = (l + s.size.width / 2.0, t + s.size.height / 2.0);
    for p in [point(l, t), point(r, t), point(l, b), point(r, b), point(mx, t), point(mx, b), point(l, my), point(r, my)] {
        let hb = Bounds::centered_at(p, size(px(9.0), px(9.0)));
        window.paint_quad(fill(hb, gpui::rgb(0xffffff)).corner_radii(px(4.5)).border_widths(px(2.0)).border_color(accent));
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn paint_magnifier(window: &mut Window, bounds: Bounds<Pixels>, cur: Point<Pixels>, pixels: &[Option<[u8; 4]>], n: u32, zoom: u32, accent: Rgba, circle: bool) {
    let cell = zoom as f32;
    let total = n as f32 * cell;
    let mon = Rect::new(0, 0, f32::from(bounds.size.width) as i32, f32::from(bounds.size.height) as i32);
    let (ox, oy) = mag_origin(cur, total, mon);
    let frame = Bounds::new(point(px(ox), px(oy)), size(px(total), px(total)));
    let radius = total / 2.0;
    let (cxm, cym) = (ox + radius, oy + radius);
    let frame_radius = if circle { radius + 2.0 } else { 6.0 };
    window.paint_quad(fill(frame.dilate(px(2.0)), gpui::rgb(0x000000)).corner_radii(px(frame_radius)));
    for (i, p) in pixels.iter().enumerate() {
        let x = (i as u32 % n) as f32 * cell;
        let y = (i as u32 / n) as f32 * cell;
        let c = p.map(|c| gpui::rgb(u32::from_be_bytes([0, c[0], c[1], c[2]]))).unwrap_or(gpui::rgb(0x202020));
        let mut q = Bounds::new(point(px(ox + x), px(oy + y)), size(px(cell), px(cell)));
        if circle {
            // Clip cells to the circle: skip cells fully outside, trim edge cells to a chord.
            let (qx0, qx1) = (ox + x, ox + x + cell);
            let yc = (oy + y + cell / 2.0) - cym;
            if yc.abs() >= radius {
                continue;
            }
            let half = (radius * radius - yc * yc).sqrt();
            let (lx, rx) = (cxm - half, cxm + half);
            let (a, b) = (qx0.max(lx), qx1.min(rx));
            if b <= a {
                continue;
            }
            q = Bounds::new(point(px(a), px(oy + y)), size(px(b - a), px(cell)));
        }
        window.paint_quad(fill(q, c));
    }
    // Pixel grid.
    if cell >= 6.0 {
        let g = Rgba::new(0.0, 0.0, 0.0, 0.18);
        for i in 1..n {
            let o = i as f32 * cell;
            if circle {
                let d = (o - radius).abs();
                if d >= radius {
                    continue;
                }
                let half = (radius * radius - d * d).sqrt();
                window.paint_quad(fill(Bounds::new(point(px(ox + o), px(cym - half)), size(px(1.0), px(half * 2.0))), g));
                window.paint_quad(fill(Bounds::new(point(px(cxm - half), px(oy + o)), size(px(half * 2.0), px(1.0))), g));
            } else {
                window.paint_quad(fill(Bounds::new(point(px(ox + o), px(oy)), size(px(1.0), px(total))), g));
                window.paint_quad(fill(Bounds::new(point(px(ox), px(oy + o)), size(px(total), px(1.0))), g));
            }
        }
    }
    let c = (n / 2) as f32 * cell;
    window.paint_quad(crate::ui::widgets::outline(Bounds::new(point(px(ox + c), px(oy + c)), size(px(cell), px(cell))), gpui::rgb(0xffffff), gpui::BorderStyle::Solid));
    window.paint_quad(crate::ui::widgets::outline(frame, accent, gpui::BorderStyle::Solid).corner_radii(px(if circle { radius } else { 4.0 })));
}

/// Length of one dash plus its gap, in logical pixels.
const ANT_PERIOD: f32 = 12.0;
const ANT_DASH: f32 = 6.0;

/// ShareX-style "marching ants" border: a dark line under white dashes that crawl
/// clockwise around `r` as `phase` (in pixels) grows.
pub(super) fn paint_marching_ants(window: &mut Window, r: Bounds<Pixels>, phase: f32, accent: Rgba) {
    let (x0, y0) = (f32::from(r.origin.x), f32::from(r.origin.y));
    let (w, h) = (f32::from(r.size.width), f32::from(r.size.height));
    if w < 1.0 || h < 1.0 {
        return;
    }
    window.paint_quad(crate::ui::widgets::outline(r, with_alpha(gpui::rgb(0x000000), 0.75), gpui::BorderStyle::Solid));
    let dash = with_alpha(gpui::rgb(0xffffff), 0.95);
    // Walk the perimeter (top → right → bottom → left) and emit dash segments.
    let perimeter = 2.0 * (w + h);
    let mut d = -(phase.rem_euclid(ANT_PERIOD));
    while d < perimeter {
        let (a, b) = (d.max(0.0), (d + ANT_DASH).min(perimeter));
        if b > a {
            for (sa, sb, edge) in split_perimeter(a, b, w, h) {
                let q = match edge {
                    0 => Bounds::new(point(px(x0 + sa), px(y0)), size(px(sb - sa), px(1.0))),
                    1 => Bounds::new(point(px(x0 + w - 1.0), px(y0 + sa)), size(px(1.0), px(sb - sa))),
                    2 => Bounds::new(point(px(x0 + w - sb), px(y0 + h - 1.0)), size(px(sb - sa), px(1.0))),
                    _ => Bounds::new(point(px(x0), px(y0 + h - sb)), size(px(1.0), px(sb - sa))),
                };
                window.paint_quad(fill(q, dash));
            }
        }
        d += ANT_PERIOD;
    }
    // A faint accent glow keeps the selection recognizable on white backgrounds.
    window.paint_quad(crate::ui::widgets::outline(r.dilate(px(1.0)), with_alpha(accent, 0.35), gpui::BorderStyle::Solid));
}

/// Split the perimeter span `[a, b)` into per-edge spans `(start, end, edge)`, where
/// each start/end is measured from that edge's own starting corner.
fn split_perimeter(a: f32, b: f32, w: f32, h: f32) -> impl Iterator<Item = (f32, f32, u8)> {
    let edges = [(0.0, w), (w, w + h), (w + h, 2.0 * w + h), (2.0 * w + h, 2.0 * (w + h))];
    edges.into_iter().enumerate().filter_map(move |(i, (e0, e1))| {
        let (s, t) = (a.max(e0), b.min(e1));
        (t > s).then_some((s - e0, t - e0, i as u8))
    })
}

/// Ease-out cubic for 0..=1.
pub(super) fn ease_out(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn perimeter_spans_cover_corners() {
        // 10×5 box: a span crossing the top-right corner splits into top + right.
        let v: Vec<_> = split_perimeter(8.0, 12.0, 10.0, 5.0).collect();
        assert_eq!(v, vec![(8.0, 10.0, 0), (0.0, 2.0, 1)]);
        let total: f32 = split_perimeter(0.0, 30.0, 10.0, 5.0).map(|(a, b, _)| b - a).sum();
        assert_eq!(total, 30.0);
    }

    #[test]
    fn easing_is_clamped() {
        assert_eq!(ease_out(-1.0), 0.0);
        assert_eq!(ease_out(2.0), 1.0);
        assert!(ease_out(0.5) > 0.5);
    }
}
