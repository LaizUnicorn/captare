//! Shape geometry: bounds, hit testing, handles and handle dragging.

use super::*;

impl Shape {
    pub fn new(kind: ShapeKind, start: Point, end: Point, style: Style) -> Shape {
        Shape { id: 0, kind, start, end, style, rotation: 0.0, bend: None, tail: None }
    }

    pub(super) fn frect(&self) -> FRect {
        FRect::from_pts(self.start, self.end)
    }

    pub(super) fn is_line_like(&self) -> bool {
        matches!(self.kind, ShapeKind::Line | ShapeKind::Arrow { .. })
    }

    pub(super) fn points(&self) -> Option<&Vec<Point>> {
        match &self.kind {
            ShapeKind::Freehand { points } | ShapeKind::FreehandArrow { points } | ShapeKind::Highlighter { points } => Some(points),
            _ => None,
        }
    }

    pub(super) fn points_mut(&mut self) -> Option<&mut Vec<Point>> {
        match &mut self.kind {
            ShapeKind::Freehand { points } | ShapeKind::FreehandArrow { points } | ShapeKind::Highlighter { points } => Some(points),
            _ => None,
        }
    }

    pub(super) fn rotatable(&self) -> bool {
        !self.is_line_like() && self.points().is_none() && !matches!(self.kind, ShapeKind::Step { .. } | ShapeKind::Cursor)
    }

    /// The rotation in degrees the shape is drawn with (0 for kinds that don't turn).
    pub fn rot(&self) -> f32 {
        if self.rotatable() && self.rotation.is_finite() { self.rotation } else { 0.0 }
    }

    /// The four corners of the box the shape is drawn in, turned with the shape (image
    /// coordinates), for quick outlines. Text uses its text box. `None` for lines,
    /// paths, steps and cursors, which have no such box.
    pub fn box_corners(&self) -> Option<[Point; 4]> {
        if self.is_line_like() || self.points().is_some() || matches!(self.kind, ShapeKind::Step { .. } | ShapeKind::Cursor) {
            return None;
        }
        let r = self.rotation_box();
        let c = r.center();
        let rot = self.rot();
        Some([Point::new(r.x0, r.y0), Point::new(r.x1, r.y0), Point::new(r.x1, r.y1), Point::new(r.x0, r.y1)].map(|p| p.rotate_around(c, rot)))
    }

    /// The color text and balloon text are drawn in: the main color for text, and black
    /// or white (whichever shows on the fill) for a speech balloon.
    pub fn text_color(&self) -> Rgba {
        match self.kind {
            ShapeKind::SpeechBalloon { .. } => contrast(self.balloon_fill()),
            _ => self.style.stroke,
        }
    }

    /// A speech balloon's body color: its fill, or white when it has none.
    pub(super) fn balloon_fill(&self) -> Rgba {
        if self.style.fill.0[3] > 0 { self.style.fill } else { Rgba::WHITE }
    }

    /// A speech balloon's text laid out as it is drawn, and where its top-left goes
    /// (image coordinates, before the balloon's rotation). `None` for other shapes.
    pub(super) fn balloon_text_layout(&self) -> Option<(crate::text::TextLayout, Point)> {
        let ShapeKind::SpeechBalloon { text, .. } = &self.kind else {
            return None;
        };
        let r = self.frect();
        let c = r.center();
        let size = self.font_size();
        let pad = size * BALLOON_PAD;
        let inner = (r.w() - 2.0 * pad).max(size * 2.0);
        let l = crate::text::layout_aligned(text, size, &self.style.font_family, self.style.bold, self.style.italic, Some(inner), self.style.text_align.factor());
        let tx = match self.style.text_align {
            TextAlign::Center => c.x - l.width / 2.0,
            TextAlign::Left => r.x0 + pad,
            TextAlign::Right => r.x1 - pad - l.width,
        };
        let ty = match self.style.text_valign {
            VAlign::Top => r.y0 + pad,
            VAlign::Middle => c.y - l.height / 2.0,
            VAlign::Bottom => r.y1 - pad - l.height,
        };
        Some((l, Point::new(tx, ty)))
    }

