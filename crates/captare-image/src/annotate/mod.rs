//! Annotation document model and renderer (the image editor's engine).
//!
//! Shapes live in *image pixel coordinates* of the base image. The document can be
//! cropped and padded; [`Document::render`] produces the full-resolution export and
//! [`Document::render_scaled`] a fast preview at any zoom. Every vector shape is drawn
//! anti-aliased with `tiny-skia`, optionally with a soft drop shadow; region effects
//! (blur, pixelate, magnify, spotlight) operate on what has been composited so far, so
//! they also hide annotations beneath them.

use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result};
use captare_core::Rect;
use image::RgbaImage;
use serde::{Deserialize, Serialize};
use tiny_skia::{
    BlendMode, FillRule, FilterQuality, IntRect, LineCap, LineJoin, Mask, Paint, Path, PathBuilder,
    PixmapPaint, PremultipliedColorU8, Stroke, Transform,
};

use crate::effects::{blur_pixmap, pixelate, rounded_rect};
use crate::{from_pixmap, skia_color, to_pixmap, Rgba};

mod document;
mod image_cache;
mod render;
mod shape;
mod turn;
mod undo;
#[cfg(test)]
mod parity_tests;

pub use document::{Document, Patch};
/// Re-exported for UIs that keep rendered layers ([`Document::render_pixmap_without`]).
pub use tiny_skia::Pixmap;
pub use turn::Turn;
pub use undo::UndoStack;
use render::*;

// ---------------------------------------------------------------------------------------
// Model

#[derive(Clone, Copy, PartialEq, Debug, Default, Serialize, Deserialize)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

impl Point {
    pub const fn new(x: f32, y: f32) -> Point {
        Point { x, y }
    }
    pub fn dist(self, o: Point) -> f32 {
        ((self.x - o.x).powi(2) + (self.y - o.y).powi(2)).sqrt()
    }
    fn sub(self, o: Point) -> Point {
        Point::new(self.x - o.x, self.y - o.y)
    }
    fn add(self, o: Point) -> Point {
        Point::new(self.x + o.x, self.y + o.y)
    }
    fn mul(self, k: f32) -> Point {
        Point::new(self.x * k, self.y * k)
    }
    fn len(self) -> f32 {
        (self.x * self.x + self.y * self.y).sqrt()
    }
    fn norm(self) -> Point {
        let l = self.len();
        if l > 1e-6 { self.mul(1.0 / l) } else { Point::new(1.0, 0.0) }
    }
    fn perp(self) -> Point {
        Point::new(-self.y, self.x)
    }
    fn rotate_around(self, c: Point, deg: f32) -> Point {
        if deg == 0.0 {
            return self;
        }
        let (s, co) = deg.to_radians().sin_cos();
        let d = self.sub(c);
        Point::new(c.x + d.x * co - d.y * s, c.y + d.x * s + d.y * co)
    }
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Style {
    /// Main color: outlines, lines, text, step circles, highlighter.
    pub stroke: Rgba,
    /// Fill color for rectangles/ellipses, text background, speech balloons.
    pub fill: Rgba,
    /// Stroke width in image pixels.
    pub width: f32,
    pub shadow: bool,
    pub font_size: f32,
    pub font_family: String,
    pub bold: bool,
    pub italic: bool,
    pub corner_radius: f32,
    /// Blur radius (Blur), block size (Pixelate), zoom factor 1-16 (Magnify),
    /// dim strength 0-100 (Spotlight).
    pub effect_strength: f32,
    /// Dashed outlines (rectangles, ellipses, lines, arrows). Kept for older documents;
    /// `border_style` is the full setting (a `Solid` style with `dashed` set draws `Dash`).
    pub dashed: bool,
    pub step_style: StepStyle,
    pub border_style: BorderStyle,
    /// Horizontal alignment of Text and SpeechBalloon lines.
    pub text_align: TextAlign,
    /// Pointer drawn by the Cursor tool.
    pub cursor_type: CursorType,
    /// Drop shadow color (alpha = opacity).
    pub shadow_color: Rgba,
    /// Shadow offset in image pixels; `None` = automatic from the stroke width.
    pub shadow_offset: Option<(f32, f32)>,
    /// Shadow blur radius in image pixels; `None` = automatic.
    pub shadow_blur: Option<f32>,
    /// Underlined Text and SpeechBalloon lines.
    pub underline: bool,
    /// Vertical placement of SpeechBalloon text.
    pub text_valign: VAlign,
    /// Text outline color; `None` = black or white, whichever contrasts with the text.
    pub outline_color: Option<Rgba>,
    /// Text outline width in image pixels; `None` = automatic (14% of the font size).
    pub outline_width: Option<f32>,
    /// Smart Eraser: the colour picked under the point it was started from, kept when the
    /// shape is moved or reshaped. `None` (older documents): read from the picture there.
    pub picked_color: Option<Rgba>,
    /// Resampling for inserted images (ShareX "Interpolation mode").
    pub image_filter: ImageFilter,
    pub arrow_style: ArrowStyle,
}

/// Vertical text alignment (ShareX `AlignmentVertical`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum VAlign {
    Top,
    #[default]
    Middle,
    Bottom,
}

/// Resampling filter for Image shapes (ShareX `ImageInterpolationMode`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum ImageFilter {
    Nearest,
    Bilinear,
    #[default]
    Bicubic,
}

impl ImageFilter {
    fn quality(self) -> FilterQuality {
        match self {
            ImageFilter::Nearest => FilterQuality::Nearest,
            ImageFilter::Bilinear => FilterQuality::Bilinear,
            ImageFilter::Bicubic => FilterQuality::Bicubic,
        }
    }
}

