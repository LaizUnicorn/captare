//! In-capture annotation: tool selection, shape creation and editing, text entry,
//! undo/redo and the background compositing of committed shapes.

use super::*;

/// Space around typed text (`balloon`: inside a speech balloon) at font size `font`. A
/// balloon's is at least the renderer's (`BALLOON_PAD`), plus a pixel for rounding: with
/// less, it wraps the last word onto a line that spills out of the balloon.
/// Number the steps 1, 2, 3... in the order they were placed (as the editor does), so
/// deleting one leaves no gap.
pub(super) fn renumber_steps(shapes: &mut [Shape]) {
    let mut n = 0;
    for s in shapes {
        if let ShapeKind::Step { number } = &mut s.kind {
            n += 1;
            *number = n;
        }
    }
}

pub(super) fn text_pad(balloon: bool, font: f32) -> f32 {
    if balloon { (font * captare_image::annotate::BALLOON_PAD + 1.0).max(16.0) } else { 4.0 }
}

/// A shape for the log: what it is, where and how big, never the text in it.
fn described(s: &Shape) -> String {
    let b = s.bounds();
    let turned = if s.rot() != 0.0 { format!(", turned {:.0}°", s.rot()) } else { String::new() };
    format!("{} at {},{}, {}×{}{turned}", s.kind.name(), b.x, b.y, b.w, b.h)
}

/// Distance of a selected shape's rotation handle from its edge (as in the editor).
const ROTATE_GAP: f32 = 26.0;

/// Where the rotation handle of `s` is, for shapes that turn: above the shape, or (`true`)
/// under it when there is no screen above, where it could not be reached.
pub(super) fn rotation_handle(s: &Shape, gap: f32, on_screen: impl Fn(IPoint) -> bool) -> Option<(IPoint, bool)> {
    let above = s.rotate_handle(gap)?;
    let under = opposite(s, above);
    Some(if !on_screen(above) && on_screen(under) { (under, true) } else { (above, false) })
}

/// `p` on the other side of the point `s` turns around.
fn opposite(s: &Shape, p: IPoint) -> IPoint {
    let c = s.rotation_center();
    IPoint::new(2.0 * c.x - p.x, 2.0 * c.y - p.y)
}

/// The fonts (and the emoji list) are looked up while the user aims, not when they are
/// needed: with a cold disk that takes seconds.
fn warm_for(t: ATool, cx: &mut Context<Session>) {
    match t {
        ATool::Emoji => crate::ui::emoji::warm(cx),
        ATool::Text | ATool::Balloon | ATool::Step => cx.background_spawn(async { captare_image::text::warm() }).detach(),
        _ => {}
    }
}

impl Session {
    /// An annotation tool other than the region tool is active.
    pub(super) fn annotating(&self) -> bool {
        self.annotate && self.tool != ATool::Region
    }

    pub(super) fn set_tool(&mut self, t: ATool, cx: &mut Context<Self>) {
        self.finish_text(cx);
        let before = self.tool;
        self.tool = t;
        did!("overlay: tool {t:?}");
        warm_for(t, cx);
        self.emoji_at = None;
        self.hovered_window = None;
        // The shape just drawn stays selected while its tool (or Select) is active. Another
        // tool lets it go: else the toolbar shows that shape's colour, not the new tool's,
        // and picking a colour for the new tool recolours the old shape.
        if matches!(t, ATool::Region) || (t != ATool::Select && t != before) {
            self.selected_shape = None;
        }
        cx.notify();
    }

    /// The tool whose options the strip shows (the selected shape's in the Select tool).
    pub(super) fn options_tool(&self) -> ATool {
        match (self.tool, self.selected_shape.and_then(|i| self.shapes.get(i))) {
            (ATool::Select, Some(s)) => ATool::of_kind(&s.kind),
            (t, _) => t,
        }
    }

    pub(super) fn current_color(&self) -> CRgba {
        if self.options_tool() == ATool::Highlight { self.highlight_color } else { self.style.stroke }
    }

    pub(super) fn push_undo(&mut self) {
        self.history.push(self.shapes.clone());
        if self.history.len() > 200 {
            self.history.remove(0);
        }
        self.future.clear();
        self.drag_future = None;
    }

    /// The undo step of a move or reshape: its redo steps are kept aside, for a cancel.
    fn push_drag_undo(&mut self) {
        let future = std::mem::take(&mut self.future);
        self.push_undo();
        self.drag_future = Some(future);
    }

    /// A cancelled move or reshape: its undo step goes, and the redo steps come back.
    fn drop_drag_undo(&mut self) -> Option<Vec<Shape>> {
        let prev = self.history.pop();
        if let Some(f) = self.drag_future.take() {
            self.future = f;
        }
        prev
    }

