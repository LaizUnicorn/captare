//! Document edits: undo/redo, styling the selection, inserting images and text,
//! cut-out, and whole-image operations (resize, canvas size, rotate, effects).

use super::*;

impl Editor {
    pub(super) fn commit(&mut self, cx: &mut Context<Self>) {
        self.crop_box = None;
        self.dirty = true;
        self.revision = self.revision.wrapping_add(1);
        self.rerender(cx);
    }

    pub(super) fn push_undo(&mut self) {
        self.undo_tag = None;
        self.history.push(self.doc.clone());
        if self.history.len() > 200 {
            self.history.remove(0);
        }
        self.future.clear();
        self.drag_future = None;
        // Snapshots share the image until a whole-image change makes a new one: keep the
        // images the history holds under the memory limit, dropping the oldest steps.
        while self.history.len() > 1 && undo_bytes(&self.doc, &self.history) > UNDO_MEMORY_LIMIT {
            self.history.remove(0);
        }
    }

    /// Like [`Editor::push_undo`], but repeated edits with the same `tag` in quick
    /// succession (key repeat while nudging) to the same selected shapes share one
    /// undo step.
    /// The undo step of a move or reshape: its redo steps are kept aside, for a cancel.
    pub(super) fn push_drag_undo(&mut self) {
        let future = std::mem::take(&mut self.future);
        self.push_undo();
        self.drag_future = Some(future);
    }

    pub(super) fn push_undo_coalesced(&mut self, tag: &'static str) {
        let now = std::time::Instant::now();
        let ids: Vec<u64> = self.sel.iter().filter_map(|i| self.doc.shapes.get(*i)).map(|s| s.id).collect();
        if let Some((t, at, same)) = &self.undo_tag
            && *t == tag
            && *same == ids
            && now.duration_since(*at).as_millis() < 900
        {
            self.undo_tag = Some((tag, now, ids));
            return;
        }
        self.push_undo();
        self.undo_tag = Some((tag, now, ids));
    }

    pub(super) fn rerender(&mut self, cx: &mut Context<Self>) {
        self.render_generation += 1;
        let generation = self.render_generation;
        let doc = self.doc.clone();
        let scale = self.render_scale();
        let task = cx.background_spawn(async move {
            let img = doc.render_scaled(scale);
            let size = img.dimensions();
            (crate::images::into_render(img), size)
        });
        cx.spawn(async move |this, cx| {
            let (img, size) = task.await;
            let _ = this.update(cx, |e, cx| {
                if e.render_generation == generation {
                    e.shown_at = None;
                    if let Some(old) = e.rendered.replace(img) {
                        e.stale.push(old);
                    }
                    e.rendered_size = size;
                    // A finished drag's preview is no longer needed.
                    if e.live.as_ref().is_some_and(|l| l.ended) {
                        e.end_live_now();
                    }
                    cx.notify();
                } else {
                    e.stale.push(img);
                }
            });
        })
        .detach();
    }

    pub(super) fn new_shape(&mut self, kind: ShapeKind, at: IPoint) -> Shape {
        let id = self.next_id;
        self.next_id += 1;
        let mut style = self.prefs.styles[Group::of_shape(&kind).index()].clone();
        if matches!(kind, ShapeKind::Image { .. }) {
            style.image_filter = self.prefs.image_filter;
        }
        // The Smart Eraser keeps the colour under its starting point when moved or reshaped.
        if matches!(kind, ShapeKind::SmartEraser) && at.x >= 0.0 && at.y >= 0.0 {
            style.picked_color = Some(captare_image::tools::pixel_at(&self.doc.base, at.x as u32, at.y as u32));
        }
        let mut s = Shape::new(kind, at, at, style);
        s.id = id;
        s
    }

    /// Push a finished new shape, select it and (optionally) switch to Select.
    pub(super) fn add_shape(&mut self, s: Shape, cx: &mut Context<Self>) {
        self.push_undo();
        let b = s.bounds();
        did!("editor: added {} at {},{}, {}×{}", s.kind.name(), b.x, b.y, b.w, b.h);
        self.doc.shapes.push(s);
        self.sel = vec![self.doc.shapes.len() - 1];
        self.renumber();
        if self.prefs.select_after_draw {
            self.tool = Tool::Select;
        }
        self.grow_canvas();
        self.commit(cx);
    }

