//! Rasterizing shapes with tiny-skia.

use super::*;

pub(super) struct Ctx<'a> {
    /// Image coordinates → output pixels.
    pub(super) tf: Transform,
    pub(super) scale: f32,
    pub(super) base: &'a RgbaImage,
}

pub(super) fn paint_of(c: Rgba) -> Paint<'static> {
    let mut p = Paint { anti_alias: true, ..Default::default() };
    p.set_color(skia_color(c));
    p
}

pub(super) fn stroke_of(width: f32) -> Stroke {
    Stroke { width: width.max(0.0), line_cap: LineCap::Round, line_join: LineJoin::Round, ..Default::default() }
}

/// Black or white, whichever contrasts with `c`.
pub(super) fn contrast(c: Rgba) -> Rgba {
    let [r, g, b, _] = c.0;
    let l = 0.2126 * r as f32 + 0.7152 * g as f32 + 0.0722 * b as f32;
    if l > 150.0 { Rgba([0x11, 0x11, 0x11, 255]) } else { Rgba::WHITE }
}

/// Map an image-space rect to an integer device rect clipped to the canvas.
pub(super) fn device_rect(r: FRect, tf: Transform, w: u32, h: u32) -> Option<IntRect> {
    let mut pts = [
        tiny_skia::Point::from_xy(r.x0, r.y0),
        tiny_skia::Point::from_xy(r.x1, r.y0),
        tiny_skia::Point::from_xy(r.x1, r.y1),
        tiny_skia::Point::from_xy(r.x0, r.y1),
    ];
    tf.map_points(&mut pts);
    let x0 = pts.iter().map(|p| p.x).fold(f32::INFINITY, f32::min).floor().max(0.0);
    let y0 = pts.iter().map(|p| p.y).fold(f32::INFINITY, f32::min).floor().max(0.0);
    let x1 = pts.iter().map(|p| p.x).fold(f32::NEG_INFINITY, f32::max).ceil().min(w as f32);
    let y1 = pts.iter().map(|p| p.y).fold(f32::NEG_INFINITY, f32::max).ceil().min(h as f32);
    if !(x1 > x0 && y1 > y0) {
        return None;
    }
    IntRect::from_xywh(x0 as i32, y0 as i32, (x1 - x0) as u32, (y1 - y0) as u32)
}

pub(super) fn draw_shape(canvas: &mut Pixmap, s: &Shape, ctx: &Ctx) {
    match s.kind {
        ShapeKind::Blur | ShapeKind::Pixelate => draw_region_effect(canvas, s, ctx),
        ShapeKind::Magnify => draw_magnify(canvas, s, ctx),
        ShapeKind::Spotlight => draw_spotlight(canvas, s, ctx),
        _ => draw_vector(canvas, s, ctx),
    }
}

/// Vector shapes are rendered into a tight layer so shadows and blend modes apply to
/// the shape as a whole (no double-darkening where a stroke overlaps itself).
pub(super) fn draw_vector(canvas: &mut Pixmap, s: &Shape, ctx: &Ctx) {
    let shadow = s.style.shadow && !matches!(s.kind, ShapeKind::Highlighter { .. } | ShapeKind::Highlight | ShapeKind::SmartEraser);
    let sw = s.stroke_w();
    let blur_r = s.style.shadow_blur.filter(|b| b.is_finite()).map(|b| b.clamp(0.0, 200.0)).unwrap_or(4.0 + sw * 0.8) * ctx.scale;
    let auto_off = 1.5 + sw * 0.25;
    let (offx, offy) = s
        .style
        .shadow_offset
        .filter(|(x, y)| x.is_finite() && y.is_finite())
        .map(|(x, y)| (x.clamp(-500.0, 500.0), y.clamp(-500.0, 500.0)))
        .unwrap_or((auto_off, auto_off * 1.3));
    let (offx, offy) = (offx * ctx.scale, offy * ctx.scale);
    let off = offx.abs().max(offy.abs());
    let pad = if shadow { blur_r * 1.6 + off + 2.0 } else { 2.0 };
    let Some(dev) = device_rect(s.bounds_f(), ctx.tf, canvas.width(), canvas.height()) else { return };
    // Expand by pad, but keep within canvas and the shadow offset direction.
    let x0 = (dev.x() as f32 - pad).max(0.0) as i32;
    let y0 = (dev.y() as f32 - pad).max(0.0) as i32;
    let x1 = ((dev.x() + dev.width() as i32) as f32 + pad).min(canvas.width() as f32) as i32;
    let y1 = ((dev.y() + dev.height() as i32) as f32 + pad).min(canvas.height() as f32) as i32;
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let Some(mut layer) = Pixmap::new((x1 - x0) as u32, (y1 - y0) as u32) else { return };
    let mut tf = ctx.tf.post_translate(-x0 as f32, -y0 as f32);
    let rot = s.rot();
    if rot != 0.0 {
        let c = match s.kind {
            ShapeKind::Text { .. } => s.text_box().center(),
            _ => s.frect().center(),
        };
        tf = tf.pre_concat(Transform::from_rotate_at(rot, c.x, c.y));
    }
    paint_vector(&mut layer, s, tf, ctx);

    if shadow {
        let mut sh = layer.clone();
        let [cr, cg, cb, ca] = s.style.shadow_color.0;
        for px in sh.pixels_mut() {
            let a = (px.alpha() as u32 * ca as u32 / 255) as u8;
            // Premultiplied: color channels scaled by alpha.
            let pm = |c: u8| (c as u32 * a as u32 / 255) as u8;
            *px = tiny_skia::PremultipliedColorU8::from_rgba(pm(cr), pm(cg), pm(cb), a).unwrap_or(*px);
        }
        blur_pixmap(&mut sh, blur_r);
        canvas.draw_pixmap(
            x0 + offx.round() as i32,
            y0 + offy.round() as i32,
            sh.as_ref(),
            &PixmapPaint::default(),
            Transform::identity(),
            None,
        );
    }
    let (blend, opacity) = match s.kind {
        ShapeKind::Highlighter { .. } | ShapeKind::Highlight => (BlendMode::Multiply, s.style.stroke.0[3] as f32 / 255.0),
        _ => (BlendMode::SourceOver, 1.0),
    };
    let mut paint = PixmapPaint { blend_mode: blend, opacity, ..Default::default() };
    if let ShapeKind::SmartEraser = s.kind {
        // A see-through colour replaces what is there instead of being drawn over it.
        let alpha = eraser_color(s, ctx).0[3];
        if alpha < 255 {
            let out = PixmapPaint { blend_mode: BlendMode::DestinationOut, ..Default::default() };
            canvas.draw_pixmap(x0, y0, layer.as_ref(), &out, Transform::identity(), None);
            paint.opacity = alpha as f32 / 255.0;
        }
    }
    canvas.draw_pixmap(x0, y0, layer.as_ref(), &paint, Transform::identity(), None);
}