    /// The box a speech balloon's text takes up (before the balloon's rotation), if it
    /// has any text.
    pub(super) fn balloon_text_box(&self) -> Option<FRect> {
        let (l, at) = self.balloon_text_layout()?;
        l.path.as_ref()?;
        Some(FRect { x0: at.x, y0: at.y, x1: at.x + l.width, y1: at.y + l.height })
    }

    /// Grow a speech balloon so all of its text fits inside it, keeping its top-left
    /// corner where it is. Returns whether it changed; other shapes never do.
    pub fn grow_to_fit_text(&mut self) -> bool {
        let Some((l, _)) = self.balloon_text_layout() else {
            return false;
        };
        if l.path.is_none() {
            return false;
        }
        let r = self.frect();
        let pad = self.font_size() * BALLOON_PAD;
        let (w, h) = (r.w().max(l.width + 2.0 * pad), r.h().max(l.height + 2.0 * pad));
        if w <= r.w() + 0.01 && h <= r.h() + 0.01 {
            return false;
        }
        let corner = Point::new(r.x0 + w, r.y0 + h).rotate_around(r.center(), self.rot());
        self.drag_handle(Handle::BottomRight, corner, false);
        true
    }

    pub(super) fn stroke_w(&self) -> f32 {
        let w = if self.style.width.is_finite() { self.style.width.clamp(0.0, 500.0) } else { 4.0 };
        match self.kind {
            ShapeKind::Highlighter { .. } => w.max(1.0) * 3.0,
            _ => w,
        }
    }

    pub(super) fn font_size(&self) -> f32 {
        if self.style.font_size.is_finite() { self.style.font_size.clamp(4.0, 1024.0) } else { 24.0 }
    }

    pub(super) fn head_len(&self) -> f32 {
        let len = self.start.dist(self.end);
        (self.stroke_w() * 3.0 + 9.0).min(len * 0.5).max(1.0)
    }

    pub(super) fn step_radius(&self) -> f32 {
        (self.font_size() * 0.75).max(8.0)
    }

    pub(super) fn cursor_height(&self) -> f32 {
        (self.font_size() * 1.2).max(12.0)
    }

    /// Text box size (for Text shapes) including background padding.
    pub(super) fn text_box(&self) -> FRect {
        if let ShapeKind::Text { text, background, .. } = &self.kind {
            let l = crate::text::layout(text, self.font_size(), &self.style.font_family, self.style.bold, self.style.italic, None);
            let pad = if *background { self.font_size() * TEXT_PAD } else { 0.0 };
            let w = l.width.max(self.font_size() * 0.3);
            FRect {
                x0: self.start.x - pad,
                y0: self.start.y - pad,
                x1: self.start.x + w + pad,
                y1: self.start.y + l.height + pad,
            }
        } else {
            self.frect()
        }
    }

    /// The on-curve center point of a bent line/arrow (absolute), if any. Legacy
    /// `curved` arrows without an explicit bend use a gentle default.
    pub fn bend_point(&self) -> Option<Point> {
        if !self.is_line_like() {
            return None;
        }
        let rel = match (self.bend, &self.kind) {
            (Some(b), _) if b.x.is_finite() && b.y.is_finite() => b,
            (_, ShapeKind::Arrow { curved: true, .. }) => Point::new(0.5, 0.125),
            _ => return None,
        };
        let d = self.end.sub(self.start);
        Some(self.start.add(d.mul(rel.x)).add(d.perp().mul(rel.y)))
    }

    /// Where the center handle sits: the bend point, or the segment midpoint.
    pub fn center_handle(&self) -> Point {
        self.bend_point().unwrap_or_else(|| self.start.add(self.end).mul(0.5))
    }