    pub(super) fn undo(&mut self, cx: &mut Context<Self>) {
        if self.adrag.is_some() {
            return;
        }
        self.finish_text(cx);
        if let Some(prev) = self.history.pop() {
            self.future.push(std::mem::replace(&mut self.shapes, prev));
            did!("overlay: undo, {} shape(s) now", self.shapes.len());
            self.selected_shape = None;
            self.schedule_render(cx);
        }
    }

    pub(super) fn redo(&mut self, cx: &mut Context<Self>) {
        if self.adrag.is_some() {
            return;
        }
        self.finish_text(cx);
        if let Some(next) = self.future.pop() {
            self.history.push(std::mem::replace(&mut self.shapes, next));
            did!("overlay: redo, {} shape(s) now", self.shapes.len());
            self.selected_shape = None;
            self.schedule_render(cx);
        }
    }

    pub(super) fn delete_selected(&mut self, cx: &mut Context<Self>) {
        if self.adrag.is_some() {
            return;
        }
        if let Some(te) = &self.text_edit {
            if te.index.is_some() && te.index == self.selected_shape {
                // Deleting the text being typed: drop the edit with it.
                self.text_edit = None;
            } else {
                // Close the field first; its text may move the shapes along.
                self.finish_text(cx);
                cx.notify();
                return;
            }
        }
        if let Some(i) = self.selected_shape.take().filter(|i| *i < self.shapes.len()) {
            self.push_undo();
            let gone = self.shapes.remove(i);
            did!("overlay: deleted {}", gone.kind.name());
            renumber_steps(&mut self.shapes);
            self.schedule_render(cx);
        }
    }

    pub(super) fn add_shape(&mut self, mut s: Shape, cx: &mut Context<Self>) {
        self.push_undo();
        s.id = self.next_id;
        self.next_id += 1;
        did!("overlay: added {}", described(&s));
        self.shapes.push(s);
        self.selected_shape = Some(self.shapes.len() - 1);
        self.schedule_render(cx);
    }

    pub(super) fn new_shape(&self, kind: ShapeKind, at: IPoint) -> Shape {
        let mut style = self.style.clone();
        let k = self.units_at((at.x, at.y));
        style.width = WIDTHS[self.width_level] * k;
        style.font_size = FONT_SIZES[self.font_level] * k;
        style.corner_radius *= k;
        match kind {
            ShapeKind::Highlight => style.stroke = self.highlight_color,
            ShapeKind::Blur | ShapeKind::Pixelate => style.effect_strength = STRENGTHS[self.strength_level] * k,
            ShapeKind::Magnify => style.effect_strength = 2.0,
            ShapeKind::Spotlight => style.effect_strength = 60.0,
            // Picked from the whole screen now: the saved capture holds only the region, and
            // a box started outside it would otherwise take the region's edge colour.
            ShapeKind::SmartEraser => style.picked_color = self.pixel_at(at.x, at.y).map(CRgba),
            _ => {}
        }
        Shape::new(kind, at, at, style)
    }

    pub(super) fn shape_at(&self, p: IPoint) -> Option<usize> {
        let tol = 4.0 * self.units_at((p.x, p.y));
        self.shapes.iter().rposition(|s| s.hit_test(p, tol))
    }

    /// [`rotation_handle`] on these screens. It stays on its side while it is dragged.
    pub(super) fn rotation_handle_of(&self, s: &Shape) -> Option<(IPoint, bool)> {
        let c = s.rotation_center();
        let gap = ROTATE_GAP * self.units_at((c.x, c.y));
        if let Some(ADrag::Handle { handle: AHandle::Rotate, below, .. }) = &self.adrag {
            let above = s.rotate_handle(gap)?;
            return Some((if *below { opposite(s, above) } else { above }, *below));
        }
        rotation_handle(s, gap, |p| self.layout.monitor_at(p.x.floor() as i32, p.y.floor() as i32).is_some())
    }

    pub(super) fn is_text(&self, i: usize) -> bool {
        self.shapes.get(i).is_some_and(|s| matches!(s.kind, ShapeKind::Text { .. } | ShapeKind::SpeechBalloon { .. }))
    }

