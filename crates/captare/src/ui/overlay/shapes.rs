//! Annotation geometry helpers (shared with the pipeline): mapping shapes from global
//! logical coordinates into image pixels and rendering them onto a captured region.

use super::*;

/// Map a shape from global logical coordinates into an image's pixel space whose
/// top-left is the logical point `origin` and which has `scale` pixels per logical unit.
/// Stroke widths, font sizes, radii, shadow geometry and blur/pixelate strengths are
/// scaled by the mean factor so the result looks the same at any resolution.
pub(super) fn transform_shape(s: &Shape, origin: (f32, f32), scale: (f32, f32)) -> Shape {
    let (ox, oy) = origin;
    let (sx, sy) = scale;
    let k = (sx + sy) / 2.0;
    let tp = |p: IPoint| IPoint::new((p.x - ox) * sx, (p.y - oy) * sy);
    let mut o = s.clone();
    o.start = tp(s.start);
    o.end = tp(s.end);
    match &mut o.kind {
        ShapeKind::Freehand { points } | ShapeKind::FreehandArrow { points } | ShapeKind::Highlighter { points } => {
            for p in points.iter_mut() {
                *p = tp(*p);
            }
        }
        ShapeKind::SpeechBalloon { tail, .. } => *tail = tp(*tail),
        ShapeKind::Clone { source } => {
            let a = tp(IPoint::new(source.x as f32, source.y as f32));
            let b = tp(IPoint::new(source.right() as f32, source.bottom() as f32));
            let (x0, y0) = (a.x.round() as i32, a.y.round() as i32);
            *source = Rect::new(x0, y0, b.x.round() as i32 - x0, b.y.round() as i32 - y0);
        }
        _ => {}
    }
    o.style.width *= k;
    o.style.font_size *= k;
    o.style.corner_radius *= k;
    if matches!(o.kind, ShapeKind::Blur | ShapeKind::Pixelate) {
        o.style.effect_strength *= k;
    }
    o.style.shadow_offset = o.style.shadow_offset.map(|(x, y)| (x * k, y * k));
    o.style.shadow_blur = o.style.shadow_blur.map(|b| b * k);
    o
}

/// Render overlay annotations (global logical coordinates) onto `img`, an image of the
/// logical rectangle `region` (at any resolution). Shapes outside it are clipped.
pub fn render_annotations(img: RgbaImage, shapes: &[Shape], region: Rect) -> RgbaImage {
    if shapes.is_empty() || region.w <= 0 || region.h <= 0 || img.width() == 0 || img.height() == 0 {
        return img;
    }
    let scale = (img.width() as f32 / region.w as f32, img.height() as f32 / region.h as f32);
    let origin = (region.x as f32, region.y as f32);
    let mut doc = Document::new(img);
    doc.shapes = shapes.iter().map(|s| transform_shape(s, origin, scale)).collect();
    doc.render()
}

/// Whether a shape (global logical) can affect pixels inside `r`.
fn shape_touches(s: &Shape, r: &Rect) -> bool {
    if matches!(s.kind, ShapeKind::Spotlight) {
        return true; // dims everything outside its hole
    }
    // Generous margin for drop shadows.
    let b = s.bounds();
    let m = 24 + (s.style.width.max(0.0) as i32) * 2;
    let b = Rect::new(b.x - m, b.y - m, b.w + 2 * m, b.h + 2 * m);
    b.intersect(r).is_some()
}