    /// Set the bend so the line passes through `p` (absolute coordinates).
    pub fn set_bend_through(&mut self, p: Point) {
        let d = self.end.sub(self.start);
        let l2 = d.x * d.x + d.y * d.y;
        if l2 < 1e-6 {
            return;
        }
        let v = p.sub(self.start);
        let along = (v.x * d.x + v.y * d.y) / l2;
        let perp = d.perp();
        let across = (v.x * perp.x + v.y * perp.y) / l2;
        // Close to straight: snap back to a plain line.
        self.bend = if across.abs() * l2.sqrt() < 2.0 && (along - 0.5).abs() < 0.05 { None } else { Some(Point::new(along.clamp(0.05, 0.95), across)) };
        if let ShapeKind::Arrow { curved, .. } = &mut self.kind {
            *curved = false;
        }
    }

    /// Curve sample points for lines/arrows: a quadratic through the bend point.
    pub fn line_points(&self) -> Vec<Point> {
        let (a, b) = (self.start, self.end);
        let Some(h) = self.bend_point() else { return vec![a, b] };
        let d = b.sub(a);
        let l2 = d.x * d.x + d.y * d.y;
        let t0 = if l2 > 1e-6 { ((h.x - a.x) * d.x + (h.y - a.y) * d.y) / l2 } else { 0.5 };
        let t0 = t0.clamp(0.05, 0.95);
        // Control point so that B(t0) = h.
        let u0 = 1.0 - t0;
        let c = h.sub(a.mul(u0 * u0)).sub(b.mul(t0 * t0)).mul(1.0 / (2.0 * t0 * u0));
        (0..=32)
            .map(|i| {
                let t = i as f32 / 32.0;
                let u = 1.0 - t;
                a.mul(u * u).add(c.mul(2.0 * u * t)).add(b.mul(t * t))
            })
            .collect()
    }

    /// Absolute step pointer tip, if the step has one.
    pub fn step_tail(&self) -> Option<Point> {
        let t = self.tail.filter(|t| t.x.is_finite() && t.y.is_finite())?;
        matches!(self.kind, ShapeKind::Step { .. }).then(|| self.start.add(t.mul(self.step_radius())))
    }

    /// A copy scaled by `k` around the origin: geometry, stroke widths, fonts and effect
    /// sizes (used when the image is resized).
    pub fn scaled(&self, k: f32) -> Shape {
        self.scaled_xy(k, k)
    }

    /// Like [`Shape::scaled`] with separate factors across and down: positions follow the
    /// stretched image, while stroke widths, fonts and effect sizes use the average.
    pub fn scaled_xy(&self, kx: f32, ky: f32) -> Shape {
        let ok = |k: f32| if k.is_finite() && k > 0.0 { k } else { 1.0 };
        let (kx, ky) = (ok(kx), ok(ky));
        let k = (kx + ky) / 2.0;
        let at = |p: Point| Point::new(p.x * kx, p.y * ky);
        let mut o = self.clone();
        o.start = at(self.start);
        o.end = at(self.end);
        if let Some(pts) = o.points_mut() {
            for p in pts.iter_mut() {
                *p = at(*p);
            }
        }
        let center = o.frect().center();
        match &mut o.kind {
            ShapeKind::SpeechBalloon { tail, .. } => {
                // The tip is kept in the unrotated box's frame; what moves with the image
                // is where it shows.
                let rot = self.rot();
                *tail = at(tail.rotate_around(self.frect().center(), rot)).rotate_around(center, -rot);
            }
            ShapeKind::Clone { source } => {
                *source = Rect::new(
                    (source.x as f32 * kx).round() as i32,
                    (source.y as f32 * ky).round() as i32,
                    (source.w as f32 * kx).round() as i32,
                    (source.h as f32 * ky).round() as i32,
                )
            }
            _ => {}
        }
        // The bend and the step pointer are relative to a size: keep their points on the
        // same spot of a stretched image.
        if let (true, Some(b)) = (self.bend.is_some(), self.bend_point()) {
            let d = o.end.sub(o.start);
            let l2 = d.x * d.x + d.y * d.y;
            if l2 > 1e-6 {
                let (v, n) = (at(b).sub(o.start), d.perp());
                o.bend = Some(Point::new((v.x * d.x + v.y * d.y) / l2, (v.x * n.x + v.y * n.y) / l2));
            }
        }
        o.tail = self.tail.map(|t| Point::new(t.x * kx / k, t.y * ky / k));
        o.style.width *= k;
        o.style.font_size *= k;
        o.style.corner_radius *= k;
        if matches!(o.kind, ShapeKind::Blur | ShapeKind::Pixelate) {
            o.style.effect_strength *= k;
        }
        o.style.shadow_offset = o.style.shadow_offset.map(|(x, y)| (x * k, y * k));
        o.style.shadow_blur = o.style.shadow_blur.map(|b| b * k);
        o.style.outline_width = o.style.outline_width.map(|w| w * k);
        o
    }

