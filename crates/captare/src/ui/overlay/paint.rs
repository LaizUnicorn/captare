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
    if !none {
        paint_parts(window, bounds, clear, dim, dim_bands);
    }
}

/// The capture flash over what was taken, once on each part: the areas can overlap, and lie
/// inside the window or monitor captured with them.
pub(super) fn paint_flash(window: &mut Window, bounds: Bounds<Pixels>, clear: &[Bounds<Pixels>], color: Rgba) {
    paint_parts(window, bounds, clear, color, covered);
}

/// Fill the rectangles `parts` gives for this surface and the clear areas on it.
fn paint_parts(window: &mut Window, bounds: Bounds<Pixels>, clear: &[Bounds<Pixels>], color: Rgba, parts: fn(Edges4, &[Edges4]) -> Vec<Edges4>) {
    let edges = |b: &Bounds<Pixels>| (f32::from(b.origin.x), f32::from(b.origin.y), f32::from(b.origin.x + b.size.width), f32::from(b.origin.y + b.size.height));
    let holes: Vec<_> = clear.iter().map(edges).collect();
    for (l, t, r, b) in parts(edges(&bounds), &holes) {
        window.paint_quad(fill(Bounds::from_corners(point(px(l), px(t)), point(px(r), px(b))), color));
    }
}

/// `(left, top, right, bottom)` of a rectangle.
type Edges4 = (f32, f32, f32, f32);

/// The parts of `area` outside every hole, as rectangles that don't overlap (overlapping
/// quads would dim twice). Each hole stays clear on its own: with several areas selected
/// (Ctrl+drag) the screen between them stays dimmed, as it isn't captured.
fn dim_bands(area: Edges4, holes: &[Edges4]) -> Vec<Edges4> {
    let (al, at, ar, ab) = area;
    let holes: Vec<_> = holes.iter().map(|&(l, t, r, b)| (l.max(al), t.max(at), r.min(ar), b.min(ab))).filter(|&(l, t, r, b)| l < r && t < b).collect();
    // Vertical strips between the holes' left and right edges; in each one the gaps
    // between the holes it crosses are dimmed. Neighbouring strips with the same gaps are
    // joined, so one hole gives the usual four bands.
    let mut xs: Vec<f32> = holes.iter().flat_map(|h| [h.0, h.2]).chain([al, ar]).collect();
    xs.sort_by(f32::total_cmp);
    xs.dedup();
    let mut out: Vec<(f32, f32, f32, f32)> = Vec::new();
    let mut prev: Option<(f32, Vec<(f32, f32)>)> = None;
    for w in xs.windows(2) {
        let (x0, x1) = (w[0], w[1]);
        let mut spans: Vec<(f32, f32)> = holes.iter().filter(|h| h.0 <= x0 && h.2 >= x1).map(|h| (h.1, h.3)).collect();
        spans.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut gaps = Vec::new();
        let mut y = at;
        for (t, b) in spans {
            if t > y {
                gaps.push((y, t));
            }
            y = y.max(b);
        }
        if y < ab {
            gaps.push((y, ab));
        }
        match &mut prev {
            Some((_, g)) if *g == gaps => {}
            _ => {
                if let Some((from, g)) = prev.take() {
                    out.extend(g.into_iter().map(|(t, b)| (from, t, x0, b)));
                }
                prev = Some((x0, gaps));
            }
        }
    }
    if let Some((from, g)) = prev {
        out.extend(g.into_iter().map(|(t, b)| (from, t, ar, b)));
    }
    out
}

/// What is inside the holes, as rectangles that don't overlap: the outside of the outside.
fn covered(area: Edges4, holes: &[Edges4]) -> Vec<Edges4> {
    dim_bands(area, &dim_bands(area, holes))
}

#[cfg(test)]
mod dim_tests {
    use super::{covered, dim_bands};

    fn area(v: &[(f32, f32, f32, f32)]) -> f32 {
        v.iter().map(|(l, t, r, b)| (r - l) * (b - t)).sum()
    }