/// The colour of the picture where a Smart Eraser shape was started: the one picked then,
/// else (older documents) the picture's colour at its start point now.
fn eraser_color(s: &Shape, ctx: &Ctx) -> Rgba {
    s.style.picked_color.unwrap_or_else(|| crate::tools::pixel_at(ctx.base, s.start.x.max(0.0) as u32, s.start.y.max(0.0) as u32))
}

pub(super) fn fill_and_stroke(pm: &mut Pixmap, path: &Path, s: &Shape, tf: Transform) {
    if s.style.fill.0[3] > 0 {
        pm.fill_path(path, &paint_of(s.style.fill), FillRule::Winding, tf, None);
    }
    if s.stroke_w() > 0.0 && s.style.stroke.0[3] > 0 {
        pm.stroke_path(path, &paint_of(s.style.stroke), &outline_stroke(s), tf, None);
    }
}

/// Stroke for shape outlines, honouring the dashed style.
pub(super) fn outline_stroke(s: &Shape) -> Stroke {
    let sw = s.stroke_w();
    let mut st = stroke_of(sw);
    let style = match s.style.border_style {
        BorderStyle::Solid if s.style.dashed => BorderStyle::Dash,
        b => b,
    };
    let w = sw.max(1.0);
    // Round caps make zero-length dashes into dots.
    let pattern = match style {
        BorderStyle::Solid => None,
        BorderStyle::Dash => Some((vec![w * 3.0, w * 2.2], LineCap::Butt)),
        BorderStyle::Dot => Some((vec![0.01, w * 2.0], LineCap::Round)),
        BorderStyle::DashDot => Some((vec![w * 3.0, w * 2.0, 0.01, w * 2.0], LineCap::Round)),
        BorderStyle::DashDotDot => Some((vec![w * 3.0, w * 2.0, 0.01, w * 2.0, 0.01, w * 2.0], LineCap::Round)),
    };
    if let Some((p, cap)) = pattern {
        st.dash = tiny_skia::StrokeDash::new(p, 0.0);
        st.line_cap = cap;
    }
    st
}

pub(super) fn smooth_path(points: &[Point]) -> Option<Path> {
    let mut pb = PathBuilder::new();
    let first = points.first()?;
    pb.move_to(first.x, first.y);
    match points.len() {
        1 => pb.line_to(first.x + 0.01, first.y),
        2 => pb.line_to(points[1].x, points[1].y),
        n => {
            for i in 1..n - 1 {
                let p = points[i];
                let m = p.add(points[i + 1]).mul(0.5);
                pb.quad_to(p.x, p.y, m.x, m.y);
            }
            let l = points[n - 1];
            pb.line_to(l.x, l.y);
        }
    }
    pb.finish()
}

pub(super) fn polyline_path(points: &[Point]) -> Option<Path> {
    let mut pb = PathBuilder::new();
    let first = points.first()?;
    pb.move_to(first.x, first.y);
    for p in &points[1..] {
        pb.line_to(p.x, p.y);
    }
    pb.finish()
}

/// Trim `len` of arc length off the start (`from_start`) or end of a polyline.
pub(super) fn trim_polyline(pts: &[Point], len: f32, from_start: bool) -> Vec<Point> {
    let mut v: Vec<Point> = if from_start { pts.to_vec() } else { pts.iter().rev().copied().collect() };
    let mut remaining = len;
    while v.len() >= 2 {
        let d = v[0].dist(v[1]);
        if d > remaining {
            let t = remaining / d.max(1e-6);
            v[0] = v[0].add(v[1].sub(v[0]).mul(t));
            break;
        }
        remaining -= d;
        v.remove(0);
    }
    if !from_start {
        v.reverse();
    }
    v
}

/// Point at arc length `len` back from the end of a polyline.
pub(super) fn point_back(pts: &[Point], len: f32) -> Point {
    let t = trim_polyline(pts, len, false);
    t.last().copied().unwrap_or(pts[0])
}

