//! Low-level painting helpers: dimming, the animated selection border, selection
//! handles and the magnifier.

use super::*;

pub(super) fn mag_origin(cur: Point<Pixels>, mag: f32, view: gpui::Size<Pixels>) -> (f32, f32) {
    let cx: f32 = cur.x.into();
    let cy: f32 = cur.y.into();
    let mut x = cx + 24.0;
    let mut y = cy + 24.0;
    if x + mag > f32::from(view.width) - 4.0 {
        x = cx - 24.0 - mag;
    }
    if y + mag + 34.0 > f32::from(view.height) - 4.0 {
        y = cy - 24.0 - mag - 34.0;
    }
    // Kept on this monitor (as ShareX keeps it on the pointer's screen) when it is too
    // small for the magnifier on either side of the pointer.
    let (w, h) = (f32::from(view.width), f32::from(view.height));
    (x.min(w - mag - 2.0).max(2.0), y.min(h - mag - 34.0 - 2.0).max(2.0))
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
    let (ox, oy) = mag_origin(cur, total, bounds.size);
    // On whole pixels, so neighbouring cells meet without a seam.
    let (ox, oy) = (ox.round(), oy.round());
    let frame = Bounds::new(point(px(ox), px(oy)), size(px(total), px(total)));
    let radius = total / 2.0;
    let (cxm, cym) = (ox + radius, oy + radius);
    if circle {
        // ShareX's round magnifier: a white ring around the pixels...
        window.paint_quad(fill(frame.dilate(px(1.0)), gpui::rgb(0xffffff)).corner_radii(px(radius + 1.0)));
        // ...with black under the pixels themselves, as the square one has: on a scaled
        // display cells land on fractions of a pixel and can leave hairlines between them,
        // and white showing through those flickered in the outer rings as it moved.
        window.paint_quad(fill(frame, gpui::rgb(0x000000)).corner_radii(px(radius)));
    } else {
        window.paint_quad(fill(frame.dilate(px(2.0)), gpui::rgb(0x000000)).corner_radii(px(6.0)));
    }
    for (i, p) in pixels.iter().enumerate() {
        let x = ox + (i as u32 % n) as f32 * cell;
        let y = oy + (i as u32 / n) as f32 * cell;
        let c = p.map(|c| gpui::rgb(u32::from_be_bytes([0, c[0], c[1], c[2]]))).unwrap_or(gpui::rgb(0x202020));
        let q = Bounds::new(point(px(x), px(y)), size(px(cell), px(cell)));
        if circle {
            // The round magnifier ends exactly on its circle, as ShareX's does: cells across
            // the edge are cut along the curve (no square corners outside the border).
            let corners = [(x, y), (x + cell, y), (x, y + cell), (x + cell, y + cell)];
            let inside = |(px_, py_): (f32, f32)| (px_ - cxm).hypot(py_ - cym) <= radius;
            if !corners.into_iter().all(inside) {
                let near = (x.max(cxm.min(x + cell)) - cxm).hypot(y.max(cym.min(y + cell)) - cym);
                if near >= radius {
                    continue;
                }
                let poly = edge_cell(x, y, cell, (cxm, cym), radius);
                if poly.len() >= 3 {
                    let mut pb = PathBuilder::fill();
                    pb.move_to(point(px(poly[0].0), px(poly[0].1)));
                    for &(a, b) in &poly[1..] {
                        pb.line_to(point(px(a), px(b)));
                    }
                    pb.close();
                    if let Ok(path) = pb.build() {
                        window.paint_path(path, c);
                    }
                }
                continue;
            }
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
    if circle {
        // ...and a thin black one on their edge.
        window.paint_quad(crate::ui::widgets::outline(frame, gpui::rgb(0x000000), gpui::BorderStyle::Solid).corner_radii(px(radius)));
    } else {
        window.paint_quad(crate::ui::widgets::outline(frame, accent, gpui::BorderStyle::Solid).corner_radii(px(4.0)));
    }
}

/// The cell at `(x, y)` cut along the circle, grown into its neighbours first. Each cut
/// cell is a smoothed shape, so two that only touched left a hairline between them, and
/// the white ring behind shimmered through it as the magnifier moved; overlapping by a
/// fraction of a pixel closes it while the outer edge still ends on the circle.
fn edge_cell(x: f32, y: f32, cell: f32, c: (f32, f32), r: f32) -> Vec<(f32, f32)> {
    let e = (cell * 0.25).min(1.0);
    let (x0, y0, x1, y1) = (x - e, y - e, x + cell + e, y + cell + e);
    clip_to_disc(&[(x0, y0), (x1, y0), (x1, y1), (x0, y1)], c, r)
}

/// The part of the convex polygon `poly` inside the circle at `c` with radius `r` (the
/// circle as a 128-sided polygon; clipped edge by edge, Sutherland-Hodgman).
fn clip_to_disc(poly: &[(f32, f32)], c: (f32, f32), r: f32) -> Vec<(f32, f32)> {
    const SIDES: usize = 128;
    let at = |k: usize| {
        let a = k as f32 / SIDES as f32 * std::f32::consts::TAU;
        (c.0 + r * a.cos(), c.1 + r * a.sin())
    };
    let mut out = poly.to_vec();
    for k in 0..SIDES {
        if out.is_empty() {
            break;
        }
        let (a, b) = (at(k), at(k + 1));
        // Inside: on the circle's side of the edge a→b (the centre's side).
        let side = |p: (f32, f32)| (b.0 - a.0) * (p.1 - a.1) - (b.1 - a.1) * (p.0 - a.0);
        let keep = side(c).signum();
        let input = std::mem::take(&mut out);
        for (i, &p) in input.iter().enumerate() {
            let q = input[(i + 1) % input.len()];
            let (sp, sq) = (side(p) * keep, side(q) * keep);
            if sp >= 0.0 {
                out.push(p);
            }
            if (sp >= 0.0) != (sq >= 0.0) {
                let t = sp / (sp - sq);
                out.push((p.0 + (q.0 - p.0) * t, p.1 + (q.1 - p.1) * t));
            }
        }
    }
    out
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
    fn cells_are_cut_along_the_circle() {
        let area = |p: &[(f32, f32)]| (0..p.len()).map(|i| p[i].0 * p[(i + 1) % p.len()].1 - p[(i + 1) % p.len()].0 * p[i].1).sum::<f32>().abs() / 2.0;
        // A cell well inside stays whole; one outside goes; one across the edge is cut.
        let cell = |x: f32, y: f32| [(x, y), (x + 10.0, y), (x + 10.0, y + 10.0), (x, y + 10.0)];
        assert!((area(&clip_to_disc(&cell(-5.0, -5.0), (0.0, 0.0), 50.0)) - 100.0).abs() < 0.01);
        assert!(clip_to_disc(&cell(60.0, 60.0), (0.0, 0.0), 50.0).len() < 3);
        let cut = clip_to_disc(&cell(30.0, 30.0), (0.0, 0.0), 50.0);
        assert!(area(&cut) > 1.0 && area(&cut) < 100.0);
        // Nothing of it outside the circle.
        assert!(cut.iter().all(|p| p.0.hypot(p.1) <= 50.01));
    }

    #[test]
    fn cut_cells_overlap_so_nothing_shows_between_them() {
        // Inside a convex polygon (either winding), with a margin.
        let inside = |p: &[(f32, f32)], q: (f32, f32), m: f32| {
            let s: Vec<f32> = (0..p.len())
                .map(|i| {
                    let (a, b) = (p[i], p[(i + 1) % p.len()]);
                    ((b.0 - a.0) * (q.1 - a.1) - (b.1 - a.1) * (q.0 - a.0)) / (b.0 - a.0).hypot(b.1 - a.1)
                })
                .collect();
            s.iter().all(|&d| d >= m) || s.iter().all(|&d| d <= -m)
        };
        // Two side-by-side cells across the edge of a circle of radius 60 (zoom 10).
        let (c, r, cell) = ((60.0, 60.0), 60.0, 10.0);
        let (a, b) = (edge_cell(50.0, 0.0, cell, c, r), edge_cell(60.0, 0.0, cell, c, r));
        // A point on their shared side, well inside the circle, is covered by both.
        assert!(inside(&a, (60.0, 6.0), 0.2) && inside(&b, (60.0, 6.0), 0.2));
        // And neither pokes outside the circle.
        assert!(a.iter().chain(&b).all(|p| (p.0 - c.0).hypot(p.1 - c.1) <= r + 0.01));
    }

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
