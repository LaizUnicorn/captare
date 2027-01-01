//! Drawings: shadow, backgrounds, borders, watermarks, images, text and particles.

use super::*;

pub(super) fn shadow(img: &RgbaImage, radius: f32, ox: i32, oy: i32, color: Rgba) -> RgbaImage {
    let radius = finite(radius, 0.0).clamp(0.0, 500.0);
    let spread = (radius * 1.5).ceil() as i64;
    let (ox, oy) = (ox.clamp(-4096, 4096) as i64, oy.clamp(-4096, 4096) as i64);
    let left = spread + (-ox).max(0);
    let right = spread + ox.max(0);
    let top = spread + (-oy).max(0);
    let bottom = spread + oy.max(0);
    let (w, h) = clamp_size(
        (img.width() as i64 + left + right) as u64,
        (img.height() as i64 + top + bottom) as u64,
    );
    // Shadow silhouette: image alpha tinted with the shadow color.
    let mut sil = RgbaImage::new(w, h);
    let [cr, cg, cb, ca] = color.0;
    for (x, y, p) in img.enumerate_pixels() {
        let (sx, sy) = (x as i64 + left + ox, y as i64 + top + oy);
        if sx >= 0 && sy >= 0 && (sx as u32) < w && (sy as u32) < h {
            let a = (p[3] as u32 * ca as u32 / 255) as u8;
            sil.put_pixel(sx as u32, sy as u32, Px([cr, cg, cb, a]));
        }
    }
    let mut out = blur(&sil, radius);
    imageops::overlay(&mut out, img, left, top);
    out
}

pub(super) enum Fill {
    Solid(Rgba),
    Gradient(Rgba, Rgba, f32),
}

pub(super) fn background(img: &RgbaImage, fill: Fill, padding: u32, radius: f32) -> RgbaImage {
    let (w, h) = clamp_size(img.width() as u64 + 2 * padding as u64, img.height() as u64 + 2 * padding as u64);
    let Some(mut pm) = Pixmap::new(w, h) else { return img.clone() };
    let mut paint = Paint { anti_alias: true, ..Default::default() };
    match fill {
        Fill::Solid(c) => paint.set_color(skia_color(c)),
        Fill::Gradient(a, b, angle) => {
            let (s, c) = finite(angle, 135.0).to_radians().sin_cos();
            let (cx, cy) = (w as f32 / 2.0, h as f32 / 2.0);
            // Project the rectangle onto the gradient direction so it spans corner to corner.
            let half = (cx * c.abs() + cy * s.abs()).max(1.0);
            let start = Point::from_xy(cx - c * half, cy - s * half);
            let end = Point::from_xy(cx + c * half, cy + s * half);
            match LinearGradient::new(
                start,
                end,
                vec![GradientStop::new(0.0, skia_color(a)), GradientStop::new(1.0, skia_color(b))],
                SpreadMode::Pad,
                Transform::identity(),
            ) {
                Some(sh) => paint.shader = sh,
                None => paint.set_color(skia_color(a)),
            }
        }
    }
    if let Some(path) = rounded_rect(0.0, 0.0, w as f32, h as f32, radius) {
        pm.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
    }
    let mut out = from_pixmap(&pm);
    imageops::overlay(&mut out, img, padding as i64, padding as i64);
    out
}

pub(super) fn anchor_pos(anchor: Anchor, cw: f32, ch: f32, w: f32, h: f32, margin: f32) -> (f32, f32) {
    let x = match anchor {
        Anchor::TopLeft | Anchor::Left | Anchor::BottomLeft => margin,
        Anchor::Top | Anchor::Center | Anchor::Bottom => (cw - w) / 2.0,
        _ => cw - w - margin,
    };
    let y = match anchor {
        Anchor::TopLeft | Anchor::Top | Anchor::TopRight => margin,
        Anchor::Left | Anchor::Center | Anchor::Right => (ch - h) / 2.0,
        _ => ch - h - margin,
    };
    (x, y)
}