pub(super) fn arrow_head(tip: Point, from: Point, len: f32, style: ArrowStyle) -> Option<Path> {
    let d = tip.sub(from).norm();
    let n = d.perp();
    let base = tip.sub(d.mul(len));
    let notch = tip.sub(d.mul(len * if style == ArrowStyle::Classic { 0.78 } else { 1.0 }));
    let hw = len * 0.48;
    let l = base.add(n.mul(hw));
    let r = base.sub(n.mul(hw));
    let mut pb = PathBuilder::new();
    if style == ArrowStyle::Open {
        pb.move_to(l.x, l.y);
        pb.line_to(tip.x, tip.y);
        pb.line_to(r.x, r.y);
        return pb.finish();
    }
    pb.move_to(tip.x, tip.y);
    pb.line_to(l.x, l.y);
    pb.line_to(notch.x, notch.y);
    pb.line_to(r.x, r.y);
    pb.close();
    pb.finish()
}

/// Draw an arrow head in the shape's style and color.
fn paint_head(pm: &mut Pixmap, s: &Shape, tip: Point, from: Point, tf: Transform) {
    let (style, paint, sw) = (s.style.arrow_style, paint_of(s.style.stroke), s.stroke_w());
    let Some(p) = arrow_head(tip, from, s.head_len(), style) else { return };
    if style == ArrowStyle::Open {
        let line = Stroke { line_cap: LineCap::Round, line_join: tiny_skia::LineJoin::Round, ..stroke_of(sw) };
        pm.stroke_path(&p, &paint, &line, tf, None);
        return;
    }
    pm.fill_path(&p, &paint, FillRule::Winding, tf, None);
    if matches!(s.kind, ShapeKind::Arrow { .. }) {
        // A thin same-color stroke rounds the head's corners slightly.
        pm.stroke_path(&p, &paint, &stroke_of((sw * 0.25).min(2.0)), tf, None);
    }
}

/// A line along `pts` whose half width goes from `from` to `to`.
fn tapered(pts: &[Point], from: f32, to: f32) -> Option<Path> {
    let total: f32 = pts.windows(2).map(|w| w[0].dist(w[1])).sum();
    if pts.len() < 2 || total <= 0.0 {
        return None;
    }
    let (mut left, mut right, mut done) = (Vec::new(), Vec::new(), 0.0);
    for (i, p) in pts.iter().enumerate() {
        if i > 0 {
            done += pts[i - 1].dist(*p);
        }
        let n = pts[(i + 1).min(pts.len() - 1)].sub(pts[i.saturating_sub(1)]).norm().perp();
        let hw = from + (to - from) * done / total;
        left.push(p.add(n.mul(hw)));
        right.push(p.sub(n.mul(hw)));
    }
    let mut pb = PathBuilder::new();
    pb.move_to(left[0].x, left[0].y);
    for p in left[1..].iter().chain(right.iter().rev()) {
        pb.line_to(p.x, p.y);
    }
    pb.close();
    pb.finish()
}

/// Build a closed polygon from unit-square points scaled by `h` around `o`.
pub(super) fn poly(o: Point, h: f32, pts: &[(f32, f32)]) -> Option<Path> {
    let mut pb = PathBuilder::new();
    for (i, (x, y)) in pts.iter().enumerate() {
        let (px, py) = (o.x + x * h, o.y + y * h);
        if i == 0 { pb.move_to(px, py) } else { pb.line_to(px, py) }
    }
    pb.close();
    pb.finish()
}