    pub(super) fn annotate_down(&mut self, p: (f32, f32), click_count: usize, window: &mut Window, cx: &mut Context<Self>) {
        let ip = IPoint::new(p.0, p.1);
        // Handles of the selected shape take priority in every tool.
        if let Some(i) = self.selected_shape {
            let tol = 7.0 * self.units_at(p);
            let hit = self.shapes.get(i).and_then(|s| {
                let rotate = self.rotation_handle_of(s).map(|(at, below)| (AHandle::Rotate, at, below));
                let all = rotate.into_iter().chain(s.handles().into_iter().map(|(h, at)| (h, at, false)));
                all.into_iter().find(|(_, hp, _)| (hp.x - p.0).abs() <= tol && (hp.y - p.1).abs() <= tol)
            });
            if let Some((h, hp, below)) = hit {
                let grab = (hp.x - p.0, hp.y - p.1);
                self.adrag = Some(ADrag::Handle { index: i, handle: h, from: Box::new(self.shapes[i].clone()), changed: false, below, grab });
                cx.notify();
                return;
            }
        }
        let hit = self.shape_at(ip);
        let in_selection = self.selection.is_some_and(|s| s.contains(p));
        match self.tool {
            ATool::Region => {}
            ATool::Select => {
                if click_count >= 2 {
                    if let Some(i) = hit.filter(|i| self.is_text(*i)) {
                        return self.edit_text_of(i, window, cx);
                    }
                    if in_selection && hit.is_none() {
                        return self.finish(QuickAction::Default, cx);
                    }
                }
                self.selected_shape = hit;
                if let Some(i) = hit {
                    self.adrag = Some(ADrag::Move { index: i, last: ip, moved: false });
                }
            }
            ATool::Text | ATool::Balloon => {
                if let Some(i) = hit.filter(|i| self.is_text(*i)) {
                    return self.edit_text_of(i, window, cx);
                }
                self.selected_shape = None;
                self.start_text(None, p, String::new(), self.tool == ATool::Balloon, window, cx);
            }
            ATool::Step => {
                let n = self.step_number();
                let s = self.new_shape(ShapeKind::Step { number: n }, ip);
                self.add_shape(s, cx);
            }
            ATool::Emoji => {
                did!("overlay: the emoji list opens at {:.0},{:.0}", p.0, p.1);
                self.emoji_at = Some(p);
            }
            ATool::ImageFile => self.insert_image_file(p, cx),
            ATool::ImageScreen => {
                self.selected_shape = None;
                self.adrag = Some(ADrag::Clone { start: p, end: p });
            }
            t => {
                if click_count >= 2 && in_selection {
                    return self.finish(QuickAction::Default, cx);
                }
                if let Some(kind) = t.drag_kind() {
                    let mut shape = self.new_shape(kind, ip);
                    if let ShapeKind::Freehand { points } = &mut shape.kind {
                        points.push(ip);
                    }
                    self.selected_shape = None;
                    self.adrag = Some(ADrag::Draw(shape));
                    self.request_patches(cx);
                }
            }
        }
        cx.notify();
    }

    /// Esc or a right click during a drag: drop what was being drawn, or put the moved or
    /// reshaped shape back where it was.
    pub(super) fn cancel_adrag(&mut self, cx: &mut Context<Self>) {
        match self.adrag.take() {
            Some(ADrag::Move { moved: true, .. }) => {
                // The first move took an undo step: it holds the shapes from before.
                if let Some(prev) = self.drop_drag_undo() {
                    self.shapes = prev;
                }
            }
            Some(ADrag::Handle { index, from, changed, .. }) => {
                if let Some(s) = self.shapes.get_mut(index).filter(|s| s.id == from.id) {
                    *s = *from;
                }
                if changed {
                    self.drop_drag_undo();
                }
            }
            _ => {}
        }
        self.end_live(cx);
    }

    /// Colour and levels the toolbar shows: the selected shape's own, else the tool's.
    pub(super) fn shown_style(&self) -> (CRgba, usize, usize, usize) {
        let (mut color, mut w, mut f, mut st) = (self.current_color(), self.width_level, self.font_level, self.strength_level);
        if let Some(s) = self.selected_shape.and_then(|i| self.shapes.get(i)) {
            let k = self.units_at((s.start.x, s.start.y)).max(0.01);
            let nearest = |levels: &[f32; 3], v: f32| (0..3).min_by(|a, b| (levels[*a] - v).abs().total_cmp(&(levels[*b] - v).abs())).unwrap_or(1);
            color = s.style.stroke;
            w = nearest(&WIDTHS, s.style.width / k);
            f = nearest(&FONT_SIZES, s.style.font_size / k);
            if matches!(s.kind, ShapeKind::Blur | ShapeKind::Pixelate) {
                st = nearest(&STRENGTHS, s.style.effect_strength / k);
            }
        }
        (color, w, f, st)
    }

    pub(super) fn step_number(&self) -> u32 {
        self.shapes.iter().filter_map(|s| if let ShapeKind::Step { number } = s.kind { Some(number) } else { None }).max().unwrap_or(0) + 1
    }