    pub(super) fn bounds_f(&self) -> FRect {
        let hw = self.stroke_w() / 2.0;
        match &self.kind {
            ShapeKind::Line | ShapeKind::Arrow { .. } => {
                let pts = self.line_points();
                let mut r = FRect::from_pts(pts[0], pts[0]);
                for p in &pts[1..] {
                    r = r.union_pt(*p);
                }
                let head = if matches!(self.kind, ShapeKind::Arrow { head: ArrowHead::None, .. } | ShapeKind::Line) {
                    0.0
                } else {
                    self.head_len() * 0.5
                };
                r.expand(hw + head + 1.0)
            }
            ShapeKind::Freehand { points } | ShapeKind::FreehandArrow { points } | ShapeKind::Highlighter { points } => {
                let Some(first) = points.first() else { return FRect::from_pts(self.start, self.start).expand(hw) };
                let head = if matches!(self.kind, ShapeKind::FreehandArrow { .. }) { self.head_len() * 0.5 } else { 0.0 };
                points.iter().fold(FRect::from_pts(*first, *first), |r, p| r.union_pt(*p)).expand(hw + head + 1.0)
            }
            ShapeKind::Text { outline, .. } => {
                let ow = if *outline { self.style.outline_width.filter(|w| w.is_finite()).map(|w| w.clamp(0.0, 200.0)).unwrap_or(self.font_size() * 0.14) } else { 0.0 };
                self.text_box().rotated_aabb(self.rot()).expand(2.0 + ow / 2.0 + self.font_size() * 0.2)
            }
            ShapeKind::SpeechBalloon { tail, .. } => {
                let r = self.frect();
                let rot = self.rot();
                // The outline is drawn outside the body, in its full width.
                let mut b = r.rotated_aabb(rot).union_pt(tail.rotate_around(r.center(), rot)).expand(self.stroke_w() + 1.0);
                // Text too long for the body runs past it.
                if let Some(t) = self.balloon_text_box() {
                    for p in [Point::new(t.x0, t.y0), Point::new(t.x1, t.y0), Point::new(t.x1, t.y1), Point::new(t.x0, t.y1)] {
                        b = b.union_pt(p.rotate_around(r.center(), rot));
                    }
                }
                b
            }
            ShapeKind::Step { .. } => {
                let r = self.step_radius() * 1.12;
                let b = FRect::from_pts(self.start, self.start).expand(r + 1.0);
                match self.step_tail() {
                    Some(t) => b.union_pt(t).expand(1.0),
                    None => b,
                }
            }
            ShapeKind::Cursor => {
                let h = self.cursor_height();
                match self.style.cursor_type {
                    CursorType::Arrow | CursorType::AppStarting | CursorType::Help => {
                        FRect { x0: self.start.x - 2.0, y0: self.start.y - 2.0, x1: self.start.x + h * 0.95, y1: self.start.y + h * 1.15 }
                    }
                    CursorType::Hand => FRect { x0: self.start.x - h * 0.45, y0: self.start.y - 2.0, x1: self.start.x + h * 0.6, y1: self.start.y + h * 1.05 },
                    _ => FRect::from_pts(self.start, self.start).expand(h * 0.55 + 2.0),
                }
            }
            ShapeKind::Magnify => self.frect().expand(self.stroke_w().max(1.0) / 2.0 + 1.0),
            _ => self.frect().rotated_aabb(self.rot()).expand(hw),
        }
    }

