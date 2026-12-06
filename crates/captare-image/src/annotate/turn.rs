//! Rotating and flipping a document by quarter turns while its shapes stay editable:
//! the base image turns, and every shape, the crop and clone sources move with it.

use super::*;

/// A quarter-turn rotation or a mirror of the whole image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Turn {
    /// 90° clockwise.
    Cw,
    /// 90° counter-clockwise.
    Ccw,
    /// 180°.
    Half,
    /// Mirror left to right.
    FlipH,
    /// Mirror top to bottom.
    FlipV,
}

impl Turn {
    /// Where a point of a `w`×`h` image lands.
    fn point(self, p: Point, w: f32, h: f32) -> Point {
        match self {
            Turn::Cw => Point::new(h - p.y, p.x),
            Turn::Ccw => Point::new(p.y, w - p.x),
            Turn::Half => Point::new(w - p.x, h - p.y),
            Turn::FlipH => Point::new(w - p.x, p.y),
            Turn::FlipV => Point::new(p.x, h - p.y),
        }
    }

    /// A direction (no position) after the turn.
    fn vector(self, v: Point) -> Point {
        match self {
            Turn::Cw => Point::new(-v.y, v.x),
            Turn::Ccw => Point::new(v.y, -v.x),
            Turn::Half => Point::new(-v.x, -v.y),
            Turn::FlipH => Point::new(-v.x, v.y),
            Turn::FlipV => Point::new(v.x, -v.y),
        }
    }

    fn mirrors(self) -> bool {
        matches!(self, Turn::FlipH | Turn::FlipV)
    }

    fn degrees(self) -> f32 {
        match self {
            Turn::Cw => 90.0,
            Turn::Ccw => -90.0,
            Turn::Half => 180.0,
            Turn::FlipH | Turn::FlipV => 0.0,
        }
    }

    fn rect(self, r: Rect, w: f32, h: f32) -> Rect {
        let a = self.point(Point::new(r.x as f32, r.y as f32), w, h);
        let b = self.point(Point::new((r.x + r.w) as f32, (r.y + r.h) as f32), w, h);
        let (x0, y0) = (a.x.min(b.x).round() as i32, a.y.min(b.y).round() as i32);
        let (x1, y1) = (a.x.max(b.x).round() as i32, a.y.max(b.y).round() as i32);
        Rect::new(x0, y0, x1 - x0, y1 - y0)
    }

    /// The image turned.
    pub fn image(self, img: &RgbaImage) -> RgbaImage {
        match self {
            Turn::Cw => crate::ops::rotate_90_cw(img),
            Turn::Ccw => crate::ops::rotate_90_ccw(img),
            Turn::Half => crate::ops::rotate_180(img),
            Turn::FlipH => crate::ops::flip_horizontal(img),
            Turn::FlipV => crate::ops::flip_vertical(img),
        }
    }
}

/// An angle in (-180, 180].
pub(super) fn wrap_degrees(deg: f32) -> f32 {
    if !deg.is_finite() {
        return 0.0;
    }
    let mut d = deg % 360.0;
    if d > 180.0 {
        d -= 360.0;
    } else if d <= -180.0 {
        d += 360.0;
    }
    d
}

impl Shape {
    /// This shape after turning a `w`×`h` image. Text, pictures, emoji and the pointer
    /// keep their size and turn with the image (text is never mirrored: a flip moves it
    /// and mirrors its angle); everything else has its points moved.
    pub fn turned(&self, t: Turn, w: f32, h: f32) -> Shape {
        let mut s = self.clone();
        let rot = s.rotation;
        let new_rot = if t.mirrors() { wrap_degrees(-rot) } else { wrap_degrees(rot + t.degrees()) };
        if matches!(s.kind, ShapeKind::Text { .. } | ShapeKind::Image { .. } | ShapeKind::Emoji { .. } | ShapeKind::Cursor) {
            let c = match s.kind {
                ShapeKind::Text { .. } => s.text_box().center(),
                ShapeKind::Cursor => s.start,
                _ => s.frect().center(),
            };
            let d = t.point(c, w, h).sub(c);
            s.translate(d.x, d.y);
            s.rotation = new_rot;
            return s;
        }
        s.start = t.point(s.start, w, h);
        s.end = t.point(s.end, w, h);
        if let Some(pts) = s.points_mut() {
            for p in pts.iter_mut() {
                *p = t.point(*p, w, h);
            }
        }
        match &mut s.kind {
            ShapeKind::SpeechBalloon { tail, .. } => *tail = t.point(*tail, w, h),
            ShapeKind::Clone { source } => *source = t.rect(*source, w, h),
            _ => {}
        }
        if let Some(tail) = s.tail {
            s.tail = Some(t.vector(tail));
        }
        // The bend is measured across the line: a mirror puts it on the other side.
        if t.mirrors()
            && let Some(b) = s.bend.as_mut()
        {
            b.y = -b.y;
        }
        // A box turned by a quarter keeps its angle (its corners moved); a mirrored one
        // leans the other way.
        s.rotation = if t.mirrors() { wrap_degrees(-rot) } else { rot };
        s
    }
}