    pub(super) fn annotate_move(&mut self, p: (f32, f32), modifiers: gpui::Modifiers, cx: &mut Context<Self>) {
        let ip = IPoint::new(p.0, p.1);
        let shift = modifiers.shift;
        if let Some(ADrag::Move { moved: false, last, .. }) = &self.adrag
            && (last.x != ip.x || last.y != ip.y)
        {
            self.push_drag_undo();
        }
        let mut rerender = false;
        match &mut self.adrag {
            Some(ADrag::Draw(shape)) => match &mut shape.kind {
                ShapeKind::Freehand { points } => {
                    if points.last().is_none_or(|q| (q.x - ip.x).abs() + (q.y - ip.y).abs() > 1.0) {
                        points.push(ip);
                    }
                    shape.end = ip;
                }
                ShapeKind::Line | ShapeKind::Arrow { .. } if shift => {
                    let dx = ip.x - shape.start.x;
                    let dy = ip.y - shape.start.y;
                    let a = (dy.atan2(dx) / std::f32::consts::FRAC_PI_4).round() * std::f32::consts::FRAC_PI_4;
                    let l = (dx * dx + dy * dy).sqrt();
                    shape.end = IPoint::new(shape.start.x + l * a.cos(), shape.start.y + l * a.sin());
                }
                _ if shift => {
                    let d = (ip.x - shape.start.x).abs().max((ip.y - shape.start.y).abs());
                    shape.end = IPoint::new(shape.start.x + d * (ip.x - shape.start.x).signum(), shape.start.y + d * (ip.y - shape.start.y).signum());
                }
                _ => shape.end = ip,
            },
            Some(ADrag::Move { index, last, moved }) if last.x != ip.x || last.y != ip.y => {
                if let Some(s) = self.shapes.get_mut(*index) {
                    s.translate(ip.x - last.x, ip.y - last.y);
                }
                *last = ip;
                *moved = true;
                rerender = true;
            }
            Some(ADrag::Move { .. }) => {}
            Some(ADrag::Handle { index, handle, from, changed, below, grab }) => {
                let h = *handle;
                let mut moved = from.as_ref().clone();
                let to = IPoint::new(ip.x + grab.0, ip.y + grab.1);
                moved.drag_handle(h, if *below { opposite(from, to) } else { to }, shift);
                let first = !*changed && moved != **from;
                *changed |= first;
                let i = *index;
                if first {
                    self.push_drag_undo();
                }
                if let Some(s) = self.shapes.get_mut(i).filter(|s| s.id == moved.id) {
                    *s = moved;
                }
                rerender = true;
            }
            Some(ADrag::Clone { end, .. }) => *end = p,
            None => {}
        }
        // The first move takes the shape out of the composite (re-rendered only when what
        // it shows changes); after that only the patch changes.
        if rerender {
            self.schedule_render(cx);
        }
        self.request_patches(cx);
        cx.notify();
    }

    pub(super) fn annotate_up(&mut self, d: ADrag, cx: &mut Context<Self>) {
        match d {
            ADrag::Draw(shape) => {
                let tiny = (shape.end.x - shape.start.x).abs() < 3.0 && (shape.end.y - shape.start.y).abs() < 3.0;
                let path = matches!(&shape.kind, ShapeKind::Freehand { points } if points.len() > 1);
                if !tiny || path {
                    self.add_shape(shape, cx);
                }
            }
            ADrag::Move { index, moved: true, .. } | ADrag::Handle { index, changed: true, .. } => {
                if let Some(s) = self.shapes.get(index) {
                    did!("overlay: moved or reshaped {}", described(s));
                }
            }
            ADrag::Move { .. } | ADrag::Handle { .. } => {}
            ADrag::Clone { start, end } => {
                let r = self.layout.clamp(&RectF::from_points(start, end).to_rect());
                if r.w >= 3 && r.h >= 3 {
                    self.insert_from_screen(r, cx);
                }
            }
        }
        self.end_live(cx);
    }

    /// Copy an area of the frozen screenshot as a movable image shape.
    pub(super) fn insert_from_screen(&mut self, r: Rect, cx: &mut Context<Self>) {
        let shots = self.shots.clone();
        cx.spawn(async move |this, cx| {
            let png = cx.background_spawn(async move { captare_image::encode::encode_png(&captare_capture::stitch(&shots, r)) }).await;
            let _ = this.update(cx, |s, cx| match png {
                Ok(png) => {
                    let off = 24.0;
                    let mut shape = s.new_shape(ShapeKind::Image { png: Arc::new(png) }, IPoint::new(r.x as f32 + off, r.y as f32 + off));
                    shape.end = IPoint::new(r.right() as f32 + off, r.bottom() as f32 + off);
                    s.add_shape(shape, cx);
                    s.tool = ATool::Select;
                    cx.notify();
                }
                Err(e) => log::warn!("insert from screen failed: {e:#}"),
            });
        })
        .detach();
    }