/// Outline dash pattern (ShareX `BorderStyle`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum BorderStyle {
    #[default]
    Solid,
    Dash,
    Dot,
    DashDot,
    DashDotDot,
}

/// Text alignment (ShareX `TextHorizontalAlignment`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum TextAlign {
    #[default]
    Left,
    Center,
    Right,
}

impl TextAlign {
    pub fn factor(self) -> f32 {
        match self {
            TextAlign::Left => 0.0,
            TextAlign::Center => 0.5,
            TextAlign::Right => 1.0,
        }
    }
}

/// Mouse pointer kinds for the Cursor tool (ShareX `CursorType`, vector-drawn).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum CursorType {
    #[default]
    Arrow,
    Hand,
    IBeam,
    Cross,
    Wait,
    AppStarting,
    Help,
    No,
    SizeAll,
    SizeNS,
    SizeWE,
    SizeNWSE,
    SizeNESW,
    UpArrow,
}

impl CursorType {
    pub fn all() -> &'static [CursorType] {
        use CursorType::*;
        &[Arrow, Hand, IBeam, Cross, Wait, AppStarting, Help, No, SizeAll, SizeNS, SizeWE, SizeNWSE, SizeNESW, UpArrow]
    }
}

impl Default for Style {
    fn default() -> Self {
        Self {
            stroke: Rgba([0xef, 0x44, 0x44, 255]),
            fill: Rgba::TRANSPARENT,
            width: 4.0,
            shadow: true,
            font_size: 24.0,
            font_family: "sans-serif".into(),
            bold: false,
            italic: false,
            corner_radius: 0.0,
            effect_strength: 10.0,
            dashed: false,
            step_style: StepStyle::Number,
            border_style: BorderStyle::Solid,
            text_align: TextAlign::Left,
            cursor_type: CursorType::Arrow,
            shadow_color: Rgba([0, 0, 0, 105]),
            shadow_offset: None,
            shadow_blur: None,
            underline: false,
            text_valign: VAlign::Middle,
            outline_color: None,
            outline_width: None,
            picked_color: None,
            image_filter: ImageFilter::Bicubic,
            arrow_style: ArrowStyle::Classic,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum ArrowHead {
    None,
    #[default]
    End,
    Start,
    Both,
}

/// How an arrow is drawn.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum ArrowStyle {
    /// A head with a notch at its back.
    #[default]
    Classic,
    /// A plain triangle.
    Triangle,
    /// Two strokes, not filled.
    Open,
    /// The shaft grows from a point to the head.
    Tapered,
}

/// How step markers are numbered.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum StepStyle {
    #[default]
    Number,
    UpperLetter,
    LowerLetter,
    UpperRoman,
    LowerRoman,
}

impl StepStyle {
    pub fn label(self, n: u32) -> String {
        fn letters(mut n: u32) -> String {
            let mut out = Vec::new();
            while n > 0 {
                n -= 1;
                out.push(b'A' + (n % 26) as u8);
                n /= 26;
            }
            out.reverse();
            String::from_utf8(out).unwrap_or_default()
        }
        fn roman(mut n: u32) -> String {
            const T: [(u32, &str); 13] = [
                (1000, "M"), (900, "CM"), (500, "D"), (400, "CD"), (100, "C"), (90, "XC"),
                (50, "L"), (40, "XL"), (10, "X"), (9, "IX"), (5, "V"), (4, "IV"), (1, "I"),
            ];
            let mut s = String::new();
            for (v, r) in T {
                while n >= v {
                    s.push_str(r);
                    n -= v;
                }
            }
            s
        }
        let n = n.max(1);
        match self {
            StepStyle::Number => n.to_string(),
            StepStyle::UpperLetter => letters(n),
            StepStyle::LowerLetter => letters(n).to_lowercase(),
            StepStyle::UpperRoman => roman(n.min(3999)),
            StepStyle::LowerRoman => roman(n.min(3999)).to_lowercase(),
        }
    }
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ShapeKind {
    Rectangle,
    Ellipse,
    Line,
    Arrow { head: ArrowHead, curved: bool },
    Freehand { points: Vec<Point> },
    /// Freehand stroke with an arrowhead at its end.
    FreehandArrow { points: Vec<Point> },
    /// Marker stroke, drawn 3× `width`, multiplied onto the image.
    Highlighter { points: Vec<Point> },
    /// Rectangle filled with the base image color under `start`.
    SmartEraser,
    /// `start` is the top-left of the text.
    Text { text: String, background: bool, outline: bool },
    SpeechBalloon { text: String, tail: Point },
    /// Numbered circle centered on `start`.
    Step { number: u32 },
    Blur,
    Pixelate,
    /// Marker rectangle, multiplied onto the image.
    Highlight,
    Magnify,
    Spotlight,
    Image {
        #[serde(with = "b64")]
        png: Arc<Vec<u8>>,
    },
    /// Mouse pointer drawn with its tip at `start` (shape from `Style::cursor_type`).
    Cursor,
    /// Copy of the base-image area `source` (image coordinates) drawn into the shape's
    /// rectangle (ShareX "Clone" tool).
    Clone { source: Rect },
    /// Color emoji scaled into the shape's rectangle.
    Emoji { emoji: String },
}

impl ShapeKind {
    /// Its name for the log, without what it holds (typed text is private).
    pub fn name(&self) -> &'static str {
        match self {
            ShapeKind::Rectangle => "rectangle",
            ShapeKind::Ellipse => "ellipse",
            ShapeKind::Line => "line",
            ShapeKind::Arrow { .. } => "arrow",
            ShapeKind::Freehand { .. } => "freehand line",
            ShapeKind::FreehandArrow { .. } => "freehand arrow",
            ShapeKind::Highlighter { .. } => "highlighter stroke",
            ShapeKind::SmartEraser => "smart eraser",
            ShapeKind::Text { .. } => "text",
            ShapeKind::SpeechBalloon { .. } => "speech balloon",
            ShapeKind::Step { .. } => "step",
            ShapeKind::Blur => "blur",
            ShapeKind::Pixelate => "pixelate",
            ShapeKind::Highlight => "highlight",
            ShapeKind::Magnify => "magnify",
            ShapeKind::Spotlight => "spotlight",
            ShapeKind::Image { .. } => "image",
            ShapeKind::Cursor => "cursor",
            ShapeKind::Clone { .. } => "clone",
            ShapeKind::Emoji { .. } => "emoji",
        }
    }
}

mod b64 {
    use std::sync::Arc;

