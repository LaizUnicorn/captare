//! Tests for the ShareX-parity additions: bent lines, step pointers, underline, text
//! outline colors, live-preview patches, step renumbering and rebasing.

use super::*;

fn white(w: u32, h: u32) -> RgbaImage {
    RgbaImage::from_pixel(w, h, image::Rgba([255, 255, 255, 255]))
}

fn shape(kind: ShapeKind, a: (f32, f32), b: (f32, f32)) -> Shape {
    let mut s = Shape::new(kind, Point::new(a.0, a.1), Point::new(b.0, b.1), Style::default());
    s.style.shadow = false;
    s
}

fn inked(img: &RgbaImage, x: u32, y: u32) -> bool {
    img.get_pixel(x, y).0[1] < 128
}

#[test]
fn bent_line_passes_through_center_handle() {
    let mut l = shape(ShapeKind::Line, (10.0, 50.0), (110.0, 50.0));
    assert_eq!(l.handles().len(), 3);
    assert_eq!(l.center_handle(), Point::new(60.0, 50.0));
    l.drag_handle(Handle::Center, Point::new(60.0, 20.0), false);
    let h = l.center_handle();
    assert!((h.x - 60.0).abs() < 0.01 && (h.y - 20.0).abs() < 0.01, "{h:?}");
    let mut d = Document::new(white(120, 80));
    d.add(l.clone());
    let out = d.render();
    assert!(inked(&out, 60, 20), "curve drawn through the handle");
    assert!(!inked(&out, 60, 50), "no longer straight");
    assert!(l.hit_test(Point::new(60.0, 21.0), 2.0) && !l.hit_test(Point::new(60.0, 50.0), 2.0));
    // Moving keeps the bend (it is relative).
    l.translate(5.0, 5.0);
    assert!((l.center_handle().y - 25.0).abs() < 0.01);
    // Dragging back onto the straight line removes the bend.
    l.drag_handle(Handle::Center, Point::new(65.0, 55.0), false);
    assert!(l.bend.is_none());
    // Legacy curved arrows still curve.
    let a = shape(ShapeKind::Arrow { head: ArrowHead::End, curved: true }, (0.0, 0.0), (100.0, 0.0));
    assert!(a.bend_point().is_some_and(|p| p.y.abs() > 5.0));
}

#[test]
fn step_pointer() {
    let mut s = shape(ShapeKind::Step { number: 1 }, (30.0, 30.0), (30.0, 30.0));
    assert!(s.step_tail().is_none());
    assert_eq!(s.handles().len(), 1);
    s.drag_handle(Handle::Tail, Point::new(90.0, 70.0), false);
    let t = s.step_tail().unwrap();
    assert!((t.x - 90.0).abs() < 0.01 && (t.y - 70.0).abs() < 0.01);
    assert!(s.bounds().right() >= 90);
    let mut d = Document::new(white(120, 100));
    d.add(s.clone());
    let out = d.render();
    // Along the pointer, near its tip.
    assert!(inked(&out, 80, 63) || inked(&out, 81, 64), "pointer drawn");
    // Dropping the tip on the circle removes the pointer.
    s.drag_handle(Handle::Tail, Point::new(32.0, 31.0), false);
    assert!(s.tail.is_none());
}

#[test]
fn underline_and_outline_color() {
    if crate::text::measure("x", 20.0, "sans-serif", false).0 == 0.0 {
        return; // no fonts
    }
    let render = |underline: bool| {
        let mut d = Document::new(white(200, 80));
        let mut t = shape(ShapeKind::Text { text: "Hello".into(), background: false, outline: false }, (10.0, 10.0), (10.0, 10.0));
        t.style.underline = underline;
        t.style.stroke = Rgba([0, 0, 0, 255]);
        d.add(t);
        d.render()
    };
    let (plain, under) = (render(false), render(true));
    let count = |img: &RgbaImage| (0..200).flat_map(|x| (0..80).map(move |y| (x, y))).filter(|(x, y)| inked(img, *x, *y)).count();
    assert!(count(&under) > count(&plain) + 20, "underline adds a bar");

    let mut d = Document::new(white(200, 80));
    let mut t = shape(ShapeKind::Text { text: "Hello".into(), background: false, outline: true }, (10.0, 10.0), (10.0, 10.0));
    t.style.stroke = Rgba::WHITE;
    t.style.outline_color = Some(Rgba([0, 0, 255, 255]));
    t.style.outline_width = Some(6.0);
    d.add(t);
    let out = d.render();
    assert!(out.pixels().any(|p| p.0[2] > 200 && p.0[0] < 60), "blue outline");
}