    /// Pick an image file and insert it centred on `at`. The overlay surfaces are closed
    /// while the file dialog is open (they would cover it) and reopened afterwards.
    pub(super) fn insert_image_file(&mut self, at: (f32, f32), cx: &mut Context<Self>) {
        if self.suspended || self.closing {
            return;
        }
        let handles = std::mem::take(&mut self.handles);
        self.suspended = true;
        self.adrag = None;
        self.drag = None;
        let scale = self.shot_for(at.0, at.1).map(|s| s.monitor.scale_xy().0 as f32).unwrap_or(1.0);
        let mon = self.layout.monitor_at(at.0.floor() as i32, at.1.floor() as i32).map(|m| m.logical).unwrap_or_else(|| self.layout.bounds());
        // Held here: only the surfaces keep the session alive, and without it the capture
        // would end as cancelled when they close.
        let session = cx.entity();
        cx.spawn(async move |_, cx| {
            cx.update(|cx| {
                for h in handles {
                    let _ = h.update(cx, |_, window, _| window.remove_window());
                }
            });
            let picked = cx
                .background_spawn(async {
                    let files = crate::ui::dialogs::open_file_dialog(tr("Insert Image"), false, false, crate::ui::dialogs::INSERT_IMAGE_FILTER)?;
                    let Some(p) = files.into_iter().next() else {
                        return Ok(None);
                    };
                    let img = captare_image::encode::open(&p)?;
                    let png = captare_image::encode::encode_png(&img)?;
                    anyhow::Ok(Some((png, img.width(), img.height())))
                })
                .await;
            cx.update(|cx| {
                session.update(cx, |s, cx| {
                    s.suspended = false;
                    match picked {
                        Ok(Some((png, w, h))) => {
                            // Show the image at 1:1 physical pixels, at most half the monitor.
                            let (lw, lh) = (w as f32 / scale, h as f32 / scale);
                            let k = (mon.w as f32 * 0.5 / lw).min(mon.h as f32 * 0.5 / lh).min(1.0);
                            let (sw, sh) = (lw * k, lh * k);
                            let mut shape = s.new_shape(ShapeKind::Image { png: Arc::new(png) }, IPoint::new(at.0 - sw / 2.0, at.1 - sh / 2.0));
                            shape.end = IPoint::new(at.0 + sw / 2.0, at.1 + sh / 2.0);
                            s.add_shape(shape, cx);
                            s.tool = ATool::Select;
                        }
                        Ok(None) => {}
                        Err(e) => crate::pipeline::error(tr("Cannot insert image"), &e, cx),
                    }
                });
                let handles = open_surfaces(&session, cx);
                session.update(cx, |s, _| {
                    // No surface to go on with: end the capture instead of waiting forever.
                    if handles.is_empty() {
                        s.done = None;
                    }
                    s.handles = handles;
                });
            });
        })
        .detach();
    }

    pub(super) fn place_emoji(&mut self, emoji: &str, cx: &mut Context<Self>) {
        let Some(at) = self.emoji_at.take() else {
            return;
        };
        let size = (FONT_SIZES[self.font_level] * 2.0).max(32.0) * self.units_at(at);
        let mut s = self.new_shape(ShapeKind::Emoji { emoji: emoji.to_string() }, IPoint::new(at.0 - size / 2.0, at.1 - size / 2.0));
        s.end = IPoint::new(at.0 + size / 2.0, at.1 + size / 2.0);
        self.add_shape(s, cx);
    }

    pub(super) fn start_text(&mut self, index: Option<usize>, at: (f32, f32), initial: String, balloon: bool, window: &mut Window, cx: &mut Context<Self>) {
        let state = cx.new(|cx| EditableTextState::new(StringStorage::from(initial), cx));
        let fh = state.read(cx).focus_handle(cx);
        fh.focus(window, cx);
        // Started by a click: gpui would then give the focus to the clicked surface, and the
        // typing would go nowhere. Keep it in the new field.
        window.prevent_default();
        self.text_edit = Some(TextEdit { index, at, balloon, state });
        did!("overlay: typing {} at {:.0},{:.0}", if balloon { "a speech balloon" } else { "text" }, at.0, at.1);
        // Hide the shape being edited from the composite.
        self.schedule_render(cx);
        cx.notify();
    }