    /// Make the canvas larger when the selected shapes go past its edge. Part of the undo
    /// step of what was done to them.
    pub(super) fn grow_canvas(&mut self) {
        if !self.prefs.grow_canvas || self.doc.canvas_padding > 0 {
            return;
        }
        let region = self.doc.region();
        // Effects and erasers change what is there: there is nothing past the edge.
        let grows = |s: &&Shape| !matches!(s.kind, ShapeKind::Blur | ShapeKind::Pixelate | ShapeKind::Highlight | ShapeKind::Magnify | ShapeKind::Spotlight | ShapeKind::SmartEraser);
        let boxes = self.sel.iter().filter_map(|i| self.doc.shapes.get(*i)).filter(grows).map(|s| s.bounds());
        let [left, top, right, bottom] = boxes.fold([0; 4], |m, b| {
            let n = room_needed(region, b);
            std::array::from_fn(|i| m[i].max(n[i]))
        });
        let fits = |a: i32, b: i32, c: i32| a as i64 + b as i64 + c as i64 <= captare_image::MAX_DIMENSION as i64;
        if [left, top, right, bottom] == [0; 4] || !fits(region.w, left, right) || !fits(region.h, top, bottom) {
            return;
        }
        let part;
        let whole = (region.w as u32, region.h as u32) == self.doc.base.dimensions();
        let base = if whole {
            &*self.doc.base
        } else {
            part = captare_image::ops::crop(&self.doc.base, region);
            &part
        };
        let out = captare_image::ops::resize_canvas_margins(base, top, right, bottom, left, CRgba::TRANSPARENT);
        self.doc.rebase(out, (1.0, 1.0), (left - region.x) as f32, (top - region.y) as f32);
        // What is on the screen stays where it is.
        if !self.fit {
            let zoom = if self.last_zoom > 0.0 { self.last_zoom } else { 1.0 };
            self.pan.0 += (right - left) as f32 / 2.0 * zoom;
            self.pan.1 += (bottom - top) as f32 / 2.0 * zoom;
        }
        self.shown_at = Some([left as f32, top as f32, region.w as f32, region.h as f32]);
        self.end_live_now();
    }

    /// Cut the image to the box drawn with the Crop tool.
    pub(super) fn apply_crop(&mut self, cx: &mut Context<Self>) {
        let Some((a, b)) = self.crop_box.take() else { return };
        let r = captare_core::Rect::new(a.x.round() as i32, a.y.round() as i32, (b.x - a.x).round() as i32, (b.y - a.y).round() as i32);
        if r != self.doc.region() && r.w > 0 && r.h > 0 {
            self.push_undo();
            self.doc.crop = Some(r);
            did!("editor: cropped to {}×{} at {},{}", r.w, r.h, r.x, r.y);
            self.tool = Tool::Select;
            self.commit(cx);
        }
        cx.notify();
    }