    /// Axis-aligned bounds in image coordinates, including stroke and arrow heads.
    pub fn bounds(&self) -> Rect {
        self.bounds_f().to_rect()
    }

    /// Whether `p` (image coordinates) is on/in the shape.
    pub fn hit_test(&self, p: Point, tolerance: f32) -> bool {
        let tol = tolerance.max(0.0);
        let hw = self.stroke_w() / 2.0;
        let rot = self.rot();
        let local = if rot != 0.0 { p.rotate_around(self.frect().center(), -rot) } else { p };
        match &self.kind {
            ShapeKind::Line | ShapeKind::Arrow { .. } => {
                dist_to_polyline(p, &self.line_points()) <= tol + hw.max(self.head_len() * 0.3)
            }
            ShapeKind::Freehand { points } | ShapeKind::FreehandArrow { points } | ShapeKind::Highlighter { points } => dist_to_polyline(p, points) <= tol + hw,
            ShapeKind::Ellipse => {
                let r = self.frect().expand(hw + tol);
                let c = r.center();
                let (rx, ry) = (r.w() / 2.0, r.h() / 2.0);
                rx > 0.0 && ry > 0.0 && ((local.x - c.x) / rx).powi(2) + ((local.y - c.y) / ry).powi(2) <= 1.0
            }
            ShapeKind::Step { .. } => {
                p.dist(self.start) <= self.step_radius() + tol
                    || self.step_tail().is_some_and(|t| dist_to_segment(p, self.start, t) <= tol + self.step_radius() * 0.3)
            }
            ShapeKind::Text { .. } => {
                let unrot = if rot != 0.0 { p.rotate_around(self.text_box().center(), -rot) } else { p };
                self.text_box().expand(tol).contains(unrot)
            }
            ShapeKind::SpeechBalloon { tail, .. } => {
                let r = self.frect();
                r.expand(hw + tol).contains(local) || dist_to_segment(local, r.center(), *tail) <= tol + hw + 6.0
            }
            ShapeKind::Cursor | ShapeKind::Magnify => self.bounds_f().expand(tol).contains(p),
            _ => self.frect().expand(hw + tol).contains(local),
        }
    }

    pub fn translate(&mut self, dx: f32, dy: f32) {
        let d = Point::new(dx, dy);
        self.start = self.start.add(d);
        self.end = self.end.add(d);
        if let Some(pts) = self.points_mut() {
            for p in pts {
                *p = p.add(d);
            }
        }
        if let ShapeKind::SpeechBalloon { tail, .. } = &mut self.kind {
            *tail = tail.add(d);
        }
    }