    pub(super) fn edit_text_of(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = self.shapes.get(i) else { return };
        let (text, balloon) = match &s.kind {
            ShapeKind::Text { text, .. } => (text.clone(), false),
            ShapeKind::SpeechBalloon { text, .. } => (text.clone(), true),
            _ => return,
        };
        let at = (s.start.x.min(s.end.x), s.start.y.min(s.end.y));
        self.selected_shape = Some(i);
        self.start_text(Some(i), at, text, balloon, window, cx);
    }

    pub(super) fn finish_text(&mut self, cx: &mut Context<Self>) {
        let Some(te) = self.text_edit.take() else {
            return;
        };
        let text = te.state.read(cx).as_str().to_string();
        let empty = text.trim().is_empty();
        did!("overlay: text finished ({} characters{})", text.chars().count(), if te.index.is_some() { ", an existing one" } else { "" });
        match te.index {
            Some(i) if i < self.shapes.len() => {
                if empty {
                    self.push_undo();
                    self.shapes.remove(i);
                    self.selected_shape = None;
                } else {
                    let changed = matches!(&self.shapes[i].kind, ShapeKind::Text { text: t, .. } | ShapeKind::SpeechBalloon { text: t, .. } if *t != text);
                    if changed {
                        self.push_undo();
                        let s = &mut self.shapes[i];
                        if let ShapeKind::Text { text: t, .. } | ShapeKind::SpeechBalloon { text: t, .. } = &mut s.kind {
                            *t = text.clone();
                        }
                        let (w, h) = captare_image::text::measure(&text, s.style.font_size, &s.style.font_family, s.style.bold);
                        let pad = text_pad(te.balloon, s.style.font_size);
                        let x0 = s.start.x.min(s.end.x);
                        let y0 = s.start.y.min(s.end.y);
                        let (mut w, mut h) = (w + pad * 2.0, h + pad * 2.0);
                        // A balloon the user made bigger keeps its size (as in the editor).
                        if te.balloon {
                            w = w.max((s.end.x - s.start.x).abs());
                            h = h.max((s.end.y - s.start.y).abs());
                        }
                        s.start = IPoint::new(x0, y0);
                        s.end = IPoint::new(x0 + w, y0 + h);
                    }
                }
            }
            None if !empty => {
                let at = IPoint::new(te.at.0, te.at.1);
                let kind =
                    if te.balloon { ShapeKind::SpeechBalloon { text: text.clone(), tail: at } } else { ShapeKind::Text { text: text.clone(), background: false, outline: true } };
                let mut s = self.new_shape(kind, at);
                let (w, h) = captare_image::text::measure(&text, s.style.font_size, &s.style.font_family, s.style.bold);
                let pad = text_pad(te.balloon, s.style.font_size);
                s.end = IPoint::new(at.x + w + pad * 2.0, at.y + h + pad * 2.0);
                if let ShapeKind::SpeechBalloon { tail, .. } = &mut s.kind {
                    *tail = IPoint::new(at.x + 20.0, s.end.y + 40.0);
                }
                self.add_shape(s, cx);
            }
            _ => {}
        }
        self.schedule_render(cx);
    }

    /// Set the active color (and the selected shape's).
    pub(super) fn set_color(&mut self, c: CRgba, cx: &mut Context<Self>) {
        did!("overlay: colour {:?}", c.0);
        if self.options_tool() == ATool::Highlight {
            self.highlight_color = c;
        } else {
            self.style.stroke = c;
        }
        self.apply_to_selected(
            |s| {
                if !matches!(ATool::of_kind(&s.kind).opts(), Opts { color: true, .. }) {
                    return false;
                }
                s.style.stroke = c;
                true
            },
            cx,
        );
    }

    pub(super) fn set_width(&mut self, level: usize, cx: &mut Context<Self>) {
        did!("overlay: line width {level}");
        self.width_level = level;
        let k = self.selected_units();
        self.apply_to_selected(
            |s| {
                let ok = ATool::of_kind(&s.kind).opts().width;
                if ok {
                    s.style.width = WIDTHS[level] * k;
                }
                ok
            },
            cx,
        );
    }

    pub(super) fn set_font(&mut self, level: usize, cx: &mut Context<Self>) {
        did!("overlay: text size {level}");
        self.font_level = level;
        let font = FONT_SIZES[level] * self.selected_units();
        let old = self.selected_shape.and_then(|i| self.shapes.get(i)).map(|s| s.style.font_size);
        self.apply_to_selected(
            |s| {
                if !ATool::of_kind(&s.kind).opts().font {
                    return false;
                }
                let k = font / old.unwrap_or(font).max(1.0);
                s.style.font_size = font;
                match &s.kind {
                    ShapeKind::Text { text, .. } | ShapeKind::SpeechBalloon { text, .. } => {
                        let (w, h) = captare_image::text::measure(text, s.style.font_size, &s.style.font_family, s.style.bold);
                        let pad = text_pad(matches!(s.kind, ShapeKind::SpeechBalloon { .. }), s.style.font_size);
                        s.end = IPoint::new(s.start.x + w + pad * 2.0, s.start.y + h + pad * 2.0);
                    }
                    ShapeKind::Emoji { .. } => {
                        let c = IPoint::new((s.start.x + s.end.x) / 2.0, (s.start.y + s.end.y) / 2.0);
                        let (hw, hh) = ((s.end.x - s.start.x) / 2.0 * k, (s.end.y - s.start.y) / 2.0 * k);
                        s.start = IPoint::new(c.x - hw, c.y - hh);
                        s.end = IPoint::new(c.x + hw, c.y + hh);
                    }
                    _ => {}
                }
                true
            },
            cx,
        );
    }