    pub(super) fn insert_sticker(&mut self, at: IPoint, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let picked = cx
                .background_spawn(async {
                    let files = crate::ui::dialogs::open_file_dialog(tr("Insert Image"), false, false, crate::ui::dialogs::INSERT_IMAGE_FILTER)?;
                    let Some(p) = files.into_iter().next() else {
                        return Ok(None);
                    };
                    anyhow::Ok(Some(Insert::new(&captare_image::encode::open(&p)?)?))
                })
                .await;
            let _ = this.update(cx, |e, cx| match picked {
                Ok(Some(img)) => e.insert_image(img, Some(at), false, cx),
                Ok(None) => {}
                Err(err) => crate::pipeline::error(tr("Cannot insert image"), &err, cx),
            });
        })
        .detach();
    }

    pub(super) fn undo_(&mut self, cx: &mut Context<Self>) {
        // A crop not applied yet is what goes first.
        if self.crop_box.take().is_some() {
            return cx.notify();
        }
        // Cancel any stuck drag before popping history, so a late end_drag can't double-pop.
        if self.drag.is_some() {
            self.cancel_drag();
        }
        // Text being typed holds its shape's position in the list, which may change here.
        self.finish_text(cx);
        if let Some(prev) = self.history.pop() {
            self.future.push(std::mem::replace(&mut self.doc, prev));
            did!("editor: undo, {} shape(s) now", self.doc.shapes.len());
            self.sel.clear();
            self.undo_tag = None;
            self.restore_step_start();
            self.commit(cx);
        }
    }

    pub(super) fn redo(&mut self, cx: &mut Context<Self>) {
        self.crop_box = None;
        if self.drag.is_some() {
            self.cancel_drag();
        }
        self.finish_text(cx);
        if let Some(next) = self.future.pop() {
            self.history.push(std::mem::replace(&mut self.doc, next));
            did!("editor: redo, {} shape(s) now", self.doc.shapes.len());
            self.sel.clear();
            self.undo_tag = None;
            self.restore_step_start();
            self.commit(cx);
        }
    }

    /// After undo or redo: "Start At" goes back to what the restored steps were
    /// numbered from (steps are always renumbered from it, so the first one shows it).
    fn restore_step_start(&mut self) {
        if let Some(n) = first_step_number(&self.doc) {
            self.prefs.step_start = n;
        }
    }

    pub(super) fn set_color(&mut self, col: CRgba, cx: &mut Context<Self>) {
        let target = self.color_target;
        self.prefs.push_recent(col);
        self.apply(
            move |s| match target {
                ColorTarget::Main => s.stroke = col,
                ColorTarget::Fill => s.fill = col,
                ColorTarget::Outline => s.outline_color = Some(col),
            },
            cx,
        );
    }

    pub(super) fn set_opacity(&mut self, a: f32, cx: &mut Context<Self>) {
        let target = self.color_target;
        let alpha = (a.clamp(0.05, 1.0) * 255.0).round() as u8;
        self.apply(
            move |s| {
                let c = match target {
                    ColorTarget::Main => &mut s.stroke,
                    ColorTarget::Fill => &mut s.fill,
                    ColorTarget::Outline => {
                        if let Some(o) = s.outline_color.as_mut() {
                            o.0[3] = alpha;
                        }
                        return;
                    }
                };
                if c.0[3] > 0 {
                    c.0[3] = alpha;
                }
            },
            cx,
        );
    }

    /// Change a style property for future shapes of the current group and for every
    /// selected shape.
    pub(super) fn apply(&mut self, f: impl Fn(&mut Style), cx: &mut Context<Self>) {
        self.apply_grouped(|_, s| f(s), cx)
    }

    /// The same, for changes that depend on the kind of each shape.
    pub(super) fn apply_grouped(&mut self, f: impl Fn(Group, &mut Style), cx: &mut Context<Self>) {
        let g = self.group();
        f(g, &mut self.prefs.styles[g.index()]);
        if !self.sel.is_empty() {
            self.push_undo_coalesced("style");
            for &i in &self.sel {
                if let Some(s) = self.doc.shapes.get_mut(i) {
                    f(Group::of_shape(&s.kind), &mut s.style);
                }
            }
            self.commit(cx);
        }
        cx.notify();
    }

    /// Sticker size: a sticker fills its box, so the selected ones grow or shrink with
    /// their size setting, around their centers.
    pub(super) fn resize_stickers(&mut self, step: f32, cx: &mut Context<Self>) {
        let sized = |v: f32| (v + step).clamp(6.0, 400.0);
        let g = self.group().index();
        self.prefs.styles[g].font_size = sized(self.prefs.styles[g].font_size);
        if !self.sel.is_empty() {
            self.push_undo_coalesced("style");
            for &i in &self.sel {
                if let Some(s) = self.doc.shapes.get_mut(i) {
                    let old = s.style.font_size;
                    s.style.font_size = sized(old);
                    if matches!(s.kind, ShapeKind::Emoji { .. }) {
                        scale_box(s, s.style.font_size / old.max(1.0));
                    }
                }
            }
            self.commit(cx);
        }
        cx.notify();
    }

    /// Change the kind-specific part of selected shapes (arrow heads, text flags…).
    pub(super) fn apply_kind(&mut self, f: impl Fn(&mut Shape), cx: &mut Context<Self>) {
        if self.sel.is_empty() {
            return;
        }
        self.push_undo_coalesced("kind");
        for &i in &self.sel {
            if let Some(s) = self.doc.shapes.get_mut(i) {
                f(s);
            }
        }
        self.commit(cx);
    }

    pub(super) fn set_arrow_head(&mut self, head: ArrowHead, cx: &mut Context<Self>) {
        self.prefs.arrow_head = head;
        self.apply_kind(
            move |s| {
                if let ShapeKind::Arrow { head: h, .. } = &mut s.kind {
                    *h = head;
                }
            },
            cx,
        );
        cx.notify();
    }

    pub(super) fn set_arrow_style(&mut self, style: ArrowStyle, cx: &mut Context<Self>) {
        self.apply(move |s| s.arrow_style = style, cx);
    }

    /// Straighten / bend the selected lines (the center handle bends them freely).
    pub(super) fn set_curved(&mut self, curved: bool, cx: &mut Context<Self>) {
        self.apply_kind(
            move |s| {
                if let ShapeKind::Arrow { curved: c, .. } = &mut s.kind {
                    *c = false;
                }
                s.bend = curved.then_some(IPoint::new(0.5, 0.15));
            },
            cx,
        );
    }

    pub(super) fn set_text_flags(&mut self, background: Option<bool>, outline: Option<bool>, cx: &mut Context<Self>) {
        self.apply_kind(
            move |s| {
                if let ShapeKind::Text { background: bg, outline: ol, .. } = &mut s.kind {
                    if let Some(v) = background {
                        *bg = v;
                    }
                    if let Some(v) = outline {
                        *ol = v;
                    }
                }
                if background == Some(true) && s.style.fill.0[3] == 0 {
                    s.style.fill = CRgba([0xef, 0x44, 0x44, 255]);
                }
            },
            cx,
        );
    }

    /// Insert an image as a movable, resizable shape centred on `at` (top-left at `at`
    /// when `corner`).
    pub(super) fn insert_image(&mut self, img: Insert, at: Option<IPoint>, corner: bool, cx: &mut Context<Self>) {
        self.finish_text(cx);
        let Insert { png, w, h } = img;
        let (w, h) = (w as f32, h as f32);
        // Sized for, and by default centred on, the visible (cropped) part.
        let region = self.doc.region();
        let (bw, bh) = (region.w as f32, region.h as f32);
        let scale = (bw * 0.6 / w).min(bh * 0.6 / h).min(1.0);
        let (sw, sh) = (w * scale, h * scale);
        let at = at.unwrap_or(IPoint { x: region.x as f32 + bw / 2.0, y: region.y as f32 + bh / 2.0 });
        let origin = if corner { at } else { IPoint { x: at.x - sw / 2.0, y: at.y - sh / 2.0 } };
        let mut s = self.new_shape(ShapeKind::Image { png: Arc::new(png) }, origin);
        s.end = IPoint { x: origin.x + sw, y: origin.y + sh };
        self.tool = Tool::Select;
        self.add_shape(s, cx);
    }

    /// The centre of the visible (cropped) part of the image, in base coordinates.
    pub(super) fn visible_centre(&self) -> IPoint {
        let r = self.doc.region();
        IPoint::new(r.x as f32 + r.w as f32 / 2.0, r.y as f32 + r.h as f32 / 2.0)
    }

    pub(super) fn insert_from_screen(&mut self, at: IPoint, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let (shots, windows) = match crate::pipeline::grab(cx, true).await {
                Ok(v) => v,
                Err(e) => return cx.update(|cx| crate::pipeline::error(tr("Capture failed"), &e, cx)),
            };
            let Some(res) = crate::pipeline::run_overlay(crate::ui::overlay::OverlayMode::Select, shots, windows, cx).await else {
                return;
            };
            let region = res.region;
            let shots = res.shots.clone();
            let img = cx.background_spawn(async move { Insert::new(&captare_capture::stitch(&shots, region)) }).await;
            let _ = this.update(cx, |e, cx| match img {
                Ok(img) => e.insert_image(img, Some(at), false, cx),
                Err(err) => crate::pipeline::error(tr("Cannot insert image"), &err, cx),
            });
        })
        .detach();
    }

    /// Paste shapes, an image (as a shape) or text (as a text shape) from the clipboard.
    pub(super) fn paste(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let content = cx.background_spawn(async { captare_capture::clipboard::get() }).await;
            use captare_capture::clipboard::ClipboardContent as C;
            let image = match content {
                Ok(C::Image { data, .. }) => Some(cx.background_spawn(async move { Insert::new(&captare_image::encode::decode(&data)?) }).await),
                Ok(C::Files(f)) if !f.is_empty() => {
                    let p = f[0].clone();
                    Some(cx.background_spawn(async move { Insert::new(&captare_image::encode::open(&p)?) }).await)
                }
                Ok(C::Text(t)) if !t.trim().is_empty() => {
                    let _ = this.update(cx, |e, cx| {
                        if !e.paste_shapes_text(&t, cx) {
                            e.insert_text(t.clone(), cx);
                        }
                    });
                    None
                }
                Err(err) => {
                    log::debug!("paste: the clipboard can't be read, using the editor's own copy: {err:#}");
                    let _ = this.update(cx, |e, cx| e.paste_shapes_local(cx));
                    None
                }
                _ => None,
            };
            let _ = this.update(cx, |e, cx| match image {
                Some(Ok(img)) => e.insert_image(img, None, false, cx),
                Some(Err(err)) => crate::pipeline::error(tr("Cannot insert image"), &err, cx),
                None => {}
            });
        })
        .detach();
    }

    fn insert_text(&mut self, t: String, cx: &mut Context<Self>) {
        self.finish_text(cx);
        // In the visible (cropped) part.
        let region = self.doc.region();
        let at = IPoint { x: region.x as f32 + region.w as f32 / 3.0, y: region.y as f32 + region.h as f32 / 3.0 };
        let bg = self.tool == Tool::TextBackground;
        let s = self.new_shape(ShapeKind::Text { text: t, background: bg, outline: !bg }, at);
        self.add_shape(s, cx);
    }

    /// Remove a horizontal or vertical strip and join the remaining parts (ShareX "Cut
    /// out", with its edge effects).
    pub(super) fn cut_out(&mut self, start: IPoint, end: IPoint, cx: &mut Context<Self>) {
        let dx = (end.x - start.x).abs();
        let dy = (end.y - start.y).abs();
        if dx < 2.0 && dy < 2.0 {
            return;
        }
        let columns = dx >= dy;
        did!("editor: cutting out {:.0} {}", if columns { dx } else { dy }, if columns { "columns" } else { "rows" });
        let (ox, oy) = self.view_origin();
        let (a, b) = if columns {
            ((start.x.min(end.x) - ox).max(0.0) as u32, (start.x.max(end.x) - ox).max(0.0) as u32)
        } else {
            ((start.y.min(end.y) - oy).max(0.0) as u32, (start.y.max(end.y) - oy).max(0.0) as u32)
        };
        let doc = self.doc.clone();
        let (effect, size, bg) = (self.prefs.cut_effect, self.prefs.cut_size, self.prefs.cut_background);
        self.run_base_op(
            move || {
                let flat = doc.render();
                let out = captare_image::ops::cut_out_with(&flat, columns, a, b, effect, size, bg);
                (out.dimensions() != flat.dimensions()).then_some(out)
            },
            |e, out, cx| e.replace_base(out, cx),
            cx,
        );
    }

    pub(super) fn op_busy(&self) -> bool {
        self.op_busy.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn take_op_guard(&self, cx: &mut Context<Self>) -> Option<OpGuard> {
        if self.op_busy.swap(true, std::sync::atomic::Ordering::SeqCst) {
            crate::pipeline::notify_text(tr("Please wait"), tr("Another image operation is still running."), cx);
            return None;
        }
        Some(OpGuard(self.op_busy.clone()))
    }

    /// Run a whole-image operation in the background (big images stall the UI otherwise)
    /// and hand its result, if any, to `apply` unless the image changed meanwhile.
    fn run_base_op<T: Send + 'static>(&mut self, work: impl FnOnce() -> Option<T> + Send + 'static, apply: impl FnOnce(&mut Editor, T, &mut Context<Editor>) + 'static, cx: &mut Context<Self>) {
        // One whole-image operation at a time: a second one started meanwhile would
        // work from the same old image and replace the first one's result.
        let Some(guard) = self.take_op_guard(cx) else { return };
        let revision = self.revision;
        cx.spawn(async move |this, cx| {
            let out = cx
                .background_spawn(async move {
                    let _guard = guard;
                    work()
                })
                .await;
            let _ = this.update(cx, |e, cx| {
                if e.base_op_done(revision, cx)
                    && let Some(out) = out
                {
                    apply(e, out, cx);
                }
            });
        })
        .detach();
    }

    /// A background whole-image operation started at `revision` finished: whether its
    /// result may replace the image. Not when the image was edited (or undo used) since,
    /// nor in the middle of a drag or text edit, which hold on to the shapes as they are:
    /// that work is kept rather than replaced with a result made from the older image.
    pub(super) fn base_op_done(&mut self, revision: u64, cx: &mut Context<Self>) -> bool {
        self.op_busy.store(false, std::sync::atomic::Ordering::SeqCst);
        log::debug!("editor: the image operation is done");
        if self.revision == revision && !self.editing_now() {
            return true;
        }
        log::info!("image operation not applied: the image was edited while it ran");
        crate::pipeline::notify_text(tr("Image operation not applied"), tr("The image was edited while it ran. Run it again."), cx);
        false
    }

    /// A drag that changes the document, or a text edit, is under way.
    pub(super) fn editing_now(&self) -> bool {
        self.text_edit.is_some() || self.drag.as_ref().is_some_and(drag_edits)
    }

    pub(super) fn replace_base(&mut self, img: RgbaImage, cx: &mut Context<Self>) {
        self.push_undo();
        self.doc = Document::new(img);
        self.sel.clear();
        self.fit = true;
        self.pan = (0.0, 0.0);
        self.commit(cx);
    }

    /// Image size: scale the image *and* the annotations (they stay editable).
    pub(super) fn resize_image(&mut self, w: u32, h: u32, cx: &mut Context<Self>) {
        did!("editor: resizing the image to {w}×{h}");
        let region = self.doc.region();
        if w == 0 || h == 0 || region.w <= 0 || region.h <= 0 || (w as i32 == region.w && h as i32 == region.h) {
            return;
        }
        let base = self.doc.base.clone();
        let filter = match self.prefs.image_filter {
            ImageFilter::Nearest => captare_image::ops::ResizeFilter::Nearest,
            ImageFilter::Bilinear => captare_image::ops::ResizeFilter::Bilinear,
            ImageFilter::Bicubic => captare_image::ops::ResizeFilter::Bicubic,
        };
        self.run_base_op(
            move || {
                let cropped = captare_image::ops::crop(&base, region);
                Some(captare_image::ops::resize_image(&cropped, w, h, false, captare_image::ops::AspectAnchor::Width, filter))
            },
            move |e, out, cx| {
                e.push_undo();
                // From the size it really got: very large ones are limited.
                let k = (out.width() as f32 / region.w as f32, out.height() as f32 / region.h as f32);
                // Shapes are relative to the full base; the new one starts at the crop.
                e.doc.rebase(out, k, -region.x as f32 * k.0, -region.y as f32 * k.1);
                e.sel.clear();
                e.fit = true;
                e.commit(cx);
            },
            cx,
        );
    }

    /// Canvas size: add (or, negative, remove) margins around the image; annotations
    /// move with the image.
    pub(super) fn resize_canvas(&mut self, top: i32, right: i32, bottom: i32, left: i32, color: CRgba, cx: &mut Context<Self>) {
        did!("editor: canvas size, top {top}, right {right}, bottom {bottom}, left {left}");
        if top == 0 && right == 0 && bottom == 0 && left == 0 {
            return;
        }
        let region = self.doc.region();
        let base = self.doc.base.clone();
        self.run_base_op(
            move || {
                let cropped = captare_image::ops::crop(&base, region);
                let out = captare_image::ops::resize_canvas_margins(&cropped, top, right, bottom, left, color);
                (out.width() > 0 && out.height() > 0).then_some(out)
            },
            move |e, out, cx| {
                e.push_undo();
                e.doc.rebase(out, (1.0, 1.0), left as f32 - region.x as f32, top as f32 - region.y as f32);
                e.sel.clear();
                e.fit = true;
                e.commit(cx);
            },
            cx,
        );
    }

    pub(super) fn apply_image_op(&mut self, op: ImageOp, cx: &mut Context<Self>) {
        did!("editor: image operation {op:?}");
        use captare_core::effects::{ImageEffect as E, Rgba as R};
        self.finish_text(cx);
        if op == ImageOp::EffectsWindow {
            let doc = self.doc.clone();
            let revision = self.revision;
            cx.spawn(async move |this, cx| {
                // Flattened in the background (big images stall the UI otherwise).
                let flat = cx.background_spawn(async move { doc.render() }).await;
                let apply: crate::ui::effects::ApplyFn = std::rc::Rc::new(move |img, cx: &mut App| {
                    let _ = this.update(cx, |e, cx| {
                        // Drawn on (or undone) while the window was open: keep that work.
                        if e.revision != revision || e.editing_now() {
                            log::info!("image operation not applied: the image was edited while it ran");
                            crate::pipeline::notify_text(tr("Image operation not applied"), tr("The image was edited while it ran. Run it again."), cx);
                            return;
                        }
                        e.replace_base(img, cx);
                    });
                });
                cx.update(|cx| crate::ui::effects::open_on_image(flat, tr("image in the editor").to_string(), apply, cx));
            })
            .detach();
            return;
        }
        if op == ImageOp::ClearCrop {
            if self.doc.crop.is_some() {
                self.push_undo();
                self.doc.crop = None;
                self.commit(cx);
            }
            return;
        }
        // One whole-image operation at a time: a second one started meanwhile would
        // work from the same old image and replace the first one's result.
        let Some(op_guard) = self.take_op_guard(cx) else { return };
        let revision = self.revision;
        // Rotations, flips and color effects change the image under the shapes, which
        // stay editable; the framing effects reshape the canvas and flatten them.
        let kept = match op {
            ImageOp::RotateLeft => Some(Kept::Turn(Turn::Ccw)),
            ImageOp::RotateRight => Some(Kept::Turn(Turn::Cw)),
            ImageOp::Rotate180 => Some(Kept::Turn(Turn::Half)),
            ImageOp::FlipH => Some(Kept::Turn(Turn::FlipH)),
            ImageOp::FlipV => Some(Kept::Turn(Turn::FlipV)),
            ImageOp::Grayscale => Some(Kept::Effect(E::Grayscale)),
            ImageOp::Invert => Some(Kept::Effect(E::Invert)),
            ImageOp::Sharpen => Some(Kept::Effect(E::Sharpen)),
            ImageOp::InnerShadow => Some(Kept::Effect(E::InnerShadow { size: 24, color: captare_core::effects::Rgba([0, 0, 0, 140]) })),
            _ => None,
        };
        if let Some(kept) = kept {
            let base = self.doc.base.clone();
            let region = self.doc.region();
            cx.spawn(async move |this, cx| {
                let k2 = kept.clone();
                let out = cx
                    .background_spawn(async move {
                        match k2 {
                            Kept::Turn(t) => t.image(&base),
                            Kept::Effect(e) => effect_on(&base, region, &e),
                        }
                    })
                    .await;
                let _ = this.update(cx, |e, cx| {
                    if !e.base_op_done(revision, cx) {
                        return;
                    }
                    e.push_undo();
                    match kept {
                        Kept::Turn(t) => {
                            e.doc.turn(t, out);
                            e.fit = true;
                            e.pan = (0.0, 0.0);
                        }
                        Kept::Effect(_) => e.doc.set_base(out),
                    }
                    e.commit(cx);
                });
            })
            .detach();
            return;
        }
        // Flatten in the background too (big images stall the UI otherwise).
        let doc = self.doc.clone();
        let presets = AppState::config(cx).effect_presets.clone();
        let stroke = self.prefs.styles[Group::Shapes.index()].stroke;
        cx.spawn(async move |this, cx| {
            let out = cx
                .background_spawn(async move {
                    let _guard = op_guard;
                    use captare_image::ops;
                    let flat = doc.render();
                    let fx = captare_image::effects::apply_one;
                    match op {
                        ImageOp::RotateLeft => ops::rotate_90_ccw(&flat),
                        ImageOp::RotateRight => ops::rotate_90_cw(&flat),
                        ImageOp::Rotate180 => ops::rotate_180(&flat),
                        ImageOp::FlipH => ops::flip_horizontal(&flat),
                        ImageOp::FlipV => ops::flip_vertical(&flat),
                        ImageOp::AutoCrop => ops::auto_crop(&flat, 8),
                        ImageOp::Border => fx(flat, &E::Border { width: 4, color: stroke }),
                        ImageOp::RoundedCorners => fx(flat, &E::RoundedCorners { radius: 16 }),
                        ImageOp::Frame(style) => fx(flat, &E::WindowFrame { style, dark: false, title: String::new(), corner_radius: 0, shadow_size: 0, padding: 0 }),
                        ImageOp::Shadow => fx(flat, &E::Shadow { radius: 18.0, offset_x: 0, offset_y: 8, color: R([0, 0, 0, 120]) }),
                        ImageOp::Showcase => match presets.iter().find(|p| p.name == "Showcase") {
                            Some(p) => captare_image::effects::apply(flat, &p.active()),
                            None => captare_image::effects::apply(
                                flat,
                                &[
                                    E::RoundedCorners { radius: 10 },
                                    E::Shadow { radius: 24.0, offset_x: 0, offset_y: 12, color: R([0, 0, 0, 110]) },
                                    E::BackgroundGradient { from: R([0x63, 0x66, 0xf1, 255]), to: R([0xec, 0x48, 0x99, 255]), angle: 135.0, padding: 64, radius: 0 },
                                ],
                            ),
                        },
                        ImageOp::Preset(i) => match presets.get(i) {
                            Some(p) => captare_image::effects::apply(flat, &p.active()),
                            None => flat,
                        },
                        ImageOp::Grayscale => fx(flat, &E::Grayscale),
                        ImageOp::Invert => fx(flat, &E::Invert),
                        ImageOp::Sharpen => fx(flat, &E::Sharpen),
                        ImageOp::InnerShadow => fx(flat, &E::InnerShadow { size: 24, color: R([0, 0, 0, 140]) }),
                        ImageOp::Flatten => flat,
                        ImageOp::BgShowcase { pad, radius, shadow, from, to } => captare_image::effects::apply(
                            flat,
                            &[
                                E::RoundedCorners { radius },
                                E::Shadow { radius: shadow, offset_x: 0, offset_y: (shadow * 0.4).round() as i32, color: R([0, 0, 0, 110]) },
                                E::BackgroundGradient { from, to, angle: 135.0, padding: pad, radius: 0 },
                            ],
                        ),
                        ImageOp::ClearCrop | ImageOp::EffectsWindow => flat,
                    }
                })
                .await;
            let _ = this.update(cx, |e, cx| {
                if e.base_op_done(revision, cx) {
                    e.replace_base(out, cx);
                }
            });
        })
        .detach();
    }
}