/// Vector cursors: list of (path, fill, outline width as a fraction of `h`).
/// `tip` is the hotspot (tip for arrows, center for symmetric cursors).
pub(super) fn cursor_shapes(kind: CursorType, tip: Point, h: f32) -> Vec<(Path, Rgba, f32)> {
    let white = Rgba::WHITE;
    let black = Rgba([0x11, 0x11, 0x11, 255]);
    let mut v: Vec<(Option<Path>, Rgba, f32)> = Vec::new();
    // Double-headed arrow along unit direction (dx, dy), centered at tip.
    let double_arrow = |dx: f32, dy: f32| -> Option<Path> {
        let (px, py) = (-dy, dx);
        let l = 0.5;
        let hw = 0.18;
        let sw = 0.07;
        let p = |a: f32, b: f32| (dx * a + px * b, dy * a + py * b);
        let pts = [
            p(l, 0.0), p(l - 0.22, hw), p(l - 0.22, sw), p(-l + 0.22, sw), p(-l + 0.22, hw),
            p(-l, 0.0), p(-l + 0.22, -hw), p(-l + 0.22, -sw), p(l - 0.22, -sw), p(l - 0.22, -hw),
        ];
        poly(tip, h, &pts)
    };
    match kind {
        CursorType::Arrow | CursorType::AppStarting | CursorType::Help => {
            v.push((cursor_path(tip, h), white, 0.055));
            if kind == CursorType::AppStarting {
                // Small spinner beside the arrow.
                let c = Point::new(tip.x + h * 0.62, tip.y + h * 0.88);
                v.push((PathBuilder::from_circle(c.x, c.y, h * 0.2), Rgba([0x3b, 0x82, 0xf6, 255]), 0.04));
            }
            if kind == CursorType::Help {
                let c = Point::new(tip.x + h * 0.7, tip.y + h * 0.75);
                v.push((PathBuilder::from_circle(c.x, c.y, h * 0.22), Rgba([0x3b, 0x82, 0xf6, 255]), 0.04));
            }
        }
        CursorType::Hand => v.push((
            poly(tip, h, &[
                (-0.08, 0.0), (0.08, 0.0), (0.08, 0.42), (0.2, 0.36), (0.32, 0.4), (0.44, 0.44), (0.52, 0.5),
                (0.5, 0.82), (0.38, 1.0), (-0.12, 1.0), (-0.34, 0.66), (-0.4, 0.5), (-0.3, 0.46), (-0.08, 0.62),
            ]),
            white,
            0.05,
        )),
        CursorType::IBeam => v.push((
            poly(tip, h, &[
                (-0.2, -0.5), (-0.04, -0.46), (0.04, -0.46), (0.2, -0.5), (0.2, -0.42), (0.05, -0.4), (0.05, 0.4),
                (0.2, 0.42), (0.2, 0.5), (0.04, 0.46), (-0.04, 0.46), (-0.2, 0.5), (-0.2, 0.42), (-0.05, 0.4),
                (-0.05, -0.4), (-0.2, -0.42),
            ]),
            black,
            0.03,
        )),
        CursorType::Cross => v.push((
            poly(tip, h, &[
                (-0.04, -0.45), (0.04, -0.45), (0.04, -0.04), (0.45, -0.04), (0.45, 0.04), (0.04, 0.04), (0.04, 0.45),
                (-0.04, 0.45), (-0.04, 0.04), (-0.45, 0.04), (-0.45, -0.04), (-0.04, -0.04),
            ]),
            black,
            0.03,
        )),
        CursorType::Wait => {
            v.push((PathBuilder::from_circle(tip.x, tip.y, h * 0.32), Rgba([0x3b, 0x82, 0xf6, 255]), 0.05));
            v.push((PathBuilder::from_circle(tip.x, tip.y, h * 0.14), white, 0.0));
        }
        CursorType::No => {
            // Ring = the circle's stroke outline (fills correctly with the winding rule).
            let ring = PathBuilder::from_circle(tip.x, tip.y, h * 0.29).and_then(|c| c.stroke(&Stroke { width: h * 0.1, ..Default::default() }, 1.0));
            v.push((ring, Rgba([0xdc, 0x26, 0x26, 255]), 0.0));
            let d = 0.18;
            v.push((poly(tip, h, &[(-d - 0.05, -d + 0.05), (-d + 0.05, -d - 0.05), (d + 0.05, d - 0.05), (d - 0.05, d + 0.05)]), Rgba([0xdc, 0x26, 0x26, 255]), 0.0));
        }
        CursorType::SizeAll => {
            v.push((double_arrow(1.0, 0.0), white, 0.04));
            v.push((double_arrow(0.0, 1.0), white, 0.04));
        }
        CursorType::SizeNS => v.push((double_arrow(0.0, 1.0), white, 0.05)),
        CursorType::SizeWE => v.push((double_arrow(1.0, 0.0), white, 0.05)),
        CursorType::SizeNWSE => v.push((double_arrow(std::f32::consts::FRAC_1_SQRT_2, std::f32::consts::FRAC_1_SQRT_2), white, 0.05)),
        CursorType::SizeNESW => v.push((double_arrow(std::f32::consts::FRAC_1_SQRT_2, -std::f32::consts::FRAC_1_SQRT_2), white, 0.05)),
        CursorType::UpArrow => v.push((
            poly(tip, h, &[(0.0, -0.5), (0.26, -0.16), (0.08, -0.16), (0.08, 0.5), (-0.08, 0.5), (-0.08, -0.16), (-0.26, -0.16)]),
            white,
            0.05,
        )),
    }
    v.into_iter().filter_map(|(p, c, w)| p.map(|p| (p, c, w))).collect()
}

pub(super) fn cursor_path(tip: Point, h: f32) -> Option<Path> {
    let pts = [
        (0.0, 0.0),
        (0.0, 0.92),
        (0.22, 0.72),
        (0.37, 1.04),
        (0.5, 0.98),
        (0.35, 0.67),
        (0.64, 0.67),
    ];
    let mut pb = PathBuilder::new();
    for (i, (x, y)) in pts.iter().enumerate() {
        let (px, py) = (tip.x + x * h, tip.y + y * h);
        if i == 0 { pb.move_to(px, py) } else { pb.line_to(px, py) }
    }
    pb.close();
    pb.finish()
}

/// Underline bars for every line of a text layout (layout-local coordinates).
pub(super) fn underline_path(l: &crate::text::TextLayout, size: f32) -> Option<Path> {
    let th = (size * 0.065).max(1.0);
    let mut pb = PathBuilder::new();
    for (i, (x, w)) in l.line_spans.iter().enumerate() {
        if *w <= 0.0 {
            continue;
        }
        let y = i as f32 * l.line_height + l.ascent + size * 0.1;
        if let Some(r) = tiny_skia::Rect::from_xywh(*x, y, *w, th) {
            pb.push_rect(r);
        }
    }
    pb.finish()
}

pub(super) fn circle(c: Point, r: f32) -> Option<Path> {
    PathBuilder::from_circle(c.x, c.y, r.max(0.1))
}