    #[test]
    fn the_flash_covers_each_part_once() {
        let screen = (0.0, 0.0, 100.0, 100.0);
        assert!(covered(screen, &[]).is_empty());
        // An area set aside inside the monitor captured with it, and two that overlap.
        assert_eq!(area(&covered(screen, &[screen, (10.0, 10.0, 30.0, 30.0)])), 10000.0);
        assert_eq!(area(&covered(screen, &[(10.0, 10.0, 50.0, 50.0), (30.0, 30.0, 70.0, 70.0)])), 2800.0);
    }

    #[test]
    fn each_hole_stays_clear_and_only_the_rest_is_dimmed() {
        let screen = (0.0, 0.0, 100.0, 100.0);
        assert_eq!(dim_bands(screen, &[]), vec![screen]);
        // One hole: four bands, as before.
        let one = dim_bands(screen, &[(10.0, 10.0, 30.0, 40.0)]);
        assert_eq!(one.len(), 4);
        assert_eq!(area(&one), 10000.0 - 600.0);
        // Two apart: the screen between them is dimmed too (it used to be left clear as
        // part of their bounding box).
        let two = dim_bands(screen, &[(10.0, 10.0, 20.0, 20.0), (60.0, 60.0, 80.0, 90.0)]);
        assert_eq!(area(&two), 10000.0 - 100.0 - 600.0);
        assert!(two.iter().any(|&(l, t, r, b)| l <= 40.0 && r >= 40.0 && t <= 40.0 && b >= 40.0), "the space between is dimmed");
        // Overlapping holes and one partly off the screen: no part dimmed twice.
        let lap = dim_bands(screen, &[(10.0, 10.0, 50.0, 50.0), (30.0, 30.0, 70.0, 70.0), (90.0, -10.0, 120.0, 10.0)]);
        assert_eq!(area(&lap), 10000.0 - (1600.0 + 1600.0 - 400.0) - 100.0);
        for (i, a) in lap.iter().enumerate() {
            for b in &lap[i + 1..] {
                assert!(a.2 <= b.0 || b.2 <= a.0 || a.3 <= b.1 || b.3 <= a.1, "{a:?} overlaps {b:?}");
            }
        }
        // A hole covering everything leaves nothing to dim.
        assert!(dim_bands(screen, &[(-5.0, -5.0, 200.0, 200.0)]).is_empty());
    }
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
pub(super) fn paint_magnifier(window: &mut Window, bounds: Bounds<Pixels>, cur: Point<Pixels>, pixels: &[Option<[u8; 4]>], n: u32, zoom: u32, accent: Rgba, circle: bool, grid: bool) {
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
                fill_poly(window, &edge_cell(x, y, cell, (cxm, cym), radius), c);
                continue;
            }
        }
        window.paint_quad(fill(q, c));
    }
    // What ShareX draws over the pixels (its MagnifierPixelGrid): the centre row and column
    // tinted with the accent, the grid lines (black at alpha 75), and the centre pixel
    // outlined black with white inside. On the round magnifier each piece is cut to the
    // circle and drawn as a shape like the cut cells, so the lines reach the edge instead
    // of disappearing under the outer cells.
    let band = |x0: f32, y0: f32, x1: f32, y1: f32, color: Rgba, window: &mut Window| {
        if circle {
            fill_poly(window, &clip_to_disc(&[(x0, y0), (x1, y0), (x1, y1), (x0, y1)], (cxm, cym), radius), color);
        } else {
            window.paint_quad(fill(Bounds::from_corners(point(px(x0), px(y0)), point(px(x1), px(y1))), color));
        }
    };
    let c = (n / 2) as f32 * cell;
    let tint = with_alpha(accent, 75.0 / 255.0);
    band(ox, oy + c, ox + c, oy + c + cell, tint, window);
    band(ox + c + cell, oy + c, ox + total, oy + c + cell, tint, window);
    band(ox + c, oy, ox + c + cell, oy + c, tint, window);
    band(ox + c, oy + c + cell, ox + c + cell, oy + total, tint, window);
    if grid && cell >= 6.0 {
        let g = Rgba::new(0.0, 0.0, 0.0, 75.0 / 255.0);
        for i in 1..n {
            // Like ShareX's, each line is the pixel just before the cell boundary.
            let o = i as f32 * cell;
            band(ox + o - 1.0, oy, ox + o, oy + total, g, window);
            band(ox, oy + o - 1.0, ox + total, oy + o, g, window);
        }
    }
    let centre = Bounds::new(point(px(ox + c - 1.0), px(oy + c - 1.0)), size(px(cell + 1.0), px(cell + 1.0)));
    window.paint_quad(crate::ui::widgets::outline(centre, gpui::rgb(0x000000), gpui::BorderStyle::Solid));
    window.paint_quad(crate::ui::widgets::outline(centre.dilate(px(-1.0)), gpui::rgb(0xffffff), gpui::BorderStyle::Solid));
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