#[test]
fn patch_matches_full_render() {
    let base = RgbaImage::from_fn(160, 120, |x, y| image::Rgba([(x * 3) as u8, (y * 2) as u8, ((x + y) % 2 * 255) as u8, 255]));
    let mut d = Document::new(base);
    d.add(shape(ShapeKind::Rectangle, (5.0, 5.0), (60.0, 40.0)));
    let mut blur = shape(ShapeKind::Blur, (40.0, 30.0), (120.0, 90.0));
    blur.style.effect_strength = 6.0;
    d.add(blur);
    let mut arrow = shape(ShapeKind::Arrow { head: ArrowHead::Both, curved: false }, (20.0, 100.0), (150.0, 20.0));
    arrow.style.shadow = true;
    d.add(arrow);
    for scale in [1.0, 0.5] {
        let full = d.render_pixmap(scale).unwrap();
        for i in 0..d.shapes.len() {
            // Only the last shape is exact (shapes above a patch are not redrawn).
            if i != d.shapes.len() - 1 {
                continue;
            }
            let under = d.render_pixmap_without(scale, &[i]).unwrap();
            let patch = d.render_patch(&d.shapes[i..=i], scale, &under, None).unwrap();
            let mut composed = under.clone();
            composed.draw_pixmap(patch.x, patch.y, patch.pixmap.as_ref(), &PixmapPaint { blend_mode: BlendMode::Source, ..Default::default() }, Transform::identity(), None);
            assert_eq!(composed.data(), full.data(), "scale {scale}");
        }
        // A blur patch over its under layer matches too (effects sample `under`).
        let mut d2 = d.clone();
        d2.shapes.truncate(2);
        let full = d2.render_pixmap(scale).unwrap();
        let under = d2.render_pixmap_without(scale, &[1]).unwrap();
        let patch = d2.render_patch(&d2.shapes[1..2], scale, &under, None).unwrap();
        let mut composed = under;
        composed.draw_pixmap(patch.x, patch.y, patch.pixmap.as_ref(), &PixmapPaint { blend_mode: BlendMode::Source, ..Default::default() }, Transform::identity(), None);
        assert_eq!(composed.data(), full.data(), "blur patch at {scale}");
    }
    // Clipping limits the patch.
    let under = d.render_pixmap_without(1.0, &[2]).unwrap();
    let p = d.render_patch(&d.shapes[2..3], 1.0, &under, Some(Rect::new(0, 0, 30, 30))).unwrap();
    assert!(p.pixmap.width() <= 30 && p.pixmap.height() <= 30);
    assert!(d.render_patch(&d.shapes[2..3], 1.0, &under, Some(Rect::new(500, 500, 10, 10))).is_none());
}

#[test]
fn renumber_and_rebase() {
    let mut d = Document::new(white(100, 100));
    for x in [10.0, 30.0, 50.0] {
        d.add(shape(ShapeKind::Step { number: 9 }, (x, 10.0), (x, 10.0)));
    }
    assert!(d.renumber_steps(1));
    let nums: Vec<u32> = d.shapes.iter().filter_map(|s| if let ShapeKind::Step { number } = s.kind { Some(number) } else { None }).collect();
    assert_eq!(nums, vec![1, 2, 3]);
    assert!(!d.renumber_steps(1));
    d.shapes.remove(0);
    d.renumber_steps(5);
    assert!(matches!(d.shapes[0].kind, ShapeKind::Step { number: 5 }));

    let mut d = Document::new(white(100, 100));
    let mut r = shape(ShapeKind::Rectangle, (10.0, 10.0), (20.0, 30.0));
    r.style.width = 2.0;
    d.add(r);
    d.crop = Some(Rect::new(0, 0, 50, 50));
    d.rebase(white(220, 220), (2.0, 2.0), 10.0, 0.0);
    let s = &d.shapes[0];
    assert_eq!((s.start, s.end, s.style.width), (Point::new(30.0, 20.0), Point::new(50.0, 60.0), 4.0));
    assert!(d.crop.is_none() && d.output_size() == (220, 220));
}