impl Document {
    /// Turn the image and everything on it; `turned` is [`Turn::image`] of the base
    /// (made by the caller, possibly in the background).
    pub fn turn(&mut self, t: Turn, turned: RgbaImage) {
        let (w, h) = (self.base.width() as f32, self.base.height() as f32);
        self.shapes = self.shapes.iter().map(|s| s.turned(t, w, h)).collect();
        self.crop = self.crop.map(|c| t.rect(c, w, h));
        self.set_base(turned);
    }

    /// Replace the base image (same coordinates: an effect that keeps the size), keeping
    /// the shapes and crop.
    pub fn set_base(&mut self, base: RgbaImage) {
        self.base = Arc::new(base);
        if let Ok(mut c) = self.base_cache.lock() {
            c.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect_shape(x0: f32, y0: f32, x1: f32, y1: f32) -> Shape {
        Shape::new(ShapeKind::Rectangle, Point::new(x0, y0), Point::new(x1, y1), Style::default())
    }

    #[test]
    fn quarter_turns_move_shapes_with_the_image() {
        let base = RgbaImage::new(100, 50);
        let mut d = Document::new(base.clone());
        d.shapes.push(rect_shape(10.0, 5.0, 30.0, 15.0));
        d.crop = Some(Rect::new(0, 0, 50, 50));
        d.turn(Turn::Cw, Turn::Cw.image(&base));
        assert_eq!((d.base.width(), d.base.height()), (50, 100));
        let r = d.shapes[0].frect();
        assert_eq!((r.x0.min(r.x1), r.y0.min(r.y1), r.x0.max(r.x1), r.y0.max(r.y1)), (35.0, 10.0, 45.0, 30.0));
        assert_eq!(d.crop, Some(Rect::new(0, 0, 50, 50)));
        // Four quarter turns: back where it started.
        for _ in 0..3 {
            let b = d.base.as_ref().clone();
            d.turn(Turn::Cw, Turn::Cw.image(&b));
        }
        let r = d.shapes[0].frect();
        assert_eq!((r.x0.min(r.x1), r.y0.min(r.y1), r.x0.max(r.x1), r.y0.max(r.y1)), (10.0, 5.0, 30.0, 15.0));
    }

    #[test]
    fn flips_mirror_angles_and_bends_and_keep_text_upright() {
        let mut s = rect_shape(10.0, 10.0, 20.0, 20.0);
        s.rotation = 30.0;
        assert_eq!(s.turned(Turn::FlipH, 100.0, 100.0).rotation, -30.0);
        assert_eq!(s.turned(Turn::Cw, 100.0, 100.0).rotation, 30.0);
        let mut line = Shape::new(ShapeKind::Line, Point::new(0.0, 0.0), Point::new(10.0, 0.0), Style::default());
        line.bend = Some(Point::new(0.5, 0.2));
        assert_eq!(line.turned(Turn::FlipV, 100.0, 100.0).bend, Some(Point::new(0.5, -0.2)));
        let text = Shape::new(ShapeKind::Text { text: "Hi".into(), background: false, outline: false }, Point::new(10.0, 10.0), Point::new(10.0, 10.0), Style::default());
        let tt = text.turned(Turn::Ccw, 100.0, 60.0);
        assert_eq!(tt.rotation, -90.0);
        let (c0, c1) = (text.text_box().center(), tt.text_box().center());
        assert!((c1.x - c0.y).abs() < 0.01 && (c1.y - (100.0 - c0.x)).abs() < 0.01);
        assert_eq!(wrap_degrees(270.0), -90.0);
        assert_eq!(wrap_degrees(-180.0), 180.0);
    }
}