    /// Resize/edit handles and their positions (image coordinates).
    pub fn handles(&self) -> Vec<(Handle, Point)> {
        if self.is_line_like() {
            return vec![(Handle::Start, self.start), (Handle::Center, self.center_handle()), (Handle::End, self.end)];
        }
        let r = match &self.kind {
            ShapeKind::Step { .. } => {
                let tip = self.step_tail().unwrap_or_else(|| self.start.add(Point::new(1.0, 1.0).mul(self.step_radius() * 1.25)));
                return vec![(Handle::Tail, tip)];
            }
            ShapeKind::Text { .. } | ShapeKind::Cursor => return Vec::new(),
            ShapeKind::Freehand { points } | ShapeKind::FreehandArrow { points } | ShapeKind::Highlighter { points } => match points.first() {
                Some(f) => points.iter().fold(FRect::from_pts(*f, *f), |r, p| r.union_pt(*p)),
                None => return Vec::new(),
            },
            _ => self.frect(),
        };
        let c = r.center();
        let rot = self.rot();
        let mut v: Vec<(Handle, Point)> = [
            (Handle::TopLeft, Point::new(r.x0, r.y0)),
            (Handle::Top, Point::new(c.x, r.y0)),
            (Handle::TopRight, Point::new(r.x1, r.y0)),
            (Handle::Right, Point::new(r.x1, c.y)),
            (Handle::BottomRight, Point::new(r.x1, r.y1)),
            (Handle::Bottom, Point::new(c.x, r.y1)),
            (Handle::BottomLeft, Point::new(r.x0, r.y1)),
            (Handle::Left, Point::new(r.x0, c.y)),
        ]
        .into_iter()
        .map(|(h, p)| (h, p.rotate_around(c, rot)))
        .collect();
        if let ShapeKind::SpeechBalloon { tail, .. } = &self.kind {
            v.push((Handle::Tail, tail.rotate_around(c, rot)));
        }
        v
    }

    /// Whether the shape gets a rotation handle: boxes, text and pictures. Areas that
    /// filter what is under them (blur, pixelate, magnify, highlight…) stay upright.
    pub fn can_rotate(&self) -> bool {
        self.rotatable()
            && matches!(
                self.kind,
                ShapeKind::Rectangle | ShapeKind::Ellipse | ShapeKind::Text { .. } | ShapeKind::SpeechBalloon { .. } | ShapeKind::Image { .. } | ShapeKind::Emoji { .. }
            )
    }

    /// The box rotation turns around.
    fn rotation_box(&self) -> FRect {
        let r = if matches!(self.kind, ShapeKind::Text { .. }) { self.text_box() } else { self.frect() };
        FRect { x0: r.x0.min(r.x1), y0: r.y0.min(r.y1), x1: r.x0.max(r.x1), y1: r.y0.max(r.y1) }
    }

    /// Where the rotation handle sits: `gap` image pixels above the middle of the top
    /// edge, turned with the shape. `None` when the shape doesn't rotate.
    pub fn rotate_handle(&self, gap: f32) -> Option<Point> {
        if !self.can_rotate() {
            return None;
        }
        let r = self.rotation_box();
        let c = r.center();
        Some(Point::new(c.x, r.y0 - gap.max(0.0)).rotate_around(c, self.rot()))
    }

    /// The point the shape turns around.
    pub fn rotation_center(&self) -> Point {
        self.rotation_box().center()
    }

    /// Turn the shape so its top faces `to` (15° steps with `snap`).
    pub fn rotate_to(&mut self, to: Point, snap: bool) {
        let c = self.rotation_box().center();
        let v = to.sub(c);
        if v.len() < 1e-3 {
            return;
        }
        let mut deg = v.y.atan2(v.x).to_degrees() + 90.0;
        if snap {
            deg = (deg / 15.0).round() * 15.0;
        }
        self.rotation = super::turn::wrap_degrees(deg);
    }