/// Clears `op_busy` when dropped, so a cancelled or panicking image operation never locks the editor.
struct OpGuard(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl Drop for OpGuard {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

/// A picture ready to insert as a shape: its PNG, made off the UI thread, and its size.
pub(super) struct Insert {
    png: Vec<u8>,
    w: u32,
    h: u32,
}

impl Insert {
    pub(super) fn new(img: &RgbaImage) -> anyhow::Result<Insert> {
        Ok(Insert { png: captare_image::encode::encode_png(img)?, w: img.width(), h: img.height() })
    }
}

/// Whether a drag changes the document (and holds shape indices or an undo step taken for
/// it). Panning and the selection box don't.
/// How much larger (left, top, right, bottom) `region` must be to hold `b` with a small margin.
fn room_needed(region: captare_core::Rect, b: captare_core::Rect) -> [i32; 4] {
    const MARGIN: i32 = 16;
    // The bounds are a little larger than what is drawn.
    let need = |over: i32| if over > 2 { over + MARGIN } else { 0 };
    [need(region.x - b.x), need(region.y - b.y), need(b.right() - region.right()), need(b.bottom() - region.bottom())]
}

fn drag_edits(d: &Drag) -> bool {
    !matches!(d, Drag::Pan { .. } | Drag::Marquee { .. })
}

/// A whole-image operation that keeps the shapes editable.
#[derive(Clone)]
enum Kept {
    Turn(Turn),
    Effect(captare_core::effects::ImageEffect),
}

/// The base with an effect on it. An inner shadow follows the edges of the picture, which
/// are those of the crop (`region`); the other effects treat every pixel alike.
fn effect_on(base: &RgbaImage, region: captare_core::Rect, e: &captare_core::effects::ImageEffect) -> RgbaImage {
    let whole = (region.w as u32, region.h as u32) == base.dimensions();
    if whole || !matches!(e, captare_core::effects::ImageEffect::InnerShadow { .. }) {
        return captare_image::effects::apply_one(base.clone(), e);
    }
    let part = captare_image::effects::apply_one(captare_image::ops::crop(base, region), e);
    let mut out = base.clone();
    image::imageops::replace(&mut out, &part, region.x as i64, region.y as i64);
    out
}

/// Scale a shape's box by `k` around its center.
fn scale_box(s: &mut Shape, k: f32) {
    let c = IPoint::new((s.start.x + s.end.x) / 2.0, (s.start.y + s.end.y) / 2.0);
    let at = |p: IPoint| IPoint::new(c.x + (p.x - c.x) * k, c.y + (p.y - c.y) * k);
    (s.start, s.end) = (at(s.start), at(s.end));
}

/// The number of the first step marker in drawing order, if there is one.
fn first_step_number(doc: &Document) -> Option<u32> {
    doc.shapes.iter().find_map(|s| if let ShapeKind::Step { number } = s.kind { Some(number) } else { None })
}

/// How much image memory the undo history may hold (ShareX's editor keeps a similar
/// limit): about four 4K screenshots' worth of whole-image changes beyond the current one.
const UNDO_MEMORY_LIMIT: usize = 512 * 1024 * 1024;

/// Bytes of the distinct base images held by `history`, not counting `doc`'s own image.
fn undo_bytes(doc: &Document, history: &[Document]) -> usize {
    let mut seen: Vec<*const RgbaImage> = vec![Arc::as_ptr(&doc.base)];
    let mut total = 0usize;
    for d in history {
        let p = Arc::as_ptr(&d.base);
        if !seen.contains(&p) {
            seen.push(p);
            total += d.base.as_raw().len();
        }
    }
    total
}

#[cfg(test)]
mod edit_tests {
    use super::*;

    #[test]
    fn only_panning_and_selecting_let_an_image_operation_land() {
        let p = IPoint::new(1.0, 1.0);
        assert!(!drag_edits(&Drag::Pan { last: point(px(0.0), px(0.0)) }));
        assert!(!drag_edits(&Drag::Marquee { start: p, end: p, additive: false }));
        assert!(drag_edits(&Drag::Move { last: p, moved: false }));
        assert!(drag_edits(&Drag::Crop { start: p, end: p }));
        assert!(drag_edits(&Drag::CutOut { start: p, end: p }));
    }

    #[test]
    fn inner_shadow_follows_the_crop() {
        let white = RgbaImage::from_pixel(100, 100, image::Rgba([255, 255, 255, 255]));
        let e = captare_core::effects::ImageEffect::InnerShadow { size: 10, color: captare_core::effects::Rgba([0, 0, 0, 200]) };
        let out = effect_on(&white, captare_core::Rect::new(30, 30, 40, 40), &e);
        assert_eq!(out.dimensions(), (100, 100));
        assert!(out.get_pixel(30, 50)[0] < 240, "dark at the crop's edge");
        assert_eq!(out.get_pixel(0, 50)[0], 255, "untouched outside it");
        let out = effect_on(&white, captare_core::Rect::new(0, 0, 100, 100), &e);
        assert!(out.get_pixel(0, 50)[0] < 240);
    }

    #[test]
    fn start_at_follows_the_first_step() {
        let mut doc = Document::new(RgbaImage::new(10, 10));
        assert_eq!(first_step_number(&doc), None);
        doc.shapes.push(Shape::new(ShapeKind::Rectangle, IPoint::new(0.0, 0.0), IPoint::new(5.0, 5.0), Style::default()));
        for _ in 0..2 {
            doc.shapes.push(Shape::new(ShapeKind::Step { number: 0 }, IPoint::new(1.0, 1.0), IPoint::new(1.0, 1.0), Style::default()));
        }
        doc.renumber_steps(7);
        assert_eq!(first_step_number(&doc), Some(7));
    }

    #[test]
    fn stickers_resize_around_their_center() {
        let mut s = Shape::new(ShapeKind::Emoji { emoji: "x".into() }, IPoint::new(10.0, 10.0), IPoint::new(30.0, 30.0), Style::default());
        scale_box(&mut s, 2.0);
        assert_eq!((s.start, s.end), (IPoint::new(0.0, 0.0), IPoint::new(40.0, 40.0)));
    }
}

#[cfg(test)]
mod undo_memory_tests {
    use super::*;

    #[test]
    fn the_canvas_grows_only_where_something_sticks_out() {
        let r = |x, y, w, h| captare_core::Rect::new(x, y, w, h);
        let region = r(10, 10, 100, 50);
        assert_eq!(room_needed(region, r(20, 20, 50, 20)), [0; 4]);
        assert_eq!(room_needed(region, r(9, 9, 102, 52)), [0; 4], "a hair over is only the edge's own softness");
        assert_eq!(room_needed(region, r(-20, 20, 200, 10)), [46, 0, 86, 0]);
        assert_eq!(room_needed(region, r(50, 0, 10, 100)), [0, 26, 0, 56]);
    }

    #[test]
    fn shared_images_count_once_and_the_current_one_not_at_all() {
        let doc = Document::new(RgbaImage::new(100, 100));
        let same = doc.clone();
        let other = Document::new(RgbaImage::new(10, 10));
        assert_eq!(undo_bytes(&doc, &[same.clone(), same]), 0);
        assert_eq!(undo_bytes(&doc, &[other.clone(), other, doc.clone()]), 400);
    }
}