    use base64::Engine;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &Arc<Vec<u8>>, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&base64::engine::general_purpose::STANDARD.encode(v.as_slice()))
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Arc<Vec<u8>>, D::Error> {
        let s = String::deserialize(d)?;
        base64::engine::general_purpose::STANDARD.decode(s).map(Arc::new).map_err(serde::de::Error::custom)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Handle {
    TopLeft,
    Top,
    TopRight,
    Right,
    BottomRight,
    Bottom,
    BottomLeft,
    Left,
    Start,
    End,
    /// Line/arrow center point (bends the line).
    Center,
    /// Speech balloon or step pointer tip.
    Tail,
    /// Turns the shape around its center ([`Shape::rotate_handle`]).
    Rotate,
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Shape {
    pub id: u64,
    pub kind: ShapeKind,
    pub start: Point,
    pub end: Point,
    pub style: Style,
    /// Rotation in degrees around the shape's center (rect-like shapes, text, images).
    #[serde(default)]
    pub rotation: f32,
    /// Line/Arrow center point the line curves through (ShareX "center points"), in
    /// segment-relative coordinates: `x` along start→end (0-1), `y` perpendicular as a
    /// fraction of the length. Relative, so it survives moves and scaling unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bend: Option<Point>,
    /// Step pointer tip relative to the circle centre, in step radii (ShareX step tail).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tail: Option<Point>,
}

/// Normalized f32 rectangle helper.
#[derive(Clone, Copy, Debug, PartialEq)]
struct FRect {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
}

impl FRect {
    fn from_pts(a: Point, b: Point) -> FRect {
        FRect { x0: a.x.min(b.x), y0: a.y.min(b.y), x1: a.x.max(b.x), y1: a.y.max(b.y) }
    }
    fn w(&self) -> f32 {
        self.x1 - self.x0
    }
    fn h(&self) -> f32 {
        self.y1 - self.y0
    }
    fn center(&self) -> Point {
        Point::new((self.x0 + self.x1) / 2.0, (self.y0 + self.y1) / 2.0)
    }
    fn expand(&self, m: f32) -> FRect {
        FRect { x0: self.x0 - m, y0: self.y0 - m, x1: self.x1 + m, y1: self.y1 + m }
    }
    fn union_pt(&self, p: Point) -> FRect {
        FRect { x0: self.x0.min(p.x), y0: self.y0.min(p.y), x1: self.x1.max(p.x), y1: self.y1.max(p.y) }
    }
    fn contains(&self, p: Point) -> bool {
        p.x >= self.x0 && p.x <= self.x1 && p.y >= self.y0 && p.y <= self.y1
    }
    fn to_rect(self) -> Rect {
        let x0 = self.x0.floor() as i32;
        let y0 = self.y0.floor() as i32;
        Rect::new(x0, y0, self.x1.ceil() as i32 - x0, self.y1.ceil() as i32 - y0)
    }
    fn skia(&self) -> Option<tiny_skia::Rect> {
        tiny_skia::Rect::from_ltrb(self.x0, self.y0, self.x1, self.y1)
    }
    fn rotated_aabb(&self, deg: f32) -> FRect {
        if deg == 0.0 {
            return *self;
        }
        let c = self.center();
        let pts = [
            Point::new(self.x0, self.y0),
            Point::new(self.x1, self.y0),
            Point::new(self.x1, self.y1),
            Point::new(self.x0, self.y1),
        ]
        .map(|p| p.rotate_around(c, deg));
        let mut r = FRect::from_pts(pts[0], pts[0]);
        for p in &pts[1..] {
            r = r.union_pt(*p);
        }
        r
    }
}

fn dist_to_segment(p: Point, a: Point, b: Point) -> f32 {
    let ab = b.sub(a);
    let l2 = ab.x * ab.x + ab.y * ab.y;
    if l2 < 1e-9 {
        return p.dist(a);
    }
    let t = ((p.x - a.x) * ab.x + (p.y - a.y) * ab.y) / l2;
    p.dist(a.add(ab.mul(t.clamp(0.0, 1.0))))
}

fn dist_to_polyline(p: Point, pts: &[Point]) -> f32 {
    match pts.len() {
        0 => f32::INFINITY,
        1 => p.dist(pts[0]),
        _ => pts.windows(2).map(|w| dist_to_segment(p, w[0], w[1])).fold(f32::INFINITY, f32::min),
    }
}

const TEXT_PAD: f32 = 0.3; // × font size, for text backgrounds
/// Space around a speech balloon's text, × font size (the renderer wraps the text inside it).
pub const BALLOON_PAD: f32 = 0.6;

#[cfg(test)]
mod tests {
    use super::*;

    fn doc() -> Document {
        Document::new(RgbaImage::from_fn(200, 100, |x, y| image::Rgba([x as u8, y as u8 * 2, 128, 255])))
    }

    fn shape(kind: ShapeKind, a: (f32, f32), b: (f32, f32)) -> Shape {
        Shape::new(kind, Point::new(a.0, a.1), Point::new(b.0, b.1), Style::default())
    }

    #[test]
    fn a_highlight_drawn_live_looks_like_the_finished_one() {
        // A green highlight (not the default yellow): the live patch over the picture is
        // exactly the finished picture there, so drawing it shows its real colour.
        let mut d = doc();
        let under = d.render_pixmap(1.0).unwrap();
        let style = Style { stroke: Rgba([60, 220, 90, 255]), ..Style::default() };
        let s = Shape::new(ShapeKind::Highlight, Point::new(20.0, 10.0), Point::new(150.0, 70.0), style);
        let patch = d.render_patch(std::slice::from_ref(&s), 1.0, &under, None).unwrap();
        d.shapes = vec![s];
        let done = d.render_pixmap(1.0).unwrap();
        let (pw, ph) = (patch.pixmap.width() as i32, patch.pixmap.height() as i32);
        for y in 0..ph {
            for x in 0..pw {
                let (gx, gy) = ((patch.x + x) as u32, (patch.y + y) as u32);
                assert_eq!(patch.pixmap.pixel(x as u32, y as u32), done.pixel(gx, gy), "pixel {gx},{gy}");
            }
        }
        // And it is green there, not yellow.
        let c = done.pixel(80, 40).unwrap();
        assert!(c.green() > c.blue(), "{c:?}");
    }

    #[test]
    fn bounds_and_hits() {
        let r = shape(ShapeKind::Rectangle, (50.0, 40.0), (10.0, 10.0));
        assert_eq!(r.bounds(), Rect::new(8, 8, 44, 34));
        assert!(r.hit_test(Point::new(30.0, 30.0), 0.0));
        assert!(!r.hit_test(Point::new(70.0, 30.0), 2.0));
        let l = shape(ShapeKind::Line, (0.0, 0.0), (100.0, 0.0));
        assert!(l.hit_test(Point::new(50.0, 3.0), 2.0));
        assert!(!l.hit_test(Point::new(50.0, 20.0), 2.0));
        let a = shape(ShapeKind::Arrow { head: ArrowHead::End, curved: false }, (0.0, 50.0), (100.0, 50.0));
        assert!(a.bounds().right() > 100);
        let e = shape(ShapeKind::Ellipse, (0.0, 0.0), (100.0, 50.0));
        assert!(e.hit_test(Point::new(50.0, 25.0), 0.0));
        assert!(!e.hit_test(Point::new(2.0, 2.0), 0.0));
        let st = shape(ShapeKind::Step { number: 1 }, (50.0, 50.0), (50.0, 50.0));
        assert!(st.hit_test(Point::new(55.0, 55.0), 0.0));
        let fh = shape(
            ShapeKind::Freehand { points: vec![Point::new(0.0, 0.0), Point::new(10.0, 10.0), Point::new(20.0, 0.0)] },
            (0.0, 0.0),
            (20.0, 0.0),
        );
        assert!(fh.hit_test(Point::new(10.0, 10.0), 1.0));
        assert!(!fh.hit_test(Point::new(10.0, 0.0), 1.0));
        // Rotated rectangle: corner region no longer hit after 45° rotation.
        let mut rr = shape(ShapeKind::Rectangle, (0.0, 0.0), (100.0, 20.0));
        rr.style.width = 0.0;
        assert!(rr.hit_test(Point::new(98.0, 2.0), 0.0));
        rr.rotation = 45.0;
        assert!(!rr.hit_test(Point::new(98.0, 2.0), 0.0));
        assert!(rr.bounds().h > 60);
    }

    #[test]
    fn handles_and_drag() {
        let mut r = shape(ShapeKind::Rectangle, (10.0, 10.0), (50.0, 30.0));
        assert_eq!(r.handles().len(), 8);
        r.drag_handle(Handle::BottomRight, Point::new(90.0, 90.0), false);
        assert_eq!(r.end, Point::new(90.0, 90.0));
        r.drag_handle(Handle::Left, Point::new(0.0, 0.0), false);
        assert_eq!(r.start.x, 0.0);
        let mut k = shape(ShapeKind::Rectangle, (0.0, 0.0), (40.0, 20.0));
        k.drag_handle(Handle::BottomRight, Point::new(100.0, 30.0), true);
        assert!((k.frect().w() / k.frect().h() - 2.0).abs() < 1e-3);
        let mut l = shape(ShapeKind::Line, (0.0, 0.0), (10.0, 10.0));
        l.drag_handle(Handle::End, Point::new(100.0, 4.0), true);
        assert!(l.end.y.abs() < 1e-3, "snapped horizontal");
        let mut f = shape(
            ShapeKind::Freehand { points: vec![Point::new(0.0, 0.0), Point::new(10.0, 10.0)] },
            (0.0, 0.0),
            (10.0, 10.0),
        );
        f.drag_handle(Handle::BottomRight, Point::new(20.0, 20.0), false);
        assert_eq!(f.points().unwrap()[1], Point::new(20.0, 20.0));
        f.translate(5.0, 5.0);
        assert_eq!(f.points().unwrap()[0], Point::new(5.0, 5.0));
        let mut b = shape(ShapeKind::SpeechBalloon { text: "hi".into(), tail: Point::new(0.0, 80.0) }, (10.0, 10.0), (60.0, 40.0));
        assert_eq!(b.handles().len(), 9);
        b.drag_handle(Handle::Tail, Point::new(5.0, 90.0), false);
        assert!(matches!(b.kind, ShapeKind::SpeechBalloon { tail, .. } if tail == Point::new(5.0, 90.0)));
    }

    #[test]
    fn render_every_shape() {
        let mut d = doc();
        let kinds = vec![
            ShapeKind::Rectangle,
            ShapeKind::Ellipse,
            ShapeKind::Line,
            ShapeKind::Arrow { head: ArrowHead::Both, curved: true },
            ShapeKind::Freehand { points: vec![Point::new(5.0, 5.0), Point::new(20.0, 30.0), Point::new(40.0, 10.0)] },
            ShapeKind::Highlighter { points: vec![Point::new(5.0, 50.0), Point::new(90.0, 50.0)] },
            ShapeKind::SmartEraser,
            ShapeKind::Text { text: "Hello".into(), background: true, outline: true },
            ShapeKind::SpeechBalloon { text: "Hi there".into(), tail: Point::new(150.0, 95.0) },
            ShapeKind::Step { number: 1 },
            ShapeKind::Blur,
            ShapeKind::Pixelate,
            ShapeKind::Highlight,
            ShapeKind::Magnify,
            ShapeKind::Spotlight,
            ShapeKind::Image { png: Arc::new(crate::encode::encode_png(&RgbaImage::from_pixel(4, 4, image::Rgba([0, 0, 255, 255]))).unwrap()) },
            ShapeKind::Cursor,
        ];
        for k in kinds {
            d.add(shape(k, (20.0, 20.0), (80.0, 70.0)));
        }
        let out = d.render();
        assert_eq!(out.dimensions(), (200, 100));
        let small = d.render_scaled(0.5);
        assert_eq!(small.dimensions(), (100, 50));
        // Degenerate shapes never panic.
        let mut z = doc();
        for k in [ShapeKind::Rectangle, ShapeKind::Blur, ShapeKind::Magnify, ShapeKind::Arrow { head: ArrowHead::End, curved: false }] {
            z.add(shape(k, (300.0, 300.0), (300.0, 300.0)));
            z.add(shape(ShapeKind::Ellipse, (-50.0, -50.0), (-40.0, -40.0)));
        }
        let _ = z.render();
        let _ = Document::new(RgbaImage::new(0, 0)).render();
    }

    #[test]
    fn effects_hit_base_pixels() {
        let mut d = Document::new(RgbaImage::from_fn(64, 64, |x, _| {
            if x % 2 == 0 { image::Rgba([0, 0, 0, 255]) } else { image::Rgba([255, 255, 255, 255]) }
        }));
        let mut s = shape(ShapeKind::Blur, (16.0, 16.0), (48.0, 48.0));
        s.style.effect_strength = 6.0;
        d.add(s);
        let out = d.render();
        let p = out.get_pixel(32, 32);
        assert!(p[0] > 60 && p[0] < 200, "blurred: {p:?}");
        assert_eq!(out.get_pixel(2, 2).0, [0, 0, 0, 255], "outside untouched");
        // Eraser uses base color under start.
        let mut d2 = Document::new(RgbaImage::from_pixel(20, 20, image::Rgba([10, 200, 30, 255])));
        let mut er = shape(ShapeKind::SmartEraser, (2.0, 2.0), (10.0, 10.0));
        er.style.shadow = false;
        d2.add(er);
        assert_eq!(d2.render().get_pixel(5, 5).0, [10, 200, 30, 255]);
    }

    /// Magnify fills the dragged rectangle (ShareX style) with the area around its
    /// centre zoomed by `effect_strength`; nothing outside the rectangle changes.
    #[test]
    fn magnify_fills_rectangle_zoomed_about_centre() {
        let base = RgbaImage::from_fn(200, 200, |x, y| image::Rgba([x as u8, y as u8, 0, 255]));
        let mut d = Document::new(base.clone());
        let mut s = shape(ShapeKind::Magnify, (60.0, 80.0), (140.0, 120.0));
        s.style.effect_strength = 4.0;
        s.style.shadow = false;
        s.style.corner_radius = 0.0;
        d.add(s);
        let out = d.render();
        // Centre stays (about) the same pixel.
        let c = out.get_pixel(100, 100);
        assert!((c[0] as i32 - 100).abs() <= 1 && (c[1] as i32 - 100).abs() <= 1, "centre {c:?}");
        // 20 px right of centre inside the lens shows the source 5 px right of centre.
        let p = out.get_pixel(120, 100);
        assert!((p[0] as i32 - 105).abs() <= 1, "zoomed {p:?}");
        // The whole rectangle is filled (corners are magnified content, not the base).
        let corner = out.get_pixel(65, 85);
        assert_ne!(corner.0, base.get_pixel(65, 85).0, "lens fills the rectangle");
        // Outside is untouched.
        assert_eq!(out.get_pixel(30, 30).0, base.get_pixel(30, 30).0);
        assert_eq!(out.get_pixel(170, 150).0, base.get_pixel(170, 150).0);
    }

    #[test]
    fn crop_and_padding() {
        let mut d = doc();
        d.crop = Some(Rect::new(50, 25, 100, 50));
        d.canvas_padding = 10;
        d.canvas_color = Rgba::WHITE;
        assert_eq!(d.output_size(), (120, 70));
        let out = d.render();
        assert_eq!(out.get_pixel(0, 0).0, [255, 255, 255, 255]);
        assert_eq!(out.get_pixel(10, 10).0, d.base.get_pixel(50, 25).0);
        assert_eq!(d.to_image_coords(Point::new(10.0, 10.0), 1.0), Point::new(50.0, 25.0));
    }

    #[test]
    fn undo_redo_and_json() {
        let mut d = doc();
        let mut u = UndoStack::new();
        assert!(!u.can_undo());
        u.push(&d);
        d.add(shape(ShapeKind::Step { number: d.next_step_number() }, (10.0, 10.0), (10.0, 10.0)));
        u.push(&d);
        d.add(shape(ShapeKind::Step { number: d.next_step_number() }, (30.0, 10.0), (30.0, 10.0)));
        assert_eq!(d.next_step_number(), 3);
        assert!(u.undo(&mut d));
        assert_eq!(d.shapes.len(), 1);
        assert!(u.redo(&mut d));
        assert_eq!(d.shapes.len(), 2);
        assert!(!u.redo(&mut d));
        assert!(u.undo(&mut d) && u.undo(&mut d));
        assert!(d.shapes.is_empty() && !u.can_undo() && u.can_redo());

        d.add(shape(ShapeKind::Image { png: Arc::new(vec![1, 2, 3]) }, (0.0, 0.0), (5.0, 5.0)));
        d.add(shape(ShapeKind::Text { text: "x\"y".into(), background: false, outline: false }, (0.0, 0.0), (0.0, 0.0)));
        d.crop = Some(Rect::new(1, 2, 3, 4));
        let j = d.to_json();
        let back = Document::from_json((*d.base).clone(), &j).unwrap();
        assert_eq!(back.shapes, d.shapes);
        assert_eq!(back.crop, d.crop);
        assert!(Document::from_json(RgbaImage::new(1, 1), "{nope").is_err());
        assert_eq!(d.shape_at(Point::new(2.0, 2.0)), Some(1));
    }

    #[test]
    fn step_labels() {
        assert_eq!(StepStyle::Number.label(12), "12");
        assert_eq!(StepStyle::UpperLetter.label(1), "A");
        assert_eq!(StepStyle::UpperLetter.label(27), "AA");
        assert_eq!(StepStyle::LowerLetter.label(26), "z");
        assert_eq!(StepStyle::UpperRoman.label(14), "XIV");
        assert_eq!(StepStyle::LowerRoman.label(9), "ix");
    }

    #[test]
    fn new_kinds_render() {
        let mut d = Document::new(RgbaImage::from_pixel(120, 80, image::Rgba([255, 255, 255, 255])));
        let mut a = shape(ShapeKind::Arrow { head: ArrowHead::Start, curved: false }, (10.0, 40.0), (110.0, 40.0));
        a.style.dashed = true;
        d.add(a);
        d.add(shape(ShapeKind::FreehandArrow { points: vec![Point::new(10.0, 10.0), Point::new(40.0, 20.0), Point::new(80.0, 15.0)] }, (10.0, 10.0), (80.0, 15.0)));
        let out = d.render();
        assert_eq!(out.dimensions(), (120, 80));
        // Something was drawn in both rows.
        assert!((0..120).any(|x| out.get_pixel(x, 40).0[1] < 200));
        assert!((0..120).any(|x| (8..22).any(|y| out.get_pixel(x, y).0[1] < 200)));
    }

    #[test]
    fn old_documents_still_load() {
        // A style/shape written before border_style/text_align/cursor_type existed.
        let json = r##"{"id":1,"kind":{"type":"Rectangle"},"start":{"x":1.0,"y":2.0},"end":{"x":30.0,"y":40.0},
            "style":{"stroke":"#ff0000","fill":"#00000000","width":3.0,"shadow":false,"font_size":20.0,
            "font_family":"sans-serif","bold":false,"italic":false,"corner_radius":0.0,"effect_strength":10.0,"dashed":true},
            "rotation":0.0}"##;
        let s: Shape = serde_json::from_str(json).unwrap();
        assert!(s.style.dashed);
        assert_eq!(s.style.border_style, BorderStyle::Solid);
        assert_eq!(s.style.cursor_type, CursorType::Arrow);
        assert_eq!(s.style.shadow_color, Rgba([0, 0, 0, 105]));
    }

    #[test]
    fn border_styles_differ() {
        let base = RgbaImage::from_pixel(120, 60, image::Rgba([255, 255, 255, 255]));
        let mut outs = Vec::new();
        for b in [BorderStyle::Solid, BorderStyle::Dash, BorderStyle::Dot, BorderStyle::DashDot, BorderStyle::DashDotDot] {
            let mut d = Document::new(base.clone());
            let mut l = shape(ShapeKind::Line, (5.0, 30.0), (115.0, 30.0));
            l.style.shadow = false;
            l.style.border_style = b;
            d.add(l);
            let out = d.render();
            let inked = (0..120).filter(|x| out.get_pixel(*x, 30)[1] < 128).count();
            outs.push(inked);
        }
        assert!(outs[0] > outs[1] && outs[1] > outs[2], "solid > dash > dot coverage: {outs:?}");
        assert!(outs[3] < outs[0] && outs[4] < outs[0]);
    }

    #[test]
    fn text_alignment_moves_short_lines() {
        let base = RgbaImage::from_pixel(300, 120, image::Rgba([255, 255, 255, 255]));
        let mut xs = Vec::new();
        for a in [TextAlign::Left, TextAlign::Center, TextAlign::Right] {
            let mut d = Document::new(base.clone());
            let mut t = shape(ShapeKind::Text { text: "WWWWWWWWWW\nW".into(), background: false, outline: false }, (10.0, 10.0), (10.0, 10.0));
            t.style.shadow = false;
            t.style.text_align = a;
            d.add(t);
            let out = d.render();
            // Leftmost inked pixel on the second line.
            let y = 10 + (24.0 * 1.6) as u32;
            let x = (0..300).find(|x| (y..y + 20).any(|yy| out.get_pixel(*x, yy)[1] < 128));
            xs.push(x);
        }
        if xs.iter().any(|x| x.is_none()) {
            eprintln!("no fonts; skipping");
            return;
        }
        assert!(xs[0] < xs[1] && xs[1] < xs[2], "{xs:?}");
    }

    #[test]
    fn clone_emoji_and_cursors_render() {
        let mut base = RgbaImage::from_pixel(200, 120, image::Rgba([255, 255, 255, 255]));
        for y in 0..20 {
            for x in 0..20 {
                base.put_pixel(x, y, image::Rgba([0, 0, 255, 255]));
            }
        }
        let mut d = Document::new(base.clone());
        let mut c = shape(ShapeKind::Clone { source: Rect::new(0, 0, 20, 20) }, (100.0, 50.0), (140.0, 90.0));
        c.style.shadow = false;
        d.add(c);
        let out = d.render();
        assert_eq!(out.get_pixel(120, 70).0, [0, 0, 255, 255], "cloned area drawn scaled");

        let mut d = Document::new(base.clone());
        let mut e = shape(ShapeKind::Emoji { emoji: "😀".into() }, (40.0, 40.0), (100.0, 100.0));
        e.style.shadow = false;
        d.add(e);
        let out = d.render();
        let changed = (40..100).flat_map(|x| (40..100).map(move |y| (x, y))).filter(|(x, y)| out.get_pixel(*x, *y) != base.get_pixel(*x, *y)).count();
        if crate::text::render_emoji("😀", 32.0).is_some() {
            assert!(changed > 200, "emoji drawn ({changed} px)");
        }

        // Turned upside down, it is the same picture upside down.
        let mut turned = shape(ShapeKind::Emoji { emoji: "👍".into() }, (40.0, 40.0), (100.0, 100.0));
        turned.style.shadow = false;
        let mut upright = Document::new(base.clone());
        upright.add(turned.clone());
        turned.rotation = 180.0;
        let mut upside = Document::new(base.clone());
        upside.add(turned);
        let (a, b) = (upright.render(), upside.render());
        let differ = |f: fn(u32) -> u32| (40..100).flat_map(|x| (40..100).map(move |y| (x, y))).map(|(x, y)| a.get_pixel(x, y).0[0].abs_diff(b.get_pixel(f(x), f(y)).0[0]) as u32).sum::<u32>();
        if a != base {
            let (same, flipped) = (differ(|v| v), differ(|v| 139 - v));
            assert!(flipped * 2 < same, "turned: {flipped} against {same}");
        }

        for ct in CursorType::all() {
            let mut d = Document::new(base.clone());
            let mut s = shape(ShapeKind::Cursor, (100.0, 60.0), (100.0, 60.0));
            s.style.cursor_type = *ct;
            s.style.shadow = false;
            d.add(s.clone());
            let out = d.render();
            assert_ne!(out, base, "{ct:?} draws something");
            assert!(s.bounds().w > 0 && s.hit_test(Point::new(100.0, 60.0), 4.0) || s.bounds().contains(100, 60), "{ct:?}");
        }
    }

    #[test]
    fn custom_shadow() {
        let base = RgbaImage::from_pixel(120, 120, image::Rgba([255, 255, 255, 255]));
        let mut d = Document::new(base);
        let mut r = shape(ShapeKind::Rectangle, (30.0, 30.0), (70.0, 70.0));
        r.style.fill = Rgba([0, 0, 0, 255]);
        r.style.shadow_color = Rgba([255, 0, 0, 255]);
        r.style.shadow_offset = Some((20.0, 20.0));
        r.style.shadow_blur = Some(0.0);
        d.add(r);
        let out = d.render();
        let p = out.get_pixel(85, 85);
        assert!(p[0] > 200 && p[1] < 80, "red shadow offset to bottom-right: {p:?}");
    }

    #[test]
    fn balloons_grow_to_fit_their_text() {
        let text = "one two three four five six seven eight nine ten eleven twelve";
        let mut b = shape(ShapeKind::SpeechBalloon { text: text.into(), tail: Point::new(40.0, 120.0) }, (10.0, 10.0), (110.0, 40.0));
        let Some(t) = b.balloon_text_box() else {
            return; // No fonts on this system: nothing is drawn.
        };
        assert!(t.y1 > 40.0, "the text runs past the small balloon: {t:?}");
        // The bounds (and so the area redrawn) hold all of the text.
        let r = b.bounds();
        assert!(r.bottom() as f32 >= t.y1 && r.y as f32 <= t.y0, "{r:?} {t:?}");
        assert!(b.grow_to_fit_text());
        let f = b.frect();
        let t = b.balloon_text_box().unwrap();
        assert_eq!((f.x0, f.y0), (10.0, 10.0), "the top-left corner stays");
        assert!(t.y0 >= f.y0 && t.y1 <= f.y1 && t.x0 >= f.x0 && t.x1 <= f.x1, "{f:?} {t:?}");
        assert!(matches!(b.kind, ShapeKind::SpeechBalloon { tail, .. } if tail == Point::new(40.0, 120.0)));
        assert!(!b.grow_to_fit_text(), "already fits");
        let mut r = shape(ShapeKind::Rectangle, (0.0, 0.0), (5.0, 5.0));
        assert!(!r.grow_to_fit_text());
    }

    #[test]
    fn balloon_text_shows_on_its_fill() {
        let mut b = shape(ShapeKind::SpeechBalloon { text: "hi".into(), tail: Point::new(0.0, 80.0) }, (10.0, 10.0), (60.0, 40.0));
        assert_eq!(b.text_color(), Rgba([0x11, 0x11, 0x11, 255]), "dark on the default white body");
        b.style.fill = Rgba([0, 0, 0, 255]);
        assert_eq!(b.text_color(), Rgba::WHITE);
        let t = shape(ShapeKind::Text { text: "x".into(), background: false, outline: false }, (0.0, 0.0), (0.0, 0.0));
        assert_eq!(t.text_color(), t.style.stroke);
    }

    #[test]
    fn box_corners_turn_with_the_shape() {
        let mut r = shape(ShapeKind::Rectangle, (10.0, 10.0), (30.0, 20.0));
        assert_eq!(r.box_corners().unwrap(), [Point::new(10.0, 10.0), Point::new(30.0, 10.0), Point::new(30.0, 20.0), Point::new(10.0, 20.0)]);
        r.rotation = 90.0;
        let c = r.box_corners().unwrap();
        let (xs, ys): (Vec<f32>, Vec<f32>) = c.iter().map(|p| (p.x, p.y)).unzip();
        let span = |v: &[f32]| v.iter().cloned().fold(f32::MIN, f32::max) - v.iter().cloned().fold(f32::MAX, f32::min);
        assert!((span(&xs) - 10.0).abs() < 1e-3 && (span(&ys) - 20.0).abs() < 1e-3, "{c:?}");
        assert!(shape(ShapeKind::Step { number: 1 }, (5.0, 5.0), (5.0, 5.0)).box_corners().is_none());
        assert!(shape(ShapeKind::Line, (0.0, 0.0), (5.0, 5.0)).box_corners().is_none());
    }

    #[test]
    fn hits_within_a_tolerance() {
        let mut d = doc();
        let mut l = shape(ShapeKind::Line, (0.0, 50.0), (100.0, 50.0));
        l.style.width = 2.0;
        d.add(l);
        assert_eq!(d.shape_at(Point::new(50.0, 60.0)), None);
        assert_eq!(d.shape_at_within(Point::new(50.0, 60.0), 12.0), Some(0));
        assert_eq!(d.shape_at_within(Point::new(50.0, 60.0), f32::NAN), None);
    }

    #[test]
    fn color_at_includes_annotations() {
        let mut d = Document::new(RgbaImage::from_pixel(100, 100, image::Rgba([255, 255, 255, 255])));
        let mut r = shape(ShapeKind::Rectangle, (20.0, 20.0), (60.0, 60.0));
        r.style.fill = Rgba([0, 0, 255, 255]);
        r.style.shadow = false;
        d.add(r);
        assert_eq!(d.color_at(Point::new(40.5, 40.5)), Some(Rgba([0, 0, 255, 255])));
        assert_eq!(d.color_at(Point::new(90.0, 90.0)), Some(Rgba([255, 255, 255, 255])));
        assert_eq!(d.color_at(Point::new(-1.0, 5.0)), None);
        d.crop = Some(Rect::new(0, 0, 30, 30));
        assert_eq!(d.color_at(Point::new(40.0, 40.0)), None, "cropped away");
        assert_eq!(d.color_at(Point::new(25.0, 25.0)), Some(Rgba([0, 0, 255, 255])));
    }

    #[test]
    fn arrow_styles_differ_and_stay_in_their_bounds() {
        let mut seen = Vec::new();
        for style in [ArrowStyle::Classic, ArrowStyle::Triangle, ArrowStyle::Open, ArrowStyle::Tapered] {
            let mut a = shape(ShapeKind::Arrow { head: ArrowHead::End, curved: false }, (30.0, 60.0), (160.0, 60.0));
            a.style = Style { stroke: Rgba::BLACK, width: 8.0, shadow: false, arrow_style: style, ..Default::default() };
            let b = a.bounds();
            let mut doc = Document::new(RgbaImage::from_pixel(200, 120, image::Rgba([255, 255, 255, 255])));
            doc.shapes.push(a);
            let img = doc.render();
            let dark = |x: u32, y: u32| img.get_pixel(x, y)[0] < 128;
            assert!(dark(120, 60), "{style:?}: the shaft");
            assert!((0..200).all(|x| (0..120).all(|y| !dark(x, y) || (b.x..b.right()).contains(&(x as i32)) && (b.y..b.bottom()).contains(&(y as i32)))), "{style:?}");
            assert!(!seen.contains(&img), "{style:?} looks like another one");
            seen.push(img);
        }
    }

    #[test]
    fn detached_clones_keep_their_pixels() {
        let d = doc();
        let c = shape(ShapeKind::Clone { source: Rect::new(10, 20, 4, 3) }, (50.0, 50.0), (54.0, 53.0));
        let t = d.detached(&c);
        let ShapeKind::Image { png } = &t.kind else { panic!("{:?}", t.kind) };
        let img = crate::encode::decode(png).unwrap();
        assert_eq!(img.dimensions(), (4, 3));
        assert_eq!(img.get_pixel(1, 2), d.base.get_pixel(11, 22));
        assert_eq!((t.start, t.end), (c.start, c.end));
        let r = shape(ShapeKind::Rectangle, (0.0, 0.0), (5.0, 5.0));
        assert_eq!(d.detached(&r), r);
    }
}