    pub(super) fn set_strength(&mut self, level: usize, cx: &mut Context<Self>) {
        did!("overlay: strength {level}");
        self.strength_level = level;
        let k = self.selected_units();
        self.apply_to_selected(
            |s| {
                let ok = ATool::of_kind(&s.kind).opts().strength;
                if ok {
                    s.style.effect_strength = STRENGTHS[level] * k;
                }
                ok
            },
            cx,
        );
    }

    /// [`Session::units_at`] the selected shape.
    fn selected_units(&self) -> f32 {
        self.selected_shape.and_then(|i| self.shapes.get(i)).map(|s| self.units_at((s.start.x, s.start.y))).unwrap_or(1.0)
    }

    pub(super) fn apply_to_selected(&mut self, f: impl Fn(&mut Shape) -> bool, cx: &mut Context<Self>) {
        if let Some(i) = self.selected_shape.filter(|i| *i < self.shapes.len()) {
            let before = self.shapes.clone();
            if f(&mut self.shapes[i]) && self.shapes[i] != before[i] {
                self.history.push(before);
                self.future.clear();
                self.schedule_render(cx);
            }
        }
        cx.notify();
    }

    /// Re-render the composites of monitors whose shapes changed (debounced, background).
    pub(super) fn schedule_render(&mut self, cx: &mut Context<Self>) {
        if self.mode == OverlayMode::Transparent {
            return;
        }
        // The text being typed, and the shape a drag edits (drawn live over the rest).
        let skip: Vec<usize> = self.text_edit.as_ref().and_then(|t| t.index).into_iter().chain(self.live_range()).collect();
        for i in 0..self.layers.len().min(self.shots.len()) {
            let wanted = shapes_for_monitor(&self.shapes, &skip, &self.shots[i].monitor);
            let layer = &mut self.layers[i];
            if wanted == layer.wanted {
                continue;
            }
            layer.wanted = wanted;
            layer.generation += 1;
            if !layer.busy {
                self.kick_render(i, cx);
            }
        }
        cx.notify();
    }