pub(super) fn watermark_text(img: RgbaImage, text: &str, color: Rgba, size: f32, anchor: Anchor, margin: u32) -> RgbaImage {
    if text.is_empty() {
        return img;
    }
    let size = finite(size, 18.0).clamp(4.0, 512.0);
    let l = crate::text::layout(text, size, "sans-serif", true, false, None);
    let Some(path) = l.path else { return img };
    let Some(mut pm) = to_pixmap(&img) else { return img };
    let (x, y) = anchor_pos(anchor, img.width() as f32, img.height() as f32, l.width, l.height, margin as f32);
    // Subtle contrasting shadow keeps the mark legible on any background.
    let mut shadow = Paint { anti_alias: true, ..Default::default() };
    shadow.set_color(tiny_skia::Color::from_rgba8(0, 0, 0, (color.0[3] as u32 * 110 / 255) as u8));
    pm.fill_path(&path, &shadow, FillRule::Winding, Transform::from_translate(x + 1.0, y + 1.5), None);
    let mut paint = Paint { anti_alias: true, ..Default::default() };
    paint.set_color(skia_color(color));
    pm.fill_path(&path, &paint, FillRule::Winding, Transform::from_translate(x, y), None);
    from_pixmap(&pm)
}


pub(super) fn watermark_image(img: RgbaImage, path: &str, anchor: Anchor, margin: u32, opacity: f32) -> RgbaImage {
    if path.is_empty() {
        return img;
    }
    let mark = match crate::encode::open(std::path::Path::new(path)) {
        Ok(m) => m,
        Err(e) => {
            log::warn!("watermark left out: {e:#}");
            return img;
        }
    };
    let (Some(mut pm), Some(mpm)) = (to_pixmap(&img), to_pixmap(&mark)) else { return img };
    let (x, y) = anchor_pos(
        anchor,
        img.width() as f32,
        img.height() as f32,
        mark.width() as f32,
        mark.height() as f32,
        margin as f32,
    );
    let paint = PixmapPaint { opacity: finite(opacity, 1.0).clamp(0.0, 1.0), ..Default::default() };
    pm.draw_pixmap(x.round() as i32, y.round() as i32, mpm.as_ref(), &paint, Transform::identity(), None);
    from_pixmap(&pm)
}


/// Linear gradient shader across a `w`×`h` box.
pub(crate) fn gradient_shader(g: &Gradient, x: f32, y: f32, w: f32, h: f32) -> Option<Shader<'static>> {
    let mut stops: Vec<GradientStop> =
        g.stops.iter().map(|(p, c)| GradientStop::new(if p.is_finite() { p.clamp(0.0, 1.0) } else { 0.0 }, skia_color(*c))).collect();
    if stops.is_empty() {
        return None;
    }
    if stops.len() == 1 {
        stops.push(stops[0]);
    }
    let (s, c) = finite(g.angle, 90.0).to_radians().sin_cos();
    let (cx, cy) = (x + w / 2.0, y + h / 2.0);
    let half = (w / 2.0 * c.abs() + h / 2.0 * s.abs()).max(0.5);
    LinearGradient::new(
        Point::from_xy(cx - c * half, cy - s * half),
        Point::from_xy(cx + c * half, cy + s * half),
        stops,
        SpreadMode::Pad,
        Transform::identity(),
    )
}

pub(super) fn paint_for(color: Rgba, gradient: Option<&Gradient>, x: f32, y: f32, w: f32, h: f32) -> Paint<'static> {
    let mut paint = Paint { anti_alias: true, ..Default::default() };
    match gradient.and_then(|g| gradient_shader(g, x, y, w, h)) {
        Some(sh) => paint.shader = sh,
        None => paint.set_color(skia_color(color)),
    }
    paint
}

pub(super) fn dash_for(style: DashStyle, width: f32) -> Option<StrokeDash> {
    let w = width.max(1.0);
    match style {
        DashStyle::Solid => None,
        DashStyle::Dash => StrokeDash::new(vec![w * 3.0, w], 0.0),
        DashStyle::Dot => StrokeDash::new(vec![w, w], 0.0),
        DashStyle::DashDot => StrokeDash::new(vec![w * 3.0, w, w, w], 0.0),
    }
}