pub(super) fn paint_vector(pm: &mut Pixmap, s: &Shape, tf: Transform, ctx: &Ctx) {
    let r = s.frect();
    let sw = s.stroke_w();
    match &s.kind {
        ShapeKind::Rectangle => {
            if let Some(p) = rounded_rect(r.x0, r.y0, r.w().max(0.5), r.h().max(0.5), s.style.corner_radius) {
                fill_and_stroke(pm, &p, s, tf);
            }
        }
        ShapeKind::Ellipse => {
            if let Some(p) = r.skia().and_then(PathBuilder::from_oval) {
                fill_and_stroke(pm, &p, s, tf);
            }
        }
        ShapeKind::Line => {
            if let Some(p) = polyline_path(&s.line_points()) {
                pm.stroke_path(&p, &paint_of(s.style.stroke), &outline_stroke(s), tf, None);
            }
        }
        ShapeKind::Arrow { head, .. } => {
            let pts = s.line_points();
            let hl = s.head_len();
            let paint = paint_of(s.style.stroke);
            let mut shaft = pts.clone();
            let at_end = matches!(head, ArrowHead::End | ArrowHead::Both);
            let at_start = matches!(head, ArrowHead::Start | ArrowHead::Both);
            // An open head has nothing to hide the end of the shaft, so that goes to the tip.
            let open = s.style.arrow_style == ArrowStyle::Open;
            if at_end && !open {
                shaft = trim_polyline(&shaft, hl * 0.7, false);
            }
            if at_start && !open {
                shaft = trim_polyline(&shaft, hl * 0.7, true);
            }
            if s.style.arrow_style == ArrowStyle::Tapered && !(at_start && at_end) && sw > 0.0 {
                let ends = if at_start { (0.5, 0.1) } else { (0.1, 0.5) };
                if let Some(p) = tapered(&shaft, sw * ends.0, sw * ends.1) {
                    pm.fill_path(&p, &paint, FillRule::Winding, tf, None);
                }
            } else if shaft.len() >= 2
                && let Some(p) = polyline_path(&shaft)
            {
                pm.stroke_path(&p, &paint, &outline_stroke(s), tf, None);
            }
            let mut heads = Vec::new();
            if at_end {
                heads.push((s.end, point_back(&pts, hl)));
            }
            if at_start {
                let rev: Vec<Point> = pts.iter().rev().copied().collect();
                heads.push((s.start, point_back(&rev, hl)));
            }
            for (tip, from) in heads {
                paint_head(pm, s, tip, from, tf);
            }
        }
        ShapeKind::Freehand { points } | ShapeKind::FreehandArrow { points } | ShapeKind::Highlighter { points } => {
            if let Some(p) = smooth_path(points) {
                let mut c = s.style.stroke;
                if matches!(s.kind, ShapeKind::Highlighter { .. }) {
                    c.0[3] = 255; // opacity applied when compositing the layer
                }
                let cap = Stroke { line_cap: LineCap::Round, ..stroke_of(sw) };
                pm.stroke_path(&p, &paint_of(c), &cap, tf, None);
                if let ShapeKind::FreehandArrow { points } = &s.kind
                    && points.len() >= 2
                {
                    let hl = s.head_len();
                    let tip = *points.last().expect("len >= 2");
                    paint_head(pm, s, tip, point_back(points, hl), tf);
                }
            }
        }
        ShapeKind::Highlight => {
            let mut c = s.style.stroke;
            c.0[3] = 255;
            if r.w() > 0.0 && r.h() > 0.0
                && let Some(p) = rounded_rect(r.x0, r.y0, r.w(), r.h(), s.style.corner_radius)
            {
                pm.fill_path(&p, &paint_of(c), FillRule::Winding, tf, None);
            }
        }
        ShapeKind::SmartEraser => {
            let c = eraser_color(s, ctx);
            if let Some(p) = r.skia().map(PathBuilder::from_rect) {
                // Its alpha is applied when compositing the layer.
                let mut paint = paint_of(Rgba([c.0[0], c.0[1], c.0[2], 255]));
                paint.anti_alias = false;
                pm.fill_path(&p, &paint, FillRule::Winding, tf, None);
            }
        }
        ShapeKind::Text { text, background, outline } => {
            let size = s.font_size();
            let l = crate::text::layout_aligned(text, size, &s.style.font_family, s.style.bold, s.style.italic, None, s.style.text_align.factor());
            if *background {
                let b = s.text_box();
                let bg = if s.style.fill.0[3] > 0 { s.style.fill } else { contrast(s.style.stroke) };
                let radius = if s.style.corner_radius > 0.0 { s.style.corner_radius } else { size * 0.25 };
                if let Some(p) = rounded_rect(b.x0, b.y0, b.w(), b.h(), radius) {
                    pm.fill_path(&p, &paint_of(bg), FillRule::Winding, tf, None);
                }
            }
            let ttf = tf.pre_translate(s.start.x, s.start.y);
            let underline = if s.style.underline { underline_path(&l, size) } else { None };
            if *outline {
                let oc = s.style.outline_color.unwrap_or_else(|| contrast(s.style.stroke));
                let ow = s.style.outline_width.filter(|w| w.is_finite()).map(|w| w.clamp(0.0, 200.0)).unwrap_or(size * 0.14);
                if ow > 0.0 {
                    for p in l.path.iter().chain(underline.iter()) {
                        pm.stroke_path(p, &paint_of(oc), &stroke_of(ow), ttf, None);
                    }
                }
            }
            for p in l.path.iter().chain(underline.iter()) {
                pm.fill_path(p, &paint_of(s.style.stroke), FillRule::Winding, ttf, None);
            }
        }
        ShapeKind::SpeechBalloon { tail, .. } => {
            let fill = s.balloon_fill();
            let radius = if s.style.corner_radius > 0.0 { s.style.corner_radius } else { (r.w().min(r.h()) * 0.25).min(24.0) };
            let body = rounded_rect(r.x0, r.y0, r.w().max(1.0), r.h().max(1.0), radius);
            let c = r.center();
            let d = tail.sub(c);
            let n = d.norm().perp();
            let tw = (r.w().min(r.h()) * 0.18).max(6.0);
            let mut pb = PathBuilder::new();
            let a = c.add(n.mul(tw));
            let b = c.sub(n.mul(tw));
            pb.move_to(a.x, a.y);
            pb.line_to(tail.x, tail.y);
            pb.line_to(b.x, b.y);
            pb.close();
            let tail_path = if r.contains(*tail) { None } else { pb.finish() };
            // Outline the union: stroke both, then fill both on top.
            if sw > 0.0 {
                let st = stroke_of(sw * 2.0);
                let sp = paint_of(s.style.stroke);
                if let Some(p) = &body {
                    pm.stroke_path(p, &sp, &st, tf, None);
                }
                if let Some(p) = &tail_path {
                    pm.stroke_path(p, &sp, &st, tf, None);
                }
            }
            let fp = paint_of(fill);
            if let Some(p) = &tail_path {
                pm.fill_path(p, &fp, FillRule::Winding, tf, None);
            }
            if let Some(p) = &body {
                pm.fill_path(p, &fp, FillRule::Winding, tf, None);
            }
            let size = s.font_size();
            if let Some((l, at)) = s.balloon_text_layout()
                && let Some(path) = &l.path
            {
                let ttf = tf.pre_translate(at.x, at.y);
                let paint = paint_of(s.text_color());
                pm.fill_path(path, &paint, FillRule::Winding, ttf, None);
                if s.style.underline
                    && let Some(u) = underline_path(&l, size)
                {
                    pm.fill_path(&u, &paint, FillRule::Winding, ttf, None);
                }
            }
        }
        ShapeKind::Step { number } => {
            let rad = s.step_radius();
            if let Some(tip) = s.step_tail() {
                // Pointer: a wedge from the circle to the tip, under the circle.
                let n = tip.sub(s.start).norm().perp();
                let (a, b) = (s.start.add(n.mul(rad * 0.62)), s.start.sub(n.mul(rad * 0.62)));
                let mut pb = PathBuilder::new();
                pb.move_to(a.x, a.y);
                pb.line_to(tip.x, tip.y);
                pb.line_to(b.x, b.y);
                pb.close();
                if let Some(p) = pb.finish() {
                    pm.fill_path(&p, &paint_of(s.style.stroke), FillRule::Winding, tf, None);
                }
            }
            if let Some(p) = circle(s.start, rad) {
                pm.fill_path(&p, &paint_of(s.style.stroke), FillRule::Winding, tf, None);
                pm.stroke_path(&p, &paint_of(Rgba([255, 255, 255, 235])), &stroke_of(rad * 0.12), tf, None);
            }
            let label = s.style.step_style.label(*number);
            let fs = rad * if label.len() > 2 { 0.8 } else { 1.05 };
            let l = crate::text::layout(&label, fs, &s.style.font_family, true, false, None);
            if let Some(path) = &l.path {
                // Center on the glyphs' tight bounds for optically perfect placement.
                let b = path.bounds();
                let tx = s.start.x - (b.left() + b.width() / 2.0);
                let ty = s.start.y - (b.top() + b.height() / 2.0);
                pm.fill_path(path, &paint_of(contrast(s.style.stroke)), FillRule::Winding, tf.pre_translate(tx, ty), None);
            }
        }
        ShapeKind::Image { png } => {
            let Some(ipm) = super::image_cache::pixmap(png) else { return };
            let (iw, ih) = (ipm.width() as f32, ipm.height() as f32);
            let (w, h) = if r.w() < 1.0 || r.h() < 1.0 { (iw, ih) } else { (r.w(), r.h()) };
            let t = tf.pre_translate(r.x0, r.y0).pre_scale(w / iw, h / ih);
            let paint = PixmapPaint { quality: s.style.image_filter.quality(), ..Default::default() };
            pm.draw_pixmap(0, 0, Pixmap::as_ref(&ipm), &paint, t, None);
        }
        ShapeKind::Cursor => {
            let h = s.cursor_height();
            for (p, fill, outline_w) in cursor_shapes(s.style.cursor_type, s.start, h) {
                pm.fill_path(&p, &paint_of(fill), FillRule::Winding, tf, None);
                if outline_w > 0.0 {
                    let st = Stroke { line_join: LineJoin::Miter, ..stroke_of(h * outline_w) };
                    pm.stroke_path(&p, &paint_of(contrast(fill)), &st, tf, None);
                }
            }
        }
        ShapeKind::Clone { source } => {
            // Copy from the original (un-annotated) image, like ShareX's clone stamp.
            let base_r = Rect::new(0, 0, ctx.base.width() as i32, ctx.base.height() as i32);
            let Some(src) = source.intersect(&base_r) else { return };
            let part = image::imageops::crop_imm(ctx.base, src.x as u32, src.y as u32, src.w as u32, src.h as u32).to_image();
            let Some(ipm) = to_pixmap(&part) else { return };
            let (w, h) = if r.w() < 1.0 || r.h() < 1.0 { (src.w as f32, src.h as f32) } else { (r.w(), r.h()) };
            let t = tf.pre_translate(r.x0, r.y0).pre_scale(w / src.w as f32, h / src.h as f32);
            let paint = PixmapPaint { quality: s.style.image_filter.quality(), ..Default::default() };
            pm.draw_pixmap(0, 0, ipm.as_ref(), &paint, t, None);
        }
        ShapeKind::Emoji { emoji } => {
            let target = r.h().max(r.w()).max(8.0) * ctx.scale.max(0.25);
            let Some(img) = crate::text::render_emoji(emoji, target) else { return };
            let Some(ipm) = to_pixmap(&img) else { return };
            let (iw, ih) = (img.width() as f32, img.height() as f32);
            // Fit inside the rect, keeping the aspect ratio.
            let (bw, bh) = if r.w() < 1.0 || r.h() < 1.0 { (iw / ctx.scale.max(0.25), ih / ctx.scale.max(0.25)) } else { (r.w(), r.h()) };
            let k = (bw / iw).min(bh / ih);
            let (dw, dh) = (iw * k, ih * k);
            let t = tf.pre_translate(r.x0 + (bw - dw) / 2.0, r.y0 + (bh - dh) / 2.0).pre_scale(k, k);
            let paint = PixmapPaint { quality: FilterQuality::Bicubic, ..Default::default() };
            pm.draw_pixmap(0, 0, ipm.as_ref(), &paint, t, None);
        }
        ShapeKind::Blur | ShapeKind::Pixelate | ShapeKind::Magnify | ShapeKind::Spotlight => {}
    }
}

