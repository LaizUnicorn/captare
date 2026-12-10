//! The annotation document: base image, shapes, crop and canvas; rendering and
//! JSON (de)serialization.

use super::*;

#[derive(Serialize, Deserialize)]
struct Project {
    version: u32,
    shapes: Vec<Shape>,
    crop: Option<Rect>,
    #[serde(default)]
    canvas_padding: u32,
    #[serde(default = "transparent")]
    canvas_color: Rgba,
}

fn transparent() -> Rgba {
    Rgba::TRANSPARENT
}

/// Scaled base crops by (scale bits, region); two entries so the full-quality render and
/// a live-preview render at another scale don't evict each other.
type BaseCache = Mutex<Vec<(u32, Rect, Arc<Pixmap>)>>;

/// Exact output pixels of part of the document, for live editing previews: the
/// pixmap's top-left is output pixel (`x`, `y`) at `scale`.
pub struct Patch {
    pub x: i32,
    pub y: i32,
    pub scale: f32,
    pub pixmap: Pixmap,
}

pub struct Document {
    pub base: Arc<RgbaImage>,
    pub shapes: Vec<Shape>,
    /// Visible region of the base image (image coordinates); `None` = whole image.
    pub crop: Option<Rect>,
    /// Extra canvas around the (cropped) image, image pixels.
    pub canvas_padding: u32,
    pub canvas_color: Rgba,
    pub(super) base_cache: BaseCache,
}

impl Clone for Document {
    fn clone(&self) -> Self {
        Document {
            base: self.base.clone(),
            shapes: self.shapes.clone(),
            crop: self.crop,
            canvas_padding: self.canvas_padding,
            canvas_color: self.canvas_color,
            base_cache: Mutex::new(Vec::new()),
        }
    }
}

impl std::fmt::Debug for Document {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Document")
            .field("base", &self.base.dimensions())
            .field("shapes", &self.shapes.len())
            .field("crop", &self.crop)
            .finish()
    }
}

impl Document {
    pub fn new(base: RgbaImage) -> Document {
        Document {
            base: Arc::new(base),
            shapes: Vec::new(),
            crop: None,
            canvas_padding: 0,
            canvas_color: Rgba::TRANSPARENT,
            base_cache: Mutex::new(Vec::new()),
        }
    }

    /// Add a shape, assigning it a fresh id. Returns the id.
    pub fn add(&mut self, mut shape: Shape) -> u64 {
        shape.id = self.shapes.iter().map(|s| s.id).max().unwrap_or(0) + 1;
        let id = shape.id;
        self.shapes.push(shape);
        id
    }

    pub fn index_of(&self, id: u64) -> Option<usize> {
        self.shapes.iter().position(|s| s.id == id)
    }

    /// Visible base region (clamped crop).
    pub fn region(&self) -> Rect {
        let full = Rect::new(0, 0, self.base.width() as i32, self.base.height() as i32);
        self.crop.and_then(|c| c.intersect(&full)).unwrap_or(full)
    }

    /// Size of the exported image at scale 1.
    pub fn output_size(&self) -> (u32, u32) {
        let r = self.region();
        let p = self.canvas_padding.min(8192) as i64 * 2;
        ((r.w as i64 + p).max(0) as u32, (r.h as i64 + p).max(0) as u32)
    }

    /// Image-coordinate point that maps to output pixel (0, 0) is `-offset()`; i.e.
    /// `output = (image + offset) * scale`.
    pub fn offset(&self) -> Point {
        let r = self.region();
        let p = self.canvas_padding.min(8192) as f32;
        Point::new(p - r.x as f32, p - r.y as f32)
    }

    /// Convert an output-space point (at `scale`) to image coordinates.
    pub fn to_image_coords(&self, p: Point, scale: f32) -> Point {
        let o = self.offset();
        let s = if scale > 0.0 { scale } else { 1.0 };
        Point::new(p.x / s - o.x, p.y / s - o.y)
    }

    /// Full-resolution export.
    pub fn render(&self) -> RgbaImage {
        self.render_scaled(1.0)
    }