#[test]
fn image_filter_and_valign() {
    // Nearest keeps hard pixel edges when an image is scaled up.
    let checker = RgbaImage::from_fn(2, 2, |x, y| if (x + y) % 2 == 0 { image::Rgba([0, 0, 0, 255]) } else { image::Rgba([255, 255, 255, 255]) });
    let png = Arc::new(crate::encode::encode_png(&checker).unwrap());
    let mut d = Document::new(white(40, 40));
    let mut s = shape(ShapeKind::Image { png }, (0.0, 0.0), (40.0, 40.0));
    s.style.image_filter = ImageFilter::Nearest;
    d.add(s);
    let out = d.render();
    assert!(out.pixels().all(|p| p.0[0] < 10 || p.0[0] > 245), "no blended pixels with Nearest");

    if crate::text::measure("x", 20.0, "sans-serif", false).0 == 0.0 {
        return;
    }
    let top_ink = |v: VAlign| {
        let mut d = Document::new(white(200, 200));
        let mut b = shape(ShapeKind::SpeechBalloon { text: "Hi".into(), tail: Point::new(100.0, 199.0) }, (10.0, 10.0), (190.0, 170.0));
        b.style.text_valign = v;
        b.style.fill = Rgba::WHITE;
        b.style.width = 0.0;
        d.add(b);
        let out = d.render();
        (0..200).find(|y| (20..180).any(|x| inked(&out, x, *y)))
    };
    let (t, m, b) = (top_ink(VAlign::Top), top_ink(VAlign::Middle), top_ink(VAlign::Bottom));
    assert!(t < m && m < b, "{t:?} {m:?} {b:?}");
}

/// Where a handle of `s` shows.
fn handle(s: &Shape, h: Handle) -> Point {
    s.handles().into_iter().find(|(k, _)| *k == h).unwrap().1
}

fn close(a: Point, b: Point) -> bool {
    a.dist(b) < 0.02
}

#[test]
fn dragging_past_the_opposite_side_flips_and_comes_back() {
    let start = shape(ShapeKind::Rectangle, (10.0, 10.0), (50.0, 30.0));
    let mut s = start.clone();
    s.drag_handle(Handle::Left, Point::new(80.0, 20.0), false);
    assert_eq!((s.frect().x0, s.frect().x1), (50.0, 80.0));
    // Keeping the ratio, the fixed corner stays and the box goes to the pointer's side.
    let mut s = start.clone();
    s.drag_handle(Handle::BottomRight, Point::new(-30.0, -5.0), true);
    let r = s.frect();
    assert_eq!((r.x0, r.y0, r.x1, r.y1), (-30.0, -10.0, 10.0, 10.0));
    let pts = vec![Point::new(0.0, 0.0), Point::new(10.0, 10.0)];
    let mut f = shape(ShapeKind::Freehand { points: pts }, (0.0, 0.0), (10.0, 10.0));
    f.drag_handle(Handle::Right, Point::new(-20.0, 5.0), false);
    assert_eq!(f.points().unwrap()[1], Point::new(-20.0, 10.0));
}

#[test]
fn resizing_a_rotated_shape_keeps_the_other_side_still() {
    let tail = Point::new(0.0, 120.0);
    let mut s = shape(ShapeKind::SpeechBalloon { text: "a".into(), tail }, (40.0, 40.0), (100.0, 80.0));
    s.rotation = 35.0;
    let fixed = handle(&s, Handle::TopLeft);
    let tip = handle(&s, Handle::Tail);
    let to = handle(&s, Handle::BottomRight).add(Point::new(25.0, 10.0));
    s.drag_handle(Handle::BottomRight, to, false);
    assert!(close(handle(&s, Handle::TopLeft), fixed), "{:?} {fixed:?}", handle(&s, Handle::TopLeft));
    assert!(close(handle(&s, Handle::BottomRight), to), "the corner follows the pointer");
    assert!(close(handle(&s, Handle::Tail), tip), "the tip stays");
}

#[test]
fn rotated_balloon_tail_is_where_it_is_drawn() {
    let mut s = shape(ShapeKind::SpeechBalloon { text: String::new(), tail: Point::new(100.0, 180.0) }, (70.0, 85.0), (130.0, 115.0));
    s.style.fill = Rgba([200, 0, 0, 255]);
    s.rotation = 90.0;
    // Turned a quarter clockwise around (100, 100), the tip points left.
    assert!(close(handle(&s, Handle::Tail), Point::new(20.0, 100.0)));
    assert!(s.hit_test(Point::new(30.0, 100.0), 0.0) && !s.hit_test(Point::new(100.0, 170.0), 0.0));
    let b = s.bounds();
    assert!(b.x <= 20 && b.y <= 70 && b.bottom() >= 130 && b.bottom() < 150, "{b:?}");
    let mut d = Document::new(white(200, 200));
    d.add(s.clone());
    assert!(inked(&d.render(), 45, 100), "tail drawn in full");
    s.drag_handle(Handle::Tail, Point::new(100.0, 10.0), false);
    assert!(close(handle(&s, Handle::Tail), Point::new(100.0, 10.0)));
}