    /// Move handle `h` to `to`. `keep_ratio` keeps the aspect ratio for corner handles
    /// and snaps lines to 15° increments.
    ///
    /// While dragging, call this on a copy of the shape as it was when the drag began:
    /// dragged past the opposite side a box flips, so `h` names another corner of the result.
    pub fn drag_handle(&mut self, h: Handle, to: Point, keep_ratio: bool) {
        match h {
            Handle::Rotate => {
                self.rotate_to(to, keep_ratio);
                return;
            }
            Handle::Start | Handle::End => {
                let (fixed, moving) = if h == Handle::Start { (self.end, &mut self.start) } else { (self.start, &mut self.end) };
                let mut t = to;
                if keep_ratio {
                    let d = to.sub(fixed);
                    let ang = d.y.atan2(d.x);
                    let snap = (ang / 15f32.to_radians()).round() * 15f32.to_radians();
                    let l = d.len();
                    t = fixed.add(Point::new(snap.cos() * l, snap.sin() * l));
                }
                *moving = t;
                return;
            }
            Handle::Center => {
                self.set_bend_through(to);
                return;
            }
            Handle::Tail => {
                let local = to.rotate_around(self.frect().center(), -self.rot());
                if let ShapeKind::SpeechBalloon { tail, .. } = &mut self.kind {
                    *tail = local;
                } else if matches!(self.kind, ShapeKind::Step { .. }) {
                    let r = self.step_radius();
                    let rel = to.sub(self.start).mul(1.0 / r);
                    // Dropped back onto the circle: no pointer.
                    self.tail = (rel.len() > 1.05).then_some(rel);
                }
                return;
            }
            _ => {}
        }
        let old = match self.points() {
            Some(pts) if !pts.is_empty() => pts.iter().fold(FRect::from_pts(pts[0], pts[0]), |r, p| r.union_pt(*p)),
            _ => self.frect(),
        };
        let to = if self.rot() != 0.0 { to.rotate_around(old.center(), -self.rot()) } else { to };
        let mut r = old;
        match h {
            Handle::TopLeft => {
                r.x0 = to.x;
                r.y0 = to.y;
            }
            Handle::Top => r.y0 = to.y,
            Handle::TopRight => {
                r.x1 = to.x;
                r.y0 = to.y;
            }
            Handle::Right => r.x1 = to.x,
            Handle::BottomRight => {
                r.x1 = to.x;
                r.y1 = to.y;
            }
            Handle::Bottom => r.y1 = to.y,
            Handle::BottomLeft => {
                r.x0 = to.x;
                r.y1 = to.y;
            }
            Handle::Left => r.x0 = to.x,
            _ => {}
        }
        let corner = matches!(h, Handle::TopLeft | Handle::TopRight | Handle::BottomRight | Handle::BottomLeft);
        if keep_ratio && corner && old.w() > 0.0 && old.h() > 0.0 {
            let s = (r.w().abs() / old.w()).max(r.h().abs() / old.h());
            let (nw, nh) = (old.w() * s * r.w().signum(), old.h() * s * r.h().signum());
            match h {
                Handle::TopLeft => {
                    r.x0 = r.x1 - nw;
                    r.y0 = r.y1 - nh;
                }
                Handle::TopRight => {
                    r.x1 = r.x0 + nw;
                    r.y0 = r.y1 - nh;
                }
                Handle::BottomRight => {
                    r.x1 = r.x0 + nw;
                    r.y1 = r.y0 + nh;
                }
                _ => {
                    r.x0 = r.x1 - nw;
                    r.y1 = r.y0 + nh;
                }
            }
        }
        if let Some(pts) = self.points_mut() {
            let sx = if old.w() > 1e-3 { r.w() / old.w() } else { 1.0 };
            let sy = if old.h() > 1e-3 { r.h() / old.h() } else { 1.0 };
            for p in pts.iter_mut() {
                p.x = r.x0 + (p.x - old.x0) * sx;
                p.y = r.y0 + (p.y - old.y0) * sy;
            }
            if let (Some(f), Some(l)) = (pts.first().copied(), pts.last().copied()) {
                self.start = f;
                self.end = l;
            }
        } else {
            let rot = self.rot();
            let (c, mut at) = (old.center(), r.center());
            if rot != 0.0 {
                // The box turns around its own center, which just moved: shift it so the
                // sides that aren't dragged stay where they are.
                let moved = at.rotate_around(c, rot);
                let d = moved.sub(at);
                r = FRect { x0: r.x0 + d.x, y0: r.y0 + d.y, x1: r.x1 + d.x, y1: r.y1 + d.y };
                at = moved;
            }
            self.start = Point::new(r.x0, r.y0);
            self.end = Point::new(r.x1, r.y1);
            if rot != 0.0
                && let ShapeKind::SpeechBalloon { tail, .. } = &mut self.kind
            {
                *tail = tail.rotate_around(c, rot).rotate_around(at, -rot);
            }
        }
    }
}