    /// Render at `scale` (e.g. 0.25 for a fast preview of a large image, 2.0 to zoom).
    pub fn render_scaled(&self, scale: f32) -> RgbaImage {
        match self.render_pixmap(scale) {
            Some(pm) => from_pixmap(&pm),
            None => RgbaImage::new(0, 0),
        }
    }

    /// Render to a premultiplied pixmap (what UIs usually want to upload as a texture).
    pub fn render_pixmap(&self, scale: f32) -> Option<Pixmap> {
        self.render_pixmap_without(scale, &[])
    }

    fn clamp_scale(scale: f32) -> f32 {
        if scale.is_finite() { scale.clamp(0.01, 16.0) } else { 1.0 }
    }

    fn ctx(&self, scale: f32) -> Ctx<'_> {
        let o = self.offset();
        Ctx { tf: Transform::from_scale(scale, scale).pre_translate(o.x, o.y), scale, base: &self.base }
    }

    /// Render every shape except those at the `skip` indices: the background a live
    /// preview of the skipped shapes is drawn over (see [`Document::render_patch`]).
    pub fn render_pixmap_without(&self, scale: f32, skip: &[usize]) -> Option<Pixmap> {
        let scale = Self::clamp_scale(scale);
        let (ow, oh) = self.output_size();
        let (w, h) = crate::clamp_size((ow as f32 * scale).round() as u64, (oh as f32 * scale).round() as u64);
        if ow == 0 || oh == 0 {
            return None;
        }
        let mut canvas = Pixmap::new(w, h)?;
        canvas.fill(skia_color(self.canvas_color));
        let region = self.region();
        let pad = self.canvas_padding.min(8192) as f32 * scale;
        if let Some(base) = self.base_pixmap(scale, region) {
            let paint = PixmapPaint { quality: FilterQuality::Bilinear, ..Default::default() };
            canvas.draw_pixmap(pad.round() as i32, pad.round() as i32, Pixmap::as_ref(&base), &paint, Transform::identity(), None);
        }
        let ctx = self.ctx(scale);
        for (i, s) in self.shapes.iter().enumerate() {
            if !skip.contains(&i) {
                draw_shape(&mut canvas, s, &ctx);
            }
        }
        Some(canvas)
    }

    /// Output-pixel area (at `scale`) that drawing `s` can change, shadows included.
    pub fn affected_area(&self, s: &Shape, scale: f32) -> Option<Rect> {
        let scale = Self::clamp_scale(scale);
        let (ow, oh) = self.output_size();
        let (w, h) = ((ow as f32 * scale).round() as i32, (oh as f32 * scale).round() as i32);
        if matches!(s.kind, ShapeKind::Spotlight) {
            return Some(Rect::new(0, 0, w, h));
        }
        let sw = s.stroke_w();
        let mut m = 4.0;
        if s.style.shadow {
            let blur = s.style.shadow_blur.filter(|b| b.is_finite()).map(|b| b.clamp(0.0, 200.0)).unwrap_or(4.0 + sw * 0.8);
            let off = s.style.shadow_offset.map(|(x, y)| x.abs().max(y.abs()).min(500.0)).unwrap_or(2.0 + sw * 0.4);
            m += blur * 1.6 + off + 22.0;
        }
        if matches!(s.kind, ShapeKind::Magnify) && s.style.shadow {
            // Its automatic shadow doesn't shrink with the view.
            m += 24.0 / scale;
        }
        if matches!(s.kind, ShapeKind::Blur) {
            m += s.style.effect_strength.clamp(1.0, 200.0) * 1.5;
        }
        let b = s.bounds_f().expand(m);
        let o = self.offset();
        let x0 = (((b.x0 + o.x) * scale).floor() as i32).max(0);
        let y0 = (((b.y0 + o.y) * scale).floor() as i32).max(0);
        let x1 = (((b.x1 + o.x) * scale).ceil() as i32).min(w);
        let y1 = (((b.y1 + o.y) * scale).ceil() as i32).min(h);
        (x1 > x0 && y1 > y0).then(|| Rect::new(x0, y0, x1 - x0, y1 - y0))
    }

    /// Exact output pixels of `shapes` drawn over `under` - this document rendered at
    /// `scale` without them ([`Document::render_pixmap_without`]) - limited to the
    /// area they affect and to `clip` (output pixels). Effects (blur, pixelate, magnify)
    /// sample `under`, so the patch matches the final render pixel for pixel.
    pub fn render_patch(&self, shapes: &[Shape], scale: f32, under: &Pixmap, clip: Option<Rect>) -> Option<Patch> {
        let scale = Self::clamp_scale(scale);
        let mut area: Option<Rect> = None;
        for s in shapes {
            if let Some(a) = self.affected_area(s, scale) {
                area = Some(match area {
                    Some(r) => {
                        let (x0, y0) = (r.x.min(a.x), r.y.min(a.y));
                        Rect::new(x0, y0, r.right().max(a.right()) - x0, r.bottom().max(a.bottom()) - y0)
                    }
                    None => a,
                });
            }
        }
        let full = Rect::new(0, 0, under.width() as i32, under.height() as i32);
        let mut area = area?.intersect(&full)?;
        if let Some(c) = clip {
            area = area.intersect(&c)?;
        }
        let mut pixmap = under.clone_rect(IntRect::from_xywh(area.x, area.y, area.w as u32, area.h as u32)?)?;
        let mut ctx = self.ctx(scale);
        ctx.tf = ctx.tf.post_translate(-area.x as f32, -area.y as f32);
        for s in shapes {
            if matches!(s.kind, ShapeKind::Spotlight) && clip.is_some() {
                // Spotlight dims relative to the whole canvas; draw it unclipped.
                let mut whole = under.clone();
                let full_ctx = self.ctx(scale);
                draw_shape(&mut whole, s, &full_ctx);
                pixmap = whole.clone_rect(IntRect::from_xywh(area.x, area.y, area.w as u32, area.h as u32)?)?;
                continue;
            }
            draw_shape(&mut pixmap, s, &ctx);
        }
        Some(Patch { x: area.x, y: area.y, scale, pixmap })
    }

    /// Cropped base region at `scale`, cached between renders.
    fn base_pixmap(&self, scale: f32, region: Rect) -> Option<Arc<Pixmap>> {
        let key = scale.to_bits();
        if let Ok(c) = self.base_cache.lock()
            && let Some((_, _, pm)) = c.iter().find(|(k, r, _)| *k == key && *r == region)
        {
            return Some(pm.clone());
        }
        let cropped = crate::tools::crop(&self.base, region);
        let (tw, th) = (
            ((region.w as f32 * scale).round() as u32).max(1),
            ((region.h as f32 * scale).round() as u32).max(1),
        );
        let img = if (tw, th) == cropped.dimensions() {
            cropped
        } else if scale < 1.0 {
            crate::ops::resize(&cropped, tw, th, image::imageops::FilterType::Triangle)
        } else {
            image::imageops::resize(&cropped, tw, th, image::imageops::FilterType::Nearest)
        };
        let pm = Arc::new(to_pixmap(&img)?);
        if let Ok(mut c) = self.base_cache.lock() {
            c.retain(|(_, r, _)| *r == region);
            if c.len() >= 2 {
                c.remove(0);
            }
            c.push((key, region, pm.clone()));
        }
        Some(pm)
    }

    /// Topmost shape under `p` (image coordinates).
    pub fn shape_at(&self, p: Point) -> Option<usize> {
        self.shape_at_within(p, 4.0)
    }

    /// Topmost shape under `p` (image coordinates), counting a miss by up to
    /// `tolerance` image pixels as a hit. A view zoomed out passes a larger tolerance,
    /// so thin shapes stay as easy to click as on screen.
    pub fn shape_at_within(&self, p: Point, tolerance: f32) -> Option<usize> {
        let tol = if tolerance.is_finite() { tolerance.clamp(0.0, 10_000.0) } else { 4.0 };
        self.shapes.iter().rposition(|s| s.hit_test(p, tol))
    }

    /// The color shown at image point `p`, annotations included, or `None` when the
    /// point is outside the visible (cropped) image. Only a small area around the
    /// point is rendered.
    pub fn color_at(&self, p: Point) -> Option<Rgba> {
        const AROUND: i32 = 64;
        if !p.x.is_finite() || !p.y.is_finite() {
            return None;
        }
        let region = self.region();
        let (x, y) = (p.x.floor() as i32, p.y.floor() as i32);
        if x < region.x || y < region.y || x >= region.right() || y >= region.bottom() {
            return None;
        }
        let area = Rect::new(x - AROUND, y - AROUND, 2 * AROUND + 1, 2 * AROUND + 1).intersect(&region)?;
        let mut part = self.clone();
        part.crop = Some(area);
        part.canvas_padding = 0;
        let img = part.render();
        img.get_pixel_checked((x - area.x) as u32, (y - area.y) as u32).map(|px| Rgba(px.0))
    }

    /// A copy of `s` that no longer depends on this document's image: a cloned area
    /// becomes a picture of the pixels it shows now. Other shapes are copied as they are.
    pub fn detached(&self, s: &Shape) -> Shape {
        let mut t = s.clone();
        if let ShapeKind::Clone { source } = &s.kind
            && let Ok(png) = crate::encode::encode_png(&crate::tools::crop(&self.base, *source))
        {
            t.kind = ShapeKind::Image { png: Arc::new(png) };
        }
        t
    }

    /// Number step markers in drawing order starting at `start` (ShareX keeps steps
    /// sequential, so deleting or reordering one renumbers the rest). Returns whether
    /// anything changed.
    pub fn renumber_steps(&mut self, start: u32) -> bool {
        let mut n = start;
        let mut changed = false;
        for s in &mut self.shapes {
            if let ShapeKind::Step { number } = &mut s.kind {
                changed |= *number != n;
                *number = n;
                n = n.saturating_add(1);
            }
        }
        changed
    }

    /// Replace the base image, moving every shape by (`dx`, `dy`) and scaling it by `k`
    /// (across, down) first (canvas resize / image resize keep annotations editable). Clears the crop.
    /// A cloned area whose source isn't all in the new base becomes a picture of its own.
    pub fn rebase(&mut self, base: RgbaImage, k: (f32, f32), dx: f32, dy: f32) {
        let (old, new) = (self.region(), Rect::new(0, 0, base.width() as i32, base.height() as i32));
        let holds = |r: &Rect, part: &Rect| r.intersect(part) == Some(*part);
        self.shapes = self
            .shapes
            .iter()
            .map(|s| {
                let mut t = if (k.0 - 1.0).abs() > 1e-6 || (k.1 - 1.0).abs() > 1e-6 { s.scaled_xy(k.0, k.1) } else { s.clone() };
                t.translate(dx, dy);
                if let (ShapeKind::Clone { source: from }, ShapeKind::Clone { source }) = (&s.kind, &mut t.kind) {
                    *source = Rect::new(source.x + dx.round() as i32, source.y + dy.round() as i32, source.w, source.h);
                    if !(holds(&old, from) && holds(&new, source)) {
                        let part = crate::tools::crop(&self.base, *from);
                        if let Ok(png) = crate::encode::encode_png(&part) {
                            t.kind = ShapeKind::Image { png: Arc::new(png) };
                        }
                    }
                }
                t
            })
            .collect();
        self.base = Arc::new(base);
        self.crop = None;
        if let Ok(mut c) = self.base_cache.lock() {
            c.clear();
        }
    }

    pub fn next_step_number(&self) -> u32 {
        self.shapes
            .iter()
            .filter_map(|s| if let ShapeKind::Step { number } = s.kind { Some(number) } else { None })
            .max()
            .unwrap_or(0)
            + 1
    }

    /// Serialize shapes, crop and canvas settings (not the base image) as JSON.
    pub fn to_json(&self) -> String {
        let p = Project {
            version: 1,
            shapes: self.shapes.clone(),
            crop: self.crop,
            canvas_padding: self.canvas_padding,
            canvas_color: self.canvas_color,
        };
        serde_json::to_string_pretty(&p).unwrap_or_default()
    }

    pub fn from_json(base: RgbaImage, s: &str) -> Result<Document> {
        let p: Project = serde_json::from_str(s).context("invalid annotation project")?;
        let mut d = Document::new(base);
        d.shapes = p.shapes;
        d.crop = p.crop;
        d.canvas_padding = p.canvas_padding.min(8192);
        d.canvas_color = p.canvas_color;
        Ok(d)
    }
}