#[test]
fn stretching_the_image_moves_shapes_by_each_side() {
    let mut d = Document::new(white(200, 100));
    d.crop = Some(Rect::new(20, 10, 100, 50));
    d.add(shape(ShapeKind::Rectangle, (30.0, 20.0), (60.0, 40.0)));
    d.add(shape(ShapeKind::Clone { source: Rect::new(40, 20, 10, 10) }, (70.0, 20.0), (80.0, 30.0)));
    let mut l = shape(ShapeKind::Line, (20.0, 10.0), (60.0, 10.0));
    l.set_bend_through(Point::new(40.0, 30.0));
    d.add(l);
    let mut st = shape(ShapeKind::Step { number: 1 }, (60.0, 30.0), (60.0, 30.0));
    st.drag_handle(Handle::Tail, Point::new(110.0, 55.0), false);
    d.add(st);
    // The cropped 100×50 becomes 300×50.
    d.rebase(white(300, 50), (3.0, 1.0), -60.0, -10.0);
    let r = d.shapes[0].frect();
    assert_eq!((r.x0, r.y0, r.x1, r.y1), (30.0, 10.0, 120.0, 30.0));
    assert!(matches!(d.shapes[1].kind, ShapeKind::Clone { source } if source == Rect::new(60, 10, 30, 10)));
    assert!(close(d.shapes[2].center_handle(), Point::new(60.0, 20.0)), "{:?}", d.shapes[2].center_handle());
    assert!(close(d.shapes[3].step_tail().unwrap(), Point::new(270.0, 45.0)), "{:?}", d.shapes[3].step_tail());
}

#[test]
fn freehand_arrow_head_is_inside_the_bounds() {
    let pts: Vec<Point> = (0..=10).map(|i| Point::new(20.0 + i as f32 * 16.0, 50.0)).collect();
    let mut s = shape(ShapeKind::FreehandArrow { points: pts }, (20.0, 50.0), (180.0, 50.0));
    s.style.width = 12.0;
    let draw = |shadow: bool| {
        let mut s = s.clone();
        s.style.shadow = shadow;
        s.style.shadow_color = Rgba([0, 0, 0, 0]);
        let mut d = Document::new(white(220, 100));
        d.add(s);
        d.render()
    };
    // An invisible shadow only gives the drawing more room: nothing may change.
    assert_eq!(draw(false), draw(true));
}

/// Blurred and pixelated areas must not show the original through a see-through result.
#[test]
fn hidden_areas_are_unreadable_whatever_the_transparency() {
    // Stripes of text-like ink on nothing, on half-transparent and on opaque paper.
    for paper in [0u8, 120, 255] {
        let ink = |x: u32| x % 8 < 2;
        let base = RgbaImage::from_fn(120, 80, |x, _| if ink(x) { image::Rgba([0, 0, 0, 255]) } else { image::Rgba([255, 255, 255, paper]) });
        for kind in [ShapeKind::Blur, ShapeKind::Pixelate] {
            for radius in [0.0, 12.0] {
                let mut d = Document::new(base.clone());
                let mut s = shape(kind.clone(), (20.0, 20.0), (100.0, 60.0));
                s.style.effect_strength = 16.0;
                s.style.corner_radius = radius;
                d.add(s);
                let saved = crate::encode::decode(&crate::encode::encode_png(&d.render()).unwrap()).unwrap();
                // Well inside (a pixelated block is flat; blur is nearly so): the ink and
                // the gap beside it can't be told apart in any channel.
                for x in 48..72 {
                    let (a, b) = (saved.get_pixel(x, 40), saved.get_pixel(x + 1, 40));
                    let limit = if matches!(kind, ShapeKind::Blur) { 12 } else { 24 };
                    let diff = (0..4).map(|c| a[c].abs_diff(b[c])).max().unwrap();
                    assert!(diff <= limit, "{kind:?} on {paper}: {a:?} next to {b:?} at {x}");
                }
                // Outside nothing changed.
                assert_eq!(saved.get_pixel(8, 8)[3], 255);
                assert_eq!(saved.get_pixel(12, 8)[3], paper);
            }
        }
    }
}

/// The pixels `shapes` change on a patterned picture, as (x, y).
fn changed(d: &Document, s: Shape) -> Vec<(i32, i32)> {
    let before = d.render();
    let mut d = d.clone();
    d.add(s);
    let after = d.render();
    before.enumerate_pixels().zip(after.pixels()).filter(|((_, _, a), b)| a != b).map(|((x, y, _), _)| (x as i32, y as i32)).collect()
}