    pub(super) fn kick_render(&mut self, i: usize, cx: &mut Context<Self>) {
        let base = &self.shots[i].image;
        let layer = &mut self.layers[i];
        layer.busy = true;
        let doc = layer.doc.get_or_insert_with(|| Arc::new(Mutex::new(Document::new(base.clone())))).clone();
        cx.spawn(async move |this, cx| {
            // Debounce: coalesce bursts of edits (dragging) into one render.
            cx.background_executor().timer(std::time::Duration::from_millis(16)).await;
            let Ok((shapes, generation)) = this.update(cx, |s, _| (s.layers[i].wanted.clone(), s.layers[i].generation)) else {
                return;
            };
            // Rendered even with no shapes: live drawing needs the pixels underneath.
            let rendered = cx
                .background_spawn(async move {
                    let mut d = doc.lock().unwrap_or_else(|e| e.into_inner());
                    d.shapes = shapes;
                    d.render_pixmap(1.0).map(|pm| {
                        let img = crate::images::into_render(captare_image::from_pixmap(&pm));
                        (Arc::new(pm), img)
                    })
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                let layer = &mut s.layers[i];
                let (under, img) = rendered.unzip();
                if let Some(old) = std::mem::replace(&mut layer.composite, img) {
                    layer.stale.push(old);
                }
                layer.under = under;
                layer.rendered = generation;
                layer.busy = false;
                if layer.drop_patch_at.is_some_and(|g| generation >= g) {
                    layer.drop_patch_at = None;
                    layer.stale.extend(layer.patch.take().map(|p| p.1));
                }
                if layer.generation != generation && !s.closing {
                    s.kick_render(i, cx);
                } else if layer.patch_dirty || (layer.patch.is_none() && s.live_shape().is_some()) {
                    s.request_patch_at(i, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Debug builds only: sample annotations for visual checks.
    #[cfg(debug_assertions)]
    pub(super) fn add_test_annotations(&mut self, cx: &mut Context<Self>) {
        let o = self.layout.primary().map(|m| (m.logical.x as f32, m.logical.y as f32)).unwrap_or_default();
        let p = |x: f32, y: f32| IPoint::new(o.0 + x, o.1 + y);
        self.selection = Some(RectF { x: o.0 + 100.0, y: o.1 + 100.0, w: 400.0, h: 300.0 });
        let mut r = self.new_shape(ShapeKind::Rectangle, p(130.0, 130.0));
        r.end = p(300.0, 220.0);
        self.add_shape(r, cx);
        let mut a = self.new_shape(ShapeKind::Arrow { head: ArrowHead::End, curved: false }, p(330.0, 340.0));
        a.end = p(240.0, 245.0);
        self.add_shape(a, cx);
        let text = "Hello Captare";
        let mut t = self.new_shape(ShapeKind::Text { text: text.into(), background: false, outline: true }, p(130.0, 250.0));
        let (w, h) = captare_image::text::measure(text, t.style.font_size, &t.style.font_family, t.style.bold);
        t.end = p(130.0 + w + 8.0, 250.0 + h + 8.0);
        self.add_shape(t, cx);
        let mut b = self.new_shape(ShapeKind::Blur, p(340.0, 120.0));
        b.end = p(480.0, 200.0);
        self.add_shape(b, cx);
        let n = self.step_number();
        let s = self.new_shape(ShapeKind::Step { number: n }, p(450.0, 150.0));
        self.add_shape(s, cx);
        // Partly outside the selection: must be clipped in the capture.
        let mut e = self.new_shape(ShapeKind::Ellipse, p(430.0, 330.0));
        e.end = p(580.0, 430.0);
        self.add_shape(e, cx);
        self.selected_shape = None;
        let tool = crate::debug_hooks::value(crate::debug_hooks::OVERLAY_TOOL).and_then(|k| ATool::by_key(&k)).unwrap_or(ATool::Rectangle);
        self.tool = tool;
        match tool {
            ATool::Select => self.selected_shape = Some(0),
            ATool::Emoji => self.emoji_at = Some((o.0 + 600.0, o.1 + 200.0)),
            ATool::Text | ATool::Balloon => {
                let state = cx.new(|cx| EditableTextState::new(StringStorage::from("Typing here".to_string()), cx));
                self.text_edit = Some(TextEdit { index: None, at: (o.0 + 140.0, o.1 + 300.0), balloon: tool == ATool::Balloon, state });
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn emoji(y: f32) -> Shape {
        let mut s = Shape::new(ShapeKind::Emoji { emoji: "x".into() }, IPoint::new(100.0, y), IPoint::new(140.0, y + 40.0), Style::default());
        s.id = 1;
        s
    }

    #[test]
    fn an_emoji_is_turned_by_its_handle() {
        let mut s = emoji(100.0);
        let (at, below) = rotation_handle(&s, 26.0, |p| p.y >= 0.0).expect("emoji turn");
        assert_eq!((at.x, at.y, below), (120.0, 74.0, false));
        s.drag_handle(AHandle::Rotate, IPoint::new(200.0, 120.0), false);
        assert!((s.rot() - 90.0).abs() < 0.01, "{}", s.rot());
        assert_eq!((s.start.x, s.end.y), (100.0, 140.0), "turned in place");
        // Shift: steps of 15 degrees.
        s.drag_handle(AHandle::Rotate, IPoint::new(150.0, 88.0), true);
        assert!((s.rot() - 45.0).abs() < 0.01, "{}", s.rot());
    }

    #[test]
    fn at_the_top_of_the_screen_the_handle_is_under_the_shape() {
        let mut s = emoji(10.0);
        let (at, below) = rotation_handle(&s, 26.0, |p| p.y >= 0.0).unwrap();
        assert_eq!((at.x, at.y, below), (120.0, 76.0, true));
        // Grabbed and not moved, nothing turns; pulled to the left, the top goes right.
        s.drag_handle(AHandle::Rotate, opposite(&s, at), false);
        assert!(s.rot().abs() < 0.01, "{}", s.rot());
        s.drag_handle(AHandle::Rotate, opposite(&s, IPoint::new(60.0, 30.0)), false);
        assert!((s.rot() - 90.0).abs() < 0.01, "{}", s.rot());
    }

    #[test]
    fn areas_that_filter_the_picture_stay_upright() {
        let s = Shape::new(ShapeKind::Blur, IPoint::new(0.0, 50.0), IPoint::new(40.0, 90.0), Style::default());
        assert!(rotation_handle(&s, 26.0, |_| true).is_none());
    }
}