pub(super) fn draw_border(img: &RgbaImage, kind: BorderType, size: u32, dash: DashStyle, color: Rgba, gradient: Option<&Gradient>) -> RgbaImage {
    let size = size.clamp(1, 4096);
    let base = match kind {
        BorderType::Outside => expand(img, size, Rgba::TRANSPARENT),
        BorderType::Inside => img.clone(),
    };
    let (w, h) = base.dimensions();
    let Some(mut pm) = to_pixmap(&base) else { return base };
    let half = size as f32 / 2.0;
    let Some(rect) = tiny_skia::Rect::from_xywh(half, half, w as f32 - size as f32, h as f32 - size as f32) else { return base };
    let path = PathBuilder::from_rect(rect);
    let paint = paint_for(color, gradient, 0.0, 0.0, w as f32, h as f32);
    let stroke = Stroke { width: size as f32, dash: dash_for(dash, size as f32), line_join: tiny_skia::LineJoin::Miter, ..Default::default() };
    pm.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    from_pixmap(&pm)
}


pub(super) fn load_image(path: &str) -> Option<RgbaImage> {
    if path.trim().is_empty() {
        return None;
    }
    match crate::encode::open(std::path::Path::new(path)) {
        Ok(i) => Some(i),
        Err(e) => {
            log::warn!("image effect left out: {e:#}");
            None
        }
    }
}

/// Draw `bg` behind the image: tiled, centered (scaled to cover) or stretched.
pub(super) fn background_image(img: RgbaImage, path: &str, center: bool, tile: bool) -> RgbaImage {
    let Some(bg) = load_image(path) else { return img };
    let (w, h) = img.dimensions();
    let mut out = if tile {
        let mut o = RgbaImage::new(w, h);
        let mut y = 0;
        while y < h {
            let mut x = 0;
            while x < w {
                imageops::overlay(&mut o, &bg, x as i64, y as i64);
                x += bg.width().max(1);
            }
            y += bg.height().max(1);
        }
        o
    } else if center {
        let s = (w as f32 / bg.width() as f32).max(h as f32 / bg.height() as f32);
        let (sw, sh) = clamp_size((bg.width() as f32 * s).ceil() as u64, (bg.height() as f32 * s).ceil() as u64);
        let scaled = crate::ops::resize(&bg, sw, sh, imageops::FilterType::CatmullRom);
        let mut o = RgbaImage::new(w, h);
        imageops::overlay(&mut o, &scaled, (w as i64 - sw as i64) / 2, (h as i64 - sh as i64) / 2);
        o
    } else {
        crate::ops::resize(&bg, w, h, imageops::FilterType::CatmullRom)
    };
    imageops::overlay(&mut out, &img, 0, 0);
    out
}

pub(super) fn checkerboard(img: RgbaImage, size: u32, c1: Rgba, c2: Rgba) -> RgbaImage {
    let size = size.max(1);
    let mut out = RgbaImage::from_fn(img.width(), img.height(), |x, y| if (x / size + y / size).is_multiple_of(2) { Px(c1.0) } else { Px(c2.0) });
    imageops::overlay(&mut out, &img, 0, 0);
    out
}