/// Shapes for one monitor's composite, in that monitor's physical pixel space.
pub(super) fn shapes_for_monitor(shapes: &[Shape], skip: Option<usize>, mon: &Monitor) -> Vec<Shape> {
    let (sx, sy) = mon.scale_xy();
    let origin = (mon.logical.x as f32, mon.logical.y as f32);
    shapes.iter().enumerate().filter(|(i, s)| Some(*i) != skip && shape_touches(s, &mon.logical)).map(|(_, s)| transform_shape(s, origin, (sx as f32, sy as f32))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape(kind: ShapeKind, a: (f32, f32), b: (f32, f32)) -> Shape {
        let st = Style { width: 4.0, font_size: 20.0, effect_strength: 10.0, shadow: false, ..Default::default() };
        Shape::new(kind, IPoint::new(a.0, a.1), IPoint::new(b.0, b.1), st)
    }

    #[test]
    fn transform_offsets_and_scales_geometry_and_style() {
        let s = shape(ShapeKind::Rectangle, (110.0, 220.0), (150.0, 260.0));
        let t = transform_shape(&s, (100.0, 200.0), (1.25, 1.25));
        assert_eq!(t.start, IPoint::new(12.5, 25.0));
        assert_eq!(t.end, IPoint::new(62.5, 75.0));
        assert_eq!(t.style.width, 5.0);
        assert_eq!(t.style.font_size, 25.0);
        // Non-blur effect strengths (zoom factor etc.) are unchanged.
        assert_eq!(t.style.effect_strength, 10.0);
    }

    #[test]
    fn transform_moves_points_tail_and_effect_strength() {
        let f = shape(ShapeKind::Freehand { points: vec![IPoint::new(10.0, 10.0), IPoint::new(20.0, 30.0)] }, (10.0, 10.0), (20.0, 30.0));
        let t = transform_shape(&f, (10.0, 10.0), (2.0, 2.0));
        let ShapeKind::Freehand { points } = &t.kind else { panic!() };
        assert_eq!(points, &vec![IPoint::new(0.0, 0.0), IPoint::new(20.0, 40.0)]);

        let b = shape(ShapeKind::SpeechBalloon { text: "x".into(), tail: IPoint::new(50.0, 60.0) }, (0.0, 0.0), (10.0, 10.0));
        let t = transform_shape(&b, (-100.0, 0.0), (1.5, 1.5));
        let ShapeKind::SpeechBalloon { tail, .. } = t.kind else { panic!() };
        assert_eq!(tail, IPoint::new(225.0, 90.0));

        let bl = shape(ShapeKind::Blur, (0.0, 0.0), (10.0, 10.0));
        assert_eq!(transform_shape(&bl, (0.0, 0.0), (2.0, 2.0)).style.effect_strength, 20.0);

        let c = shape(ShapeKind::Clone { source: Rect::new(10, 10, 20, 20) }, (0.0, 0.0), (10.0, 10.0));
        let ShapeKind::Clone { source } = transform_shape(&c, (10.0, 10.0), (1.25, 1.25)).kind else { panic!() };
        assert_eq!(source, Rect::new(0, 0, 25, 25));
    }

    #[test]
    fn monitor_filter_and_physical_space() {
        let mon = Monitor {
            name: "B".into(),
            logical: Rect::new(1536, 0, 1536, 864),
            physical_width: 1920,
            physical_height: 1080,
            scale: 1.25,
            description: String::new(),
            refresh_mhz: 60000,
            primary: false,
        };
        let left = shape(ShapeKind::Rectangle, (100.0, 100.0), (200.0, 200.0));
        let right = shape(ShapeKind::Rectangle, (1636.0, 100.0), (1736.0, 200.0));
        let spot = shape(ShapeKind::Spotlight, (10.0, 10.0), (20.0, 20.0));
        let v = shapes_for_monitor(&[left, right, spot], None, &mon);
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].start, IPoint::new(125.0, 125.0));
        assert_eq!(v[0].end, IPoint::new(250.0, 250.0));
        assert!(matches!(v[1].kind, ShapeKind::Spotlight));
        assert!(shapes_for_monitor(&[shape(ShapeKind::Rectangle, (1636.0, 100.0), (1736.0, 200.0))], Some(0), &mon).is_empty());
    }

    #[test]
    fn render_annotations_lands_on_scaled_pixels() {
        // Region (100,100) 40×40 logical captured at 2× = 80×80 px.
        let img = RgbaImage::from_pixel(80, 80, image::Rgba([255, 255, 255, 255]));
        let mut r = shape(ShapeKind::Rectangle, (110.0, 110.0), (130.0, 130.0));
        r.style.fill = CRgba([0, 0, 255, 255]);
        r.style.stroke = CRgba([0, 0, 255, 255]);
        let out = render_annotations(img.clone(), &[r], Rect::new(100, 100, 40, 40));
        assert_eq!(out.dimensions(), (80, 80));
        // Centre of the shape: logical (120,120) → pixel (40,40).
        assert_eq!(out.get_pixel(40, 40).0, [0, 0, 255, 255]);
        // Outside the shape stays white.
        assert_eq!(out.get_pixel(5, 5).0, [255, 255, 255, 255]);
        // No annotations: unchanged.
        assert_eq!(render_annotations(img.clone(), &[], Rect::new(0, 0, 40, 40)), img);
    }
}