pub(super) fn draw_region_effect(canvas: &mut Pixmap, s: &Shape, ctx: &Ctx) {
    let r = s.frect();
    let Some(dev) = device_rect(r, ctx.tf, canvas.width(), canvas.height()) else { return };
    let strength = if s.style.effect_strength.is_finite() { s.style.effect_strength.clamp(1.0, 200.0) } else { 10.0 };
    let (cw, ch) = (canvas.width() as i32, canvas.height() as i32);
    // Sample a margin around the region so the blur near edges uses real neighbours.
    let margin = if matches!(s.kind, ShapeKind::Blur) { (strength * ctx.scale * 1.5).ceil() as i32 } else { 0 };
    let sx = (dev.x() - margin).max(0);
    let sy = (dev.y() - margin).max(0);
    let ex = (dev.x() + dev.width() as i32 + margin).min(cw);
    let ey = (dev.y() + dev.height() as i32 + margin).min(ch);
    let Some(src_rect) = IntRect::from_xywh(sx, sy, (ex - sx) as u32, (ey - sy) as u32) else { return };
    let Some(mut region) = canvas.clone_rect(src_rect) else { return };
    match s.kind {
        ShapeKind::Blur => blur_pixmap(&mut region, strength * ctx.scale),
        _ => {
            let img = from_pixmap(&region);
            let px = pixelate(&img, (strength * ctx.scale).round().max(2.0) as u32);
            match to_pixmap(&px) {
                Some(p) => region = p,
                None => return,
            }
        }
    }
    // Clip to the (optionally rounded) shape with an anti-aliased mask.
    let Some(mut mask) = Mask::new(region.width(), region.height()) else { return };
    let local = ctx.tf.post_translate(-sx as f32, -sy as f32);
    let rad = s.style.corner_radius.max(0.0);
    if let Some(path) = rounded_rect(r.x0, r.y0, r.w(), r.h(), rad) {
        mask.fill_path(&path, FillRule::Winding, true, local);
    }
    // Replace what is there instead of drawing over it: where the result is see-through
    // (a picture with transparency), the original would stay readable underneath.
    let (rw, cw) = (region.width() as usize, cw as usize);
    let out = canvas.pixels_mut();
    for (y, (row, cover)) in region.pixels().chunks_exact(rw).zip(mask.data().chunks_exact(rw)).enumerate() {
        let at = (sy as usize + y) * cw + sx as usize;
        for ((o, n), m) in out[at..at + rw].iter_mut().zip(row).zip(cover) {
            *o = match m {
                0 => continue,
                255 => *n,
                _ => mix(*o, *n, *m),
            };
        }
    }
}