/// Position of a `w`×`h` box inside `cw`×`ch` for an anchor, offset inward from edges.
pub(super) fn place(anchor: Anchor, cw: f32, ch: f32, w: f32, h: f32, off: (i32, i32)) -> (f32, f32) {
    let (ox, oy) = (off.0 as f32, off.1 as f32);
    let x = match anchor {
        Anchor::TopLeft | Anchor::Left | Anchor::BottomLeft => ox,
        Anchor::Top | Anchor::Center | Anchor::Bottom => (cw - w) / 2.0 + ox,
        _ => cw - w - ox,
    };
    let y = match anchor {
        Anchor::TopLeft | Anchor::Top | Anchor::TopRight => oy,
        Anchor::Left | Anchor::Center | Anchor::Right => (ch - h) / 2.0 + oy,
        _ => ch - h - oy,
    };
    (x, y)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_image(
    img: RgbaImage,
    path: &str,
    placement: Anchor,
    offset: (i32, i32),
    mode: ImageSizeMode,
    size: (i32, i32),
    opacity: u32,
    tile: bool,
    auto_hide: bool,
) -> RgbaImage {
    let Some(mark) = load_image(path) else { return img };
    let (cw, ch) = (img.width() as f32, img.height() as f32);
    let (mw, mh) = (mark.width() as f32, mark.height() as f32);
    let dim = |v: i32, other_ratio: f32, base: f32| -> f32 {
        if v <= 0 { -1.0 } else { v as f32 * other_ratio * base }
    };
    let (tw, th) = match mode {
        ImageSizeMode::DontResize => (mw, mh),
        ImageSizeMode::AbsoluteSize => (dim(size.0, 1.0, 1.0), dim(size.1, 1.0, 1.0)),
        ImageSizeMode::PercentageOfWatermark => (dim(size.0, 0.01, mw), dim(size.1, 0.01, mh)),
        ImageSizeMode::PercentageOfCanvas => (dim(size.0, 0.01, cw), dim(size.1, 0.01, ch)),
    };
    // -1 keeps the aspect ratio from the other dimension.
    let (tw, th) = match (tw > 0.0, th > 0.0) {
        (true, true) => (tw, th),
        (true, false) => (tw, mh * tw / mw),
        (false, true) => (mw * th / mh, th),
        (false, false) => (mw, mh),
    };
    if auto_hide && (tw > cw || th > ch) {
        return img;
    }
    let (tw, th) = clamp_size(tw.round() as u64, th.round() as u64);
    let mark = if (tw, th) == mark.dimensions() { mark } else { crate::ops::resize(&mark, tw, th, imageops::FilterType::CatmullRom) };
    let (Some(mut pm), Some(mpm)) = (to_pixmap(&img), to_pixmap(&mark)) else { return img };
    let paint = PixmapPaint { opacity: (opacity.min(100) as f32 / 100.0), quality: tiny_skia::FilterQuality::Bilinear, ..Default::default() };
    if tile {
        let mut y = 0;
        while y < img.height() {
            let mut x = 0;
            while x < img.width() {
                pm.draw_pixmap(x as i32, y as i32, mpm.as_ref(), &paint, Transform::identity(), None);
                x += tw.max(1);
            }
            y += th.max(1);
        }
    } else {
        let (x, y) = place(placement, cw, ch, tw as f32, th as f32, offset);
        pm.draw_pixmap(x.round() as i32, y.round() as i32, mpm.as_ref(), &paint, Transform::identity(), None);
    }
    from_pixmap(&pm)
}


/// ShareX "Text watermark": text in an optional rounded, bordered background box.
pub(super) fn draw_text(img: RgbaImage, e: &ImageEffect) -> RgbaImage {
    let ImageEffect::DrawText {
        text,
        placement,
        offset_x,
        offset_y,
        auto_hide,
        font_family,
        font_size,
        bold,
        text_color,
        draw_text_shadow,
        text_shadow_color,
        text_shadow_offset_x,
        text_shadow_offset_y,
        corner_radius,
        padding,
        draw_border,
        border_color,
        border_size,
        draw_background,
        background_color,
        use_gradient,
        gradient,
    } = e
    else {
        return img;
    };
    if text.is_empty() {
        return img;
    }
    let size = finite(*font_size, 15.0).clamp(4.0, 1024.0);
    let l = crate::text::layout(text, size, font_family, *bold, false, None);
    let Some(path) = l.path else { return img };
    let pad = (*padding).min(1000) as f32;
    let (bw, bh) = (l.width + pad * 2.0, l.height + pad * 2.0);
    let (cw, ch) = (img.width() as f32, img.height() as f32);
    if *auto_hide && (bw > cw || bh > ch) {
        return img;
    }
    let (x, y) = place(*placement, cw, ch, bw, bh, (*offset_x, *offset_y));
    let Some(mut pm) = to_pixmap(&img) else { return img };
    let rect = rounded_rect(x, y, bw, bh, *corner_radius as f32);
    if let Some(r) = &rect {
        if *draw_background {
            let paint = paint_for(*background_color, use_gradient.then_some(gradient), x, y, bw, bh);
            pm.fill_path(r, &paint, FillRule::Winding, Transform::identity(), None);
        }
        if *draw_border && *border_size > 0 {
            let mut paint = Paint { anti_alias: true, ..Default::default() };
            paint.set_color(skia_color(*border_color));
            let st = Stroke { width: *border_size as f32, ..Default::default() };
            pm.stroke_path(r, &paint, &st, Transform::identity(), None);
        }
    }
    let (tx, ty) = (x + pad, y + pad);
    if *draw_text_shadow {
        let mut p = Paint { anti_alias: true, ..Default::default() };
        p.set_color(skia_color(*text_shadow_color));
        pm.fill_path(&path, &p, FillRule::Winding, Transform::from_translate(tx + *text_shadow_offset_x as f32, ty + *text_shadow_offset_y as f32), None);
    }
    let mut p = Paint { anti_alias: true, ..Default::default() };
    p.set_color(skia_color(*text_color));
    pm.fill_path(&path, &p, FillRule::Winding, Transform::from_translate(tx, ty), None);
    from_pixmap(&pm)
}


/// ShareX "Text (extended)": large text with gradient fill, outline, shadow and angle.
pub(super) fn draw_text_ex(img: RgbaImage, e: &ImageEffect) -> RgbaImage {
    let ImageEffect::DrawTextEx {
        text,
        placement,
        offset_x,
        offset_y,
        angle,
        auto_hide,
        font_family,
        font_size,
        bold,
        color,
        use_gradient,
        gradient,
        outline,
        outline_size,
        outline_color,
        shadow,
        shadow_offset_x,
        shadow_offset_y,
        shadow_color,
    } = e
    else {
        return img;
    };
    if text.is_empty() {
        return img;
    }
    let size = finite(*font_size, 36.0).clamp(4.0, 2048.0);
    let l = crate::text::layout(text, size, font_family, *bold, false, None);
    let Some(path) = l.path else { return img };
    let (cw, ch) = (img.width() as f32, img.height() as f32);
    let (w, h) = (l.width, l.height);
    // Rotated bounding box for placement and auto-hide.
    let (s, c) = finite(*angle, 0.0).to_radians().sin_cos();
    let (rw, rh) = (w * c.abs() + h * s.abs(), w * s.abs() + h * c.abs());
    if *auto_hide && (rw > cw || rh > ch) {
        return img;
    }
    let (bx, by) = place(*placement, cw, ch, rw, rh, (*offset_x, *offset_y));
    let t = Transform::from_translate(bx + rw / 2.0, by + rh / 2.0).pre_rotate(finite(*angle, 0.0)).pre_translate(-w / 2.0, -h / 2.0);
    let Some(mut pm) = to_pixmap(&img) else { return img };
    if *shadow {
        let mut p = Paint { anti_alias: true, ..Default::default() };
        p.set_color(skia_color(*shadow_color));
        let ts = Transform::from_translate(*shadow_offset_x as f32, *shadow_offset_y as f32).pre_concat(t);
        if *outline && *outline_size > 0 {
            let st = Stroke { width: *outline_size as f32 * 2.0, line_join: tiny_skia::LineJoin::Round, ..Default::default() };
            pm.stroke_path(&path, &p, &st, ts, None);
        }
        pm.fill_path(&path, &p, FillRule::Winding, ts, None);
    }
    if *outline && *outline_size > 0 {
        let mut p = Paint { anti_alias: true, ..Default::default() };
        p.set_color(skia_color(*outline_color));
        let st = Stroke { width: *outline_size as f32 * 2.0, line_join: tiny_skia::LineJoin::Round, ..Default::default() };
        pm.stroke_path(&path, &p, &st, t, None);
    }
    let mut paint = paint_for(*color, use_gradient.then_some(gradient), 0.0, 0.0, w, h);
    if let Some(g) = use_gradient.then_some(gradient).and_then(|g| gradient_shader(g, 0.0, 0.0, w, h)) {
        paint.shader = g;
    }
    pm.fill_path(&path, &paint, FillRule::Winding, t, None);
    from_pixmap(&pm)
}


/// ShareX "Particles": scatter images from a folder (or soft dots) over the image.
pub(super) fn particles(img: RgbaImage, e: &ImageEffect) -> RgbaImage {
    let ImageEffect::DrawParticles {
        folder,
        color,
        count,
        background,
        random_size,
        size_min,
        size_max,
        random_angle,
        angle_min,
        angle_max,
        random_opacity,
        opacity_min,
        opacity_max,
        no_overlap,
        no_overlap_offset,
        edge_overlap,
        seed,
    } = e
    else {
        return img;
    };
    let mut sprites: Vec<RgbaImage> = Vec::new();
    if !folder.trim().is_empty()
        && let Ok(rd) = std::fs::read_dir(folder).inspect_err(|e| log::warn!("particles: the folder {folder} can't be read ({e}); drawing plain ones"))
    {
        let mut files: Vec<_> = rd
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| {
                matches!(p.extension().and_then(|x| x.to_str()).map(|x| x.to_ascii_lowercase()).as_deref(), Some("png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp"))
            })
            .collect();
        files.sort();
        for f in files.into_iter().take(64) {
            match crate::encode::open(&f) {
                Ok(i) => sprites.push(i),
                Err(e) => log::warn!("particles: skipping a picture: {e:#}"),
            }
        }
        if sprites.is_empty() {
            log::warn!("particles: no pictures in {folder}; drawing plain ones");
        }
    }
    let (cw, ch) = img.dimensions();
    let (Some(mut layer), Some(src)) = (Pixmap::new(cw, ch), to_pixmap(&img)) else { return img };
    let mut rng = Rng::new(*seed as u64 ^ image_seed(&img));
    let mut placed: Vec<tiny_skia::Rect> = Vec::new();
    let count = (*count).min(5000);
    for _ in 0..count {
        let sprite = if sprites.is_empty() { None } else { Some(&sprites[rng.range(0, sprites.len() as i64 - 1) as usize]) };
        let native = sprite.map(|s| s.width().max(s.height())).unwrap_or(*size_max.max(size_min));
        let size = if *random_size { rng.range(*size_min as i64, *size_max as i64).max(1) as f32 } else { native.max(1) as f32 };
        let (sw, sh) = match sprite {
            Some(s) => {
                let k = size / s.width().max(s.height()) as f32;
                (s.width() as f32 * k, s.height() as f32 * k)
            }
            None => (size, size),
        };
        let angle = if *random_angle { rng.range(*angle_min as i64, *angle_max as i64) as f32 } else { 0.0 };
        let opacity = if *random_opacity { rng.range(*opacity_min as i64, *opacity_max as i64).clamp(0, 100) as f32 / 100.0 } else { 1.0 };
        let mut pos = None;
        for _attempt in 0..(if *no_overlap { 30 } else { 1 }) {
            let (x, y) = if *edge_overlap {
                (rng.range(-(sw as i64) / 2, cw as i64 - (sw as i64) / 2) as f32, rng.range(-(sh as i64) / 2, ch as i64 - (sh as i64) / 2) as f32)
            } else {
                (rng.range(0, (cw as i64 - sw as i64).max(0)) as f32, rng.range(0, (ch as i64 - sh as i64).max(0)) as f32)
            };
            let Some(r) = tiny_skia::Rect::from_xywh(x, y, sw.max(1.0), sh.max(1.0)) else { continue };
            let off = *no_overlap_offset as f32;
            let clash = *no_overlap
                && placed.iter().any(|p| {
                    tiny_skia::Rect::from_ltrb(p.left() - off, p.top() - off, p.right() + off, p.bottom() + off)
                        .is_some_and(|q| q.intersect(&r).is_some())
                });
            if !clash {
                pos = Some(r);
                break;
            }
        }
        let Some(r) = pos else { continue };
        placed.push(r);
        let t = Transform::from_translate(r.x() + r.width() / 2.0, r.y() + r.height() / 2.0).pre_rotate(angle).pre_translate(-r.width() / 2.0, -r.height() / 2.0);
        match sprite {
            Some(s) => {
                let Some(spm) = to_pixmap(s) else { continue };
                let k = r.width() / s.width() as f32;
                let paint = PixmapPaint { opacity, quality: tiny_skia::FilterQuality::Bilinear, ..Default::default() };
                layer.draw_pixmap(0, 0, spm.as_ref(), &paint, t.pre_scale(k, k), None);
            }
            None => {
                // Soft dot: radial gradient from the color to transparent.
                let rad = r.width() / 2.0;
                let mut c0 = color.0;
                c0[3] = (c0[3] as f32 * opacity) as u8;
                let c1 = [c0[0], c0[1], c0[2], 0];
                let mut paint = Paint { anti_alias: true, ..Default::default() };
                if let Some(sh) = RadialGradient::new(
                    Point::from_xy(rad, rad),
                    0.0,
                    Point::from_xy(rad, rad),
                    rad,
                    vec![GradientStop::new(0.0, skia_color(Rgba(c0))), GradientStop::new(0.55, skia_color(Rgba(c0))), GradientStop::new(1.0, skia_color(Rgba(c1)))],
                    SpreadMode::Pad,
                    Transform::identity(),
                ) {
                    paint.shader = sh;
                }
                if let Some(p) = PathBuilder::from_circle(rad, rad, rad) {
                    layer.fill_path(&p, &paint, FillRule::Winding, t, None);
                }
            }
        }
    }
    let mut out = if *background {
        let mut base = layer;
        base.draw_pixmap(0, 0, src.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
        base
    } else {
        let mut base = src;
        base.draw_pixmap(0, 0, layer.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
        base
    };
    let _ = &mut out;
    from_pixmap(&out)
}

/// Draw a straight line at fixed coordinates.
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_line(img: RgbaImage, x1: i32, y1: i32, x2: i32, y2: i32, width: u32, color: Rgba, dash_style: DashStyle) -> RgbaImage {
    if width == 0 || color.0[3] == 0 {
        return img;
    }
    let Some(mut pm) = to_pixmap(&img) else { return img };
    let mut pb = PathBuilder::new();
    pb.move_to(x1 as f32, y1 as f32);
    pb.line_to(x2 as f32, y2 as f32);
    let Some(path) = pb.finish() else { return img };
    let mut paint = Paint { anti_alias: true, ..Default::default() };
    paint.set_color(skia_color(color));
    let w = (width.min(200)) as f32;
    let stroke = Stroke { width: w, dash: dash_for(dash_style, w), line_cap: tiny_skia::LineCap::Round, ..Default::default() };
    pm.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    from_pixmap(&pm)
}


/// Draw a rectangle or ellipse at fixed coordinates.
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_shape(
    img: RgbaImage,
    shape: captare_core::effects::DrawShapeKind,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    stroke_width: u32,
    stroke_color: Rgba,
    fill_color: Rgba,
    corner_radius: u32,
) -> RgbaImage {
    if width == 0 || height == 0 {
        return img;
    }
    let Some(mut pm) = to_pixmap(&img) else { return img };
    let (fx, fy, fw, fh) = (x as f32, y as f32, width.min(10_000) as f32, height.min(10_000) as f32);
    let path = match shape {
        captare_core::effects::DrawShapeKind::Rectangle => rounded_rect(fx, fy, fw, fh, corner_radius as f32),
        captare_core::effects::DrawShapeKind::Ellipse => {
            PathBuilder::from_oval(tiny_skia::Rect::from_xywh(fx, fy, fw, fh).unwrap_or(tiny_skia::Rect::from_xywh(0.0, 0.0, 1.0, 1.0).expect("non-empty")))
        }
    };
    let Some(path) = path else { return img };
    if fill_color.0[3] > 0 {
        let mut paint = Paint { anti_alias: true, ..Default::default() };
        paint.set_color(skia_color(fill_color));
        pm.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
    }
    if stroke_width > 0 && stroke_color.0[3] > 0 {
        let mut paint = Paint { anti_alias: true, ..Default::default() };
        paint.set_color(skia_color(stroke_color));
        let stroke = Stroke { width: stroke_width.min(200) as f32, ..Default::default() };
        pm.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }
    from_pixmap(&pm)
}


#[cfg(test)]
mod tests {
    use super::*;
    use captare_core::effects::DrawShapeKind;

    #[test]
    fn draw_line_and_shape_render() {
        let base = RgbaImage::from_pixel(100, 100, Px([0, 0, 0, 255]));
        let lined = draw_line(base.clone(), 0, 50, 100, 50, 6, Rgba::RED, DashStyle::Solid);
        assert!(lined.get_pixel(50, 50)[0] > 200);
        assert_eq!(lined.get_pixel(50, 10)[0], 0);
        let rect = draw_shape(base.clone(), DrawShapeKind::Rectangle, 20, 20, 40, 40, 4, Rgba::WHITE, Rgba::RED, 0);
        assert!(rect.get_pixel(40, 40)[0] > 200);
        assert!(rect.get_pixel(20, 40)[1] > 200);
        let ell = draw_shape(base, DrawShapeKind::Ellipse, 20, 20, 40, 40, 0, Rgba::TRANSPARENT, Rgba::RED, 0);
        assert!(ell.get_pixel(40, 40)[0] > 200);
        assert_eq!(ell.get_pixel(21, 21)[0], 0);
    }
}