fn pattern(w: u32, h: u32) -> RgbaImage {
    RgbaImage::from_fn(w, h, |x, y| image::Rgba([(x * 37 % 251) as u8, (y * 53 % 241) as u8, (x * y % 239) as u8, 255]))
}

#[test]
fn wide_lens_is_inside_its_bounds() {
    let d = Document::new(pattern(400, 200));
    let mut s = shape(ShapeKind::Magnify, (50.0, 50.0), (350.0, 150.0));
    s.style.effect_strength = 2.0;
    let b = s.bounds();
    let px = changed(&d, s.clone());
    assert!(px.iter().any(|(x, _)| *x < 60) && px.iter().any(|(x, _)| *x > 340));
    assert!(px.iter().all(|(x, y)| *x >= b.x && *x < b.right() && *y >= b.y && *y < b.bottom()), "{b:?}");
    assert!(s.hit_test(Point::new(60.0, 100.0), 0.0) && s.hit_test(Point::new(340.0, 100.0), 0.0));
    // The redrawn area holds the shadow too, also when zoomed out.
    s.style.shadow = true;
    for scale in [1.0, 0.2] {
        let under = d.render_pixmap(scale).unwrap();
        let mut all = d.clone();
        all.add(s.clone());
        let full = all.render_pixmap(scale).unwrap();
        let a = d.affected_area(&s, scale).unwrap();
        for y in 0..full.height() as i32 {
            for x in 0..full.width() as i32 {
                let inside = x >= a.x && x < a.right() && y >= a.y && y < a.bottom();
                assert!(inside || full.pixel(x as u32, y as u32) == under.pixel(x as u32, y as u32), "{x},{y} at {scale}");
            }
        }
    }
}

#[test]
fn thick_balloon_outline_is_not_cut_off() {
    let d = Document::new(white(200, 160));
    let mut s = shape(ShapeKind::SpeechBalloon { text: String::new(), tail: Point::new(100.0, 80.0) }, (50.0, 50.0), (150.0, 110.0));
    s.style.width = 20.0;
    s.style.corner_radius = 1.0;
    let px = changed(&d, s);
    // The outline is 20 px wide outside the body on every side.
    for p in [(31, 80), (168, 80), (100, 31), (100, 128)] {
        assert!(px.contains(&p), "{p:?}");
    }
}

#[test]
fn smart_eraser_keeps_transparency() {
    let mut base = RgbaImage::new(60, 40);
    for y in 10..30 {
        for x in 20..40 {
            base.put_pixel(x, y, image::Rgba([200, 10, 10, 255]));
        }
    }
    base.put_pixel(6, 6, image::Rgba([0, 100, 200, 128]));
    let erase = |at: (f32, f32)| {
        let mut d = Document::new(base.clone());
        d.add(shape(ShapeKind::SmartEraser, at, (50.0, 35.0)));
        d.render()
    };
    assert!(erase((5.0, 5.0)).pixels().all(|p| p[3] == 0), "erased to what was sampled: nothing");
    let half = erase((6.0, 6.0));
    let p = half.get_pixel(30, 20).0;
    assert!(p[3].abs_diff(128) <= 1 && p[0] < 3 && p[1].abs_diff(100) <= 2, "{p:?}");
    assert_eq!(erase((20.0, 10.0)).get_pixel(45, 32).0, [200, 10, 10, 255], "an opaque colour covers");
}

#[test]
fn clones_survive_a_new_base() {
    let base = pattern(200, 100);
    let mut d = Document::new(base.clone());
    let copy = |source| shape(ShapeKind::Clone { source }, (120.0, 20.0), (140.0, 40.0));
    // One taken from outside the crop, one half outside, one inside.
    for source in [Rect::new(10, 10, 20, 20), Rect::new(90, 10, 20, 20), Rect::new(150, 60, 20, 20)] {
        d.shapes = vec![copy(source)];
        d.crop = Some(Rect::new(100, 0, 100, 100));
        let before = d.render();
        let mut after = d.clone();
        // As Canvas Size does, with no margins.
        after.rebase(crate::tools::crop(&base, Rect::new(100, 0, 100, 100)), (1.0, 1.0), -100.0, 0.0);
        assert_eq!(after.render(), before, "{source:?}");
    }
    assert!(matches!(d.shapes[0].kind, ShapeKind::Clone { .. }));
}