/// Fill a polygon (from `clip_to_disc`); nothing when it was cut away.
fn fill_poly(window: &mut Window, poly: &[(f32, f32)], color: Rgba) {
    if poly.len() < 3 {
        return;
    }
    let mut pb = PathBuilder::fill();
    pb.move_to(point(px(poly[0].0), px(poly[0].1)));
    for &(a, b) in &poly[1..] {
        pb.line_to(point(px(a), px(b)));
    }
    pb.close();
    if let Ok(path) = pb.build() {
        window.paint_path(path, color);
    }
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
pub(crate) fn paint_marching_ants(window: &mut Window, r: Bounds<Pixels>, phase: f32, accent: Rgba) {
    paint_marching_ants_styled(window, r, phase, accent, with_alpha(gpui::rgb(0xffffff), 0.95), 1.0);
}

/// Same marching-ants pattern as [`paint_marching_ants`], with configurable dash color and
/// stroke `thickness` (used for the bolded red recording frame).
pub(crate) fn paint_marching_ants_styled(window: &mut Window, r: Bounds<Pixels>, phase: f32, accent: Rgba, dash: Rgba, thickness: f32) {
    let (x0, y0) = (f32::from(r.origin.x), f32::from(r.origin.y));
    let (w, h) = (f32::from(r.size.width), f32::from(r.size.height));
    let th = thickness.max(1.0);
    if w < th * 2.0 || h < th * 2.0 {
        return;
    }
    // Dark backing outline behind the dashes so they read on any background.
    let backing = with_alpha(gpui::rgb(0x000000), 0.75);
    window.paint_quad(fill(Bounds::new(point(px(x0), px(y0)), size(px(w), px(th))), backing));
    window.paint_quad(fill(Bounds::new(point(px(x0), px(y0 + h - th)), size(px(w), px(th))), backing));
    window.paint_quad(fill(Bounds::new(point(px(x0), px(y0)), size(px(th), px(h))), backing));
    window.paint_quad(fill(Bounds::new(point(px(x0 + w - th), px(y0)), size(px(th), px(h))), backing));
    // Walk the perimeter (top → right → bottom → left) and emit dash segments.
    let perimeter = 2.0 * (w + h);
    let mut d = -(phase.rem_euclid(ANT_PERIOD));
    while d < perimeter {
        let (a, b) = (d.max(0.0), (d + ANT_DASH).min(perimeter));
        if b > a {
            for (sa, sb, edge) in split_perimeter(a, b, w, h) {
                let q = match edge {
                    0 => Bounds::new(point(px(x0 + sa), px(y0)), size(px(sb - sa), px(th))),
                    1 => Bounds::new(point(px(x0 + w - th), px(y0 + sa)), size(px(th), px(sb - sa))),
                    2 => Bounds::new(point(px(x0 + w - sb), px(y0 + h - th)), size(px(sb - sa), px(th))),
                    _ => Bounds::new(point(px(x0), px(y0 + h - sb)), size(px(th), px(sb - sa))),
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