/// `a` with `m`/255 of it replaced by `b`.
fn mix(a: PremultipliedColorU8, b: PremultipliedColorU8, m: u8) -> PremultipliedColorU8 {
    let l = |a: u8, b: u8| ((a as u32 * (255 - m as u32) + b as u32 * m as u32 + 127) / 255) as u8;
    let al = l(a.alpha(), b.alpha());
    let c = |a: u8, b: u8| l(a, b).min(al);
    PremultipliedColorU8::from_rgba(c(a.red(), b.red()), c(a.green(), b.green()), c(a.blue(), b.blue()), al).unwrap_or(b)
}

/// Magnify (as in ShareX): the area under the dragged rectangle, zoomed around its
/// center, fills that same rectangle; framed with the stroke color.
pub(super) fn draw_magnify(canvas: &mut Pixmap, s: &Shape, ctx: &Ctx) {
    let r = s.frect();
    let zoom = if s.style.effect_strength.is_finite() { s.style.effect_strength.clamp(1.0, 16.0) } else { 2.0 };
    let mut c = [tiny_skia::Point::from_xy(r.x0, r.y0), tiny_skia::Point::from_xy(r.x0 + r.w(), r.y0 + r.h())];
    ctx.tf.map_points(&mut c);
    let (x0, y0, x1, y1) = (c[0].x.min(c[1].x), c[0].y.min(c[1].y), c[0].x.max(c[1].x), c[0].y.max(c[1].y));
    let (w, h) = (x1 - x0, y1 - y0);
    if w < 2.0 || h < 2.0 {
        return;
    }
    let (cx, cy) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0);
    let (hw, hh) = (w / 2.0 / zoom, h / 2.0 / zoom);
    let sx = (cx - hw - 1.0).floor().max(0.0) as i32;
    let sy = (cy - hh - 1.0).floor().max(0.0) as i32;
    let ex = ((cx + hw + 1.0).ceil() as i32).min(canvas.width() as i32);
    let ey = ((cy + hh + 1.0).ceil() as i32).min(canvas.height() as i32);
    let Some(src_rect) = IntRect::from_xywh(sx, sy, (ex - sx).max(0) as u32, (ey - sy).max(0) as u32) else { return };
    let Some(src) = canvas.clone_rect(src_rect) else { return };
    let (lw, lh) = (w.ceil() as u32, h.ceil() as u32);
    let Some(mut lens) = Pixmap::new(lw.max(1), lh.max(1)) else { return };
    let t = Transform::from_translate(w / 2.0, h / 2.0).pre_scale(zoom, zoom).pre_translate(sx as f32 - cx, sy as f32 - cy);
    let q = if zoom >= 3.0 { FilterQuality::Nearest } else { FilterQuality::Bicubic };
    lens.draw_pixmap(0, 0, src.as_ref(), &PixmapPaint { quality: q, ..Default::default() }, t, None);
    let radius = s.style.corner_radius.max(0.0) * ctx.scale;
    if radius > 0.0
        && let Some(mut mask) = Mask::new(lens.width(), lens.height())
        && let Some(p) = rounded_rect(0.0, 0.0, w, h, radius)
    {
        mask.fill_path(&p, FillRule::Winding, true, Transform::identity());
        lens.apply_mask(&mask);
    }
    let (ox, oy) = (x0.round() as i32, y0.round() as i32);
    // Soft shadow under the lens.
    let blur = match s.style.shadow_blur.filter(|b| b.is_finite()) {
        Some(b) => b.clamp(0.0, 200.0) * ctx.scale,
        None => 10.0 * ctx.scale.max(0.5),
    };
    let pad = (blur * 1.6 + 2.0).ceil().max(20.0);
    if s.style.shadow
        && let Some(mut sh) = Pixmap::new(lw + 2 * pad as u32, lh + 2 * pad as u32)
        && let Some(p) = rounded_rect(pad, pad, w, h, radius)
    {
        let color = if s.style.shadow_color == Style::default().shadow_color { Rgba([0, 0, 0, 110]) } else { s.style.shadow_color };
        let (dx, dy) = match s.style.shadow_offset.filter(|(x, y)| x.is_finite() && y.is_finite()) {
            Some((x, y)) => ((x.clamp(-500.0, 500.0) * ctx.scale).round() as i32, (y.clamp(-500.0, 500.0) * ctx.scale).round() as i32),
            None => (0, 3),
        };
        sh.fill_path(&p, &paint_of(color), FillRule::Winding, Transform::identity(), None);
        blur_pixmap(&mut sh, blur);
        canvas.draw_pixmap(ox - pad as i32 + dx, oy - pad as i32 + dy, sh.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
    }
    canvas.draw_pixmap(ox, oy, lens.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
    let bw = s.stroke_w().max(1.0) * ctx.scale;
    if let Some(p) = rounded_rect(x0, y0, w, h, radius) {
        canvas.stroke_path(&p, &paint_of(s.style.stroke), &stroke_of(bw), Transform::identity(), None);
    }
}

pub(super) fn draw_spotlight(canvas: &mut Pixmap, s: &Shape, ctx: &Ctx) {
    let r = s.frect();
    let (w, h) = (canvas.width() as f32, canvas.height() as f32);
    let strength = if s.style.effect_strength.is_finite() { s.style.effect_strength } else { 60.0 };
    // `effect_strength` ≤ 10 is treated as unset (default 10 is too weak to read as a spotlight).
    let dim = if strength > 10.0 { strength.clamp(0.0, 100.0) } else { 60.0 } / 100.0;
    let color = if s.style.fill.0[3] > 0 { s.style.fill } else { Rgba::BLACK };
    let mut pb = PathBuilder::new();
    pb.push_rect(tiny_skia::Rect::from_xywh(0.0, 0.0, w, h).expect("canvas non-empty"));
    let hole = rounded_rect(r.x0, r.y0, r.w(), r.h(), s.style.corner_radius.max(8.0));
    let Some(outer) = pb.finish() else { return };
    let Some(hole) = hole.and_then(|p| p.transform(ctx.tf)) else { return };
    let mut pb = PathBuilder::new();
    pb.push_path(&outer);
    pb.push_path(&hole);
    let Some(path) = pb.finish() else { return };
    let mut c = color;
    c.0[3] = (dim * color.0[3] as f32) as u8;
    canvas.fill_path(&path, &paint_of(c), FillRule::EvenOdd, Transform::identity(), None);
}
