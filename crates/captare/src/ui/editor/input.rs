//! Mouse and keyboard handling of the editor canvas (ShareX bindings).

use super::selection::Order;
use super::*;

impl Editor {
    pub(super) fn on_down(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        if self.menu.take().is_some() {
            cx.notify();
            return;
        }
        let zoom = self.effective_zoom(window.scale_factor());
        let raw = self.to_image(ev.position, zoom);
        if ev.button == MouseButton::Middle || (ev.button == MouseButton::Left && ev.modifiers.alt) {
            // A middle click during another drag (a shape being drawn, moved…) drops that
            // drag the way Esc does, so its live preview and undo step don't linger.
            if self.drag.as_ref().is_some_and(|d| !matches!(d, Drag::Pan { .. })) {
                self.cancel_drag();
            }
            self.drag = Some(Drag::Pan { last: ev.position });
            return;
        }
        if ev.button == MouseButton::Right {
            // ShareX: right-click cancels the shape being drawn, else deletes the shape
            // under the pointer.
            if matches!(self.drag, Some(Drag::Draw { .. })) {
                self.drag = None;
                self.end_live_now();
            } else if self.drag.is_none() {
                self.delete_at(raw, cx);
            }
            cx.notify();
            return;
        }
        if ev.button != MouseButton::Left {
            return;
        }
        if self.text_edit.is_some() {
            self.finish_text(cx);
            return;
        }
        let ctrl = ev.modifiers.control || ev.modifiers.platform;
        let p = self.snap(raw);
        // Handles of a single selected shape take priority in every tool.
        if let (Some(i), 1) = (self.primary(), self.sel.len()) {
            let tol = 8.0 / zoom;
            let rotate = self.doc.shapes.get(i).and_then(|s| s.rotate_handle(ROTATE_GAP / zoom)).map(|p| (Handle::Rotate, p));
            if let Some((h, at)) = self
                .doc
                .shapes
                .get(i)
                .and_then(|s| rotate.into_iter().chain(s.handles()).find(|(_, hp)| (hp.x - raw.x).abs() <= tol && (hp.y - raw.y).abs() <= tol))
            {
                // The undo snapshot and the live preview start on the first actual movement.
                self.drag = Some(Drag::Handle { index: i, handle: h, from: Box::new(self.doc.shapes[i].clone()), grab: raw, at, moved: false });
                return;
            }
        }
        match self.tool {
            Tool::Select => match self.shape_under(raw) {
                Some(i) if ctrl => self.toggle_selected(i),
                Some(i) => {
                    if !self.is_selected(i) {
                        self.select_only(i);
                    }
                    if ev.click_count >= 2 {
                        self.select_only(i);
                        self.edit_text_of(i, window, cx);
                        return;
                    }
                    // The undo snapshot is taken on the first actual movement.
                    self.drag = Some(Drag::Move { last: raw, moved: false });
                }
                None => {
                    if !ctrl && !ev.modifiers.shift {
                        self.sel.clear();
                    }
                    self.drag = Some(Drag::Marquee { start: raw, end: raw, additive: ctrl || ev.modifiers.shift });
                }
            },
            Tool::Crop => {
                let grip = self.crop_box.and_then(|b| crop_grip(b, raw, 8.0 / zoom));
                match (self.crop_box, grip) {
                    (Some(_), Some((0, 0))) if ev.click_count >= 2 => {
                        self.apply_crop(cx);
                        return;
                    }
                    (Some(from), Some(edges)) => self.drag = Some(Drag::CropBox { from, edges, grab: raw }),
                    _ => {
                        self.crop_box = None;
                        self.drag = Some(Drag::Crop { start: p, end: p });
                    }
                }
            }
            Tool::CutOut => self.drag = Some(Drag::CutOut { start: p, end: p }),
            Tool::Clone => self.drag = Some(Drag::Clone { start: p, end: p }),
            Tool::Emoji => {
                did!("editor: the emoji list opens");
                self.menu = Some(Menu::Emoji(p));
            }
            Tool::Eyedropper => {
                // The color as shown, annotations included.
                if let Some(px) = self.doc.color_at(raw) {
                    self.tool = self.tool_before_pick;
                    self.set_color(CRgba([px.0[0], px.0[1], px.0[2], 255]), cx);
                }
            }
            Tool::ScreenImage => self.insert_from_screen(p, cx),
            Tool::Sticker => self.insert_sticker(p, cx),
            t if t.is_text() => {
                let hit = self.shape_under(raw).filter(|i| matches!(self.doc.shapes[*i].kind, ShapeKind::Text { .. } | ShapeKind::SpeechBalloon { .. }));
                match hit {
                    Some(i) => self.edit_text_of(i, window, cx),
                    None => self.start_text(None, p, String::new(), window, cx),
                }
            }
            Tool::Step => {
                let mut s = self.new_shape(ShapeKind::Step { number: 0 }, p);
                s.end = p;
                self.add_shape(s, cx);
            }
            Tool::Cursor => {
                let mut s = self.new_shape(ShapeKind::Cursor, p);
                s.end = IPoint { x: p.x + 24.0, y: p.y + 36.0 };
                self.add_shape(s, cx);
            }
            t => {
                if let Some(kind) = t.shape_kind(0, self.prefs.arrow_head) {
                    let mut shape = self.new_shape(kind, p);
                    if let ShapeKind::Freehand { points } | ShapeKind::FreehandArrow { points } | ShapeKind::Highlighter { points } = &mut shape.kind {
                        points.push(p);
                    }
                    self.sel.clear();
                    self.drag = Some(Drag::Draw { shape, last: raw });
                    self.begin_live(Vec::new(), window, cx);
                }
            }
        }
        cx.notify();
    }

    pub(super) fn on_move(&mut self, ev: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        // The button was released where its release didn't reach us (another window).
        if self.drag.is_some() && ev.pressed_button.is_none() {
            self.end_drag(cx);
        }
        let zoom = self.effective_zoom(window.scale_factor());
        let raw = self.to_image(ev.position, zoom);
        let p = self.snap(raw);
        let (shift, ctrl) = (ev.modifiers.shift, ev.modifiers.control || ev.modifiers.platform);
        let hover_changed = self.prefs.show_fps || self.hover.is_none_or(|h| (h.x as i32, h.y as i32) != (raw.x as i32, raw.y as i32));
        self.hover = Some(raw);
        if let Some(Drag::Move { last, moved: false }) = &self.drag
            && (raw.x != last.x || raw.y != last.y)
        {
            self.push_drag_undo();
            let sel = self.sel.clone();
            self.begin_live(sel, window, cx);
            if let Some(Drag::Move { moved, .. }) = &mut self.drag {
                *moved = true;
            }
        }
        // A handle only clicked changes nothing: the undo step starts once it moves.
        if let Some(Drag::Handle { index, grab, moved: false, .. }) = &self.drag
            && (grab.x != raw.x || grab.y != raw.y)
        {
            let index = *index;
            self.push_drag_undo();
            self.begin_live(vec![index], window, cx);
            if let Some(Drag::Handle { moved, .. }) = &mut self.drag {
                *moved = true;
            }
        }
        // Where a dragged handle goes: as far from where it was as the pointer moved, so
        // it doesn't jump onto the pointer. Rotation follows it off the grid.
        let handle_to = match &self.drag {
            Some(Drag::Handle { handle, grab, at, .. }) => {
                let to = IPoint::new(at.x + raw.x - grab.x, at.y + raw.y - grab.y);
                Some(if *handle == Handle::Rotate { to } else { self.snap(to) })
            }
            _ => None,
        };
        if let Some(Drag::CropBox { from, edges, grab }) = &self.drag {
            let ((a, b), e) = (*from, *edges);
            let (dx, dy) = (raw.x - grab.x, raw.y - grab.y);
            // The edge that is dragged is what the grid holds.
            let to = |q: IPoint| self.snap(IPoint::new(q.x + dx, q.y + dy));
            let moved = dragged_crop((a, b), e, (to(a), to(b)), self.doc.region());
            self.crop_box = Some(moved);
            cx.notify();
            return;
        }
        let mut shapes_changed = false;
        match &mut self.drag {
            Some(Drag::CropBox { .. }) => {}
            Some(Drag::Draw { shape, last }) => {
                if ctrl {
                    // ShareX: holding Ctrl while drawing moves the shape.
                    shape.translate(raw.x - last.x, raw.y - last.y);
                    *last = raw;
                } else {
                    *last = raw;
                    match &mut shape.kind {
                        ShapeKind::Freehand { points } | ShapeKind::FreehandArrow { points } | ShapeKind::Highlighter { points } => {
                            if points.last().is_none_or(|q| (q.x - raw.x).abs() + (q.y - raw.y).abs() > 1.0 / zoom) {
                                points.push(raw);
                            }
                            shape.end = raw;
                        }
                        ShapeKind::Line | ShapeKind::Arrow { .. } if shift => {
                            let dx = p.x - shape.start.x;
                            let dy = p.y - shape.start.y;
                            let a = (dy.atan2(dx) / std::f32::consts::FRAC_PI_4).round() * std::f32::consts::FRAC_PI_4;
                            let l = (dx * dx + dy * dy).sqrt();
                            shape.end = IPoint { x: shape.start.x + l * a.cos(), y: shape.start.y + l * a.sin() };
                        }
                        _ if shift => {
                            let d = (p.x - shape.start.x).abs().max((p.y - shape.start.y).abs());
                            shape.end = IPoint { x: shape.start.x + d * (p.x - shape.start.x).signum(), y: shape.start.y + d * (p.y - shape.start.y).signum() };
                        }
                        _ => shape.end = p,
                    }
                }
                shapes_changed = true;
            }
            Some(Drag::Move { last, moved: true }) => {
                let (dx, dy) = (raw.x - last.x, raw.y - last.y);
                for &i in &self.sel {
                    if let Some(s) = self.doc.shapes.get_mut(i) {
                        s.translate(dx, dy);
                    }
                }
                *last = raw;
                shapes_changed = true;
            }
            Some(Drag::Move { moved: false, .. }) => {}
            Some(Drag::Handle { index, handle, from, moved: true, .. }) => {
                // Still the same shape.
                if let Some(s) = self.doc.shapes.get_mut(*index).filter(|s| s.id == from.id) {
                    s.clone_from(from);
                    s.drag_handle(*handle, handle_to.unwrap_or(p), shift);
                }
                shapes_changed = true;
            }
            Some(Drag::Handle { moved: false, .. }) => {}
            Some(Drag::Pan { last }) => {
                self.pan.0 += f32::from(ev.position.x - last.x);
                self.pan.1 += f32::from(ev.position.y - last.y);
                *last = ev.position;
            }
            Some(Drag::Marquee { end, .. }) => *end = raw,
            Some(Drag::Crop { end, .. }) | Some(Drag::CutOut { end, .. }) | Some(Drag::Clone { end, .. }) => *end = p,
            None => {
                if hover_changed {
                    cx.notify();
                }
                return;
            }
        }
        if shapes_changed {
            self.request_patch(cx);
        }
        cx.notify();
    }

    /// The button was released (or turned out to be): finish what was being dragged.
    pub(super) fn end_drag(&mut self, cx: &mut Context<Self>) {
        match self.drag.take() {
            Some(Drag::Draw { shape, .. }) => {
                let tiny = (shape.end.x - shape.start.x).abs() < 2.0 && (shape.end.y - shape.start.y).abs() < 2.0;
                let is_path = matches!(shape.kind, ShapeKind::Freehand { .. } | ShapeKind::FreehandArrow { .. } | ShapeKind::Highlighter { .. });
                if !tiny || is_path {
                    self.add_shape(shape, cx);
                    self.finish_live();
                } else {
                    self.end_live_now();
                }
            }
            Some(Drag::Move { moved, .. }) => {
                if moved {
                    self.grow_canvas();
                    self.commit(cx);
                    self.finish_live();
                }
            }
            Some(Drag::Handle { index, from, moved: true, .. }) => {
                if self.doc.shapes.get(index).is_some_and(|s| *s == *from) {
                    // Moved back to where it started: no change, no undo step.
                    self.history.pop();
                    if let Some(f) = self.drag_future.take() {
                        self.future = f;
                    }
                    self.end_live_now();
                } else {
                    self.grow_canvas();
                    self.commit(cx);
                    self.finish_live();
                }
            }
            Some(Drag::Handle { moved: false, .. }) => {}
            Some(Drag::Marquee { start, end, additive }) => {
                // A click beside every shape selects none, even inside one's box (a hollow
                // rectangle, a long diagonal arrow): only a dragged box picks by bounds.
                let zoom = if self.last_zoom > 0.0 { self.last_zoom } else { 1.0 };
                let hits = if marquee_is_click(start, end, zoom) { Vec::new() } else { self.shapes_in(start, end) };
                if additive {
                    for i in hits {
                        if !self.is_selected(i) {
                            self.sel.push(i);
                        }
                    }
                } else {
                    self.sel = hits;
                }
            }
            Some(Drag::CutOut { start, end }) => self.cut_out(start, end, cx),
            Some(Drag::Clone { start, end }) => {
                let (x0, y0, x1, y1) = box_in(start, end, self.doc.region());
                if x1 - x0 >= 3.0 && y1 - y0 >= 3.0 {
                    let source = captare_core::Rect::new(x0 as i32, y0 as i32, (x1 - x0) as i32, (y1 - y0) as i32);
                    let off = 24.0;
                    let mut s = self.new_shape(ShapeKind::Clone { source }, IPoint { x: x0 + off, y: y0 + off });
                    s.end = IPoint { x: x1 + off, y: y1 + off };
                    self.tool = Tool::Select;
                    self.add_shape(s, cx);
                }
            }
            Some(Drag::Crop { start, end }) => {
                // Within what is shown: a crop never brings back what an earlier crop removed.
                let (x0, y0, x1, y1) = box_in(start, end, self.doc.region());
                // It can still be adjusted; Enter or the button cuts the image.
                self.crop_box = (x1 - x0 >= 4.0 && y1 - y0 >= 4.0).then(|| (IPoint::new(x0.round(), y0.round()), IPoint::new(x1.round(), y1.round())));
            }
            Some(Drag::CropBox { .. }) => {}
            Some(Drag::Pan { .. }) | None => {}
        }
        cx.notify();
    }

    pub(super) fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = ev.keystroke.key.as_str();
        let m = &ev.keystroke.modifiers;
        let ctrl = m.control || m.platform;
        if self.text_edit.is_some() {
            if k == "escape" || (k == "enter" && ctrl) {
                self.finish_text(cx);
                // The text field is gone: the canvas takes the keys again.
                self.focus.focus(window, cx);
            }
            return;
        }
        // The next key becomes a tool's shortcut.
        if self.menu == Some(Menu::Dialog(Dialog::Shortcuts))
            && let Some(tool) = self.key_for
        {
            if k == "escape" {
                self.key_for = None;
            } else if !ctrl && !m.alt && set_key(&mut self.prefs.keys, tool, k) {
                self.key_for = None;
                self.save_prefs();
            }
            cx.notify();
            return;
        }
        // Typing in a text field (the custom color's hex code, a dialog's sizes): the
        // keys are for the field. Esc closes the popover or dialog.
        if (self.focus.contains_focused(window, cx) && !self.focus.is_focused(window)) || matches!(self.menu, Some(Menu::Dialog(_))) {
            if k == "escape" && self.menu.is_some() {
                self.menu = None;
                self.focus.focus(window, cx);
                cx.notify();
            }
            return;
        }
        // While dragging, Esc cancels the drag and the other keys wait for the release.
        if self.drag.is_some() {
            if k == "escape" {
                self.cancel_drag();
                cx.notify();
            }
            return;
        }
        let pipeline = matches!(self.mode, EditorMode::Pipeline);
        match k {
            "escape" if self.menu.is_some() => self.menu = None,
            "z" if ctrl && m.shift => self.redo(cx),
            "z" if ctrl => self.undo_(cx),
            "y" if ctrl => self.redo(cx),
            "c" if ctrl && m.shift => self.action_copy(cx),
            "c" if ctrl => {
                if !self.copy_shapes() {
                    self.action_copy(cx);
                }
            }
            "x" if ctrl => self.cut_shapes(cx),
            "v" if ctrl => self.paste(cx),
            "d" if ctrl => self.duplicate(cx),
            "a" if ctrl => self.select_all(),
            "s" if ctrl && m.shift => self.action_save_as(window, cx),
            "s" if ctrl => self.action_save(window, cx),
            "u" if ctrl => self.action_upload(window, cx),
            "p" if ctrl && m.shift => self.action_pin(window, cx),
            "p" if ctrl => self.action_print(cx),
            "n" if ctrl => self.open_dialog(Dialog::NewImage),
            "o" if ctrl => self.action_open(cx),
            "r" if ctrl && m.shift => self.apply_image_op(ImageOp::RotateRight, cx),
            "f" if ctrl && m.shift => self.apply_image_op(ImageOp::Flatten, cx),
            "h" if ctrl => {
                self.show_toolbars = !self.show_toolbars;
            }
            "home" => self.reorder(Order::Top, cx),
            "end" => self.reorder(Order::Bottom, cx),
            "pageup" => self.reorder(Order::Up, cx),
            "pagedown" => self.reorder(Order::Down, cx),
            // ShareX: Enter finishes the edit. On a file that saves over it, which the
            // Save button's tooltip tells.
            "enter" if self.crop_box.is_some() => self.apply_crop(cx),
            "escape" if self.crop_box.is_some() => self.crop_box = None,
            "enter" => self.action_done(window, cx),
            "space" if pipeline => self.action_done(window, cx),
            "escape" => {
                if self.sel.is_empty() {
                    self.cancel(window, cx);
                } else {
                    self.sel.clear();
                }
            }
            "delete" if m.shift => self.clear_all(cx),
            "delete" | "backspace" => self.delete_selected(cx),
            "left" | "right" | "up" | "down" if !self.sel.is_empty() => {
                let d = if m.shift { 10.0 } else { 1.0 };
                let (dx, dy) = match k {
                    "left" => (-d, 0.0),
                    "right" => (d, 0.0),
                    "up" => (0.0, -d),
                    _ => (0.0, d),
                };
                let resize = if ctrl {
                    Some(true)
                } else if m.alt {
                    Some(false)
                } else {
                    None
                };
                self.nudge(dx, dy, resize, cx);
            }
            k if crate::ui::keys::zoom_in(k) => self.zoom_by(1.25, window),
            k if crate::ui::keys::zoom_out(k) => self.zoom_by(0.8, window),
            "0" => self.zoom_fit(),
            "1" if ctrl => self.zoom_actual(window),
            key if !ctrl && !m.alt => match Tool::by_key_in(key, &self.prefs.keys) {
                Some(t) => self.set_tool(t, cx),
                None => return,
            },
            _ => return,
        }
        cx.notify();
    }

    /// Esc during a drag: drop it, and put back what it had changed (the undo step taken
    /// for it goes too).
    pub(super) fn cancel_drag(&mut self) {
        match self.drag.take() {
            Some(Drag::CropBox { from, .. }) => self.crop_box = Some(from),
            Some(Drag::Move { moved: true, .. }) | Some(Drag::Handle { moved: true, .. }) => {
                if let Some(before) = self.history.pop() {
                    self.doc = before;
                }
                // Redo works again as it did before the drag.
                if let Some(f) = self.drag_future.take() {
                    self.future = f;
                }
            }
            _ => {}
        }
        self.end_live_now();
    }

    /// Switch to the Eyedropper, keeping the selection and what the color is for.
    pub(super) fn start_pick(&mut self) {
        if self.tool != Tool::Eyedropper {
            self.tool_before_pick = self.tool;
            self.tool = Tool::Eyedropper;
        }
    }

    pub(super) fn set_tool(&mut self, t: Tool, cx: &mut Context<Self>) {
        if self.drag.is_some() {
            self.cancel_drag();
        }
        self.finish_text(cx);
        self.menu = None;
        did!("editor: tool {t:?}");
        match t {
            Tool::Emoji => crate::ui::emoji::warm(cx),
            Tool::TextOutline | Tool::TextBackground | Tool::Balloon | Tool::Step => cx.background_spawn(async { captare_image::text::warm() }).detach(),
            _ => {}
        }
        if t == Tool::Eyedropper {
            // As from the color popover: the picked color is for the selected shapes and
            // the color target in use, so neither is reset.
            self.start_pick();
            return;
        }
        self.tool = t;
        if t != Tool::Select {
            self.sel.clear();
        }
        self.color_target = ColorTarget::Main;
    }

    pub(super) fn zoom_by(&mut self, f: f32, window: &Window) {
        let z = self.effective_zoom(window.scale_factor());
        self.fit = false;
        self.zoom = (z * f).clamp(0.02, 32.0);
    }

    /// Zoom by `f` keeping the image point under `at` (the pointer) where it is.
    pub(super) fn zoom_at(&mut self, f: f32, at: gpui::Point<Pixels>, window: &Window) {
        let before = self.effective_zoom(window.scale_factor());
        self.zoom_by(f, window);
        let centre = (f32::from(self.canvas.origin.x) + f32::from(self.canvas.size.width) / 2.0, f32::from(self.canvas.origin.y) + f32::from(self.canvas.size.height) / 2.0);
        self.pan = pan_keeping((f32::from(at.x), f32::from(at.y)), centre, self.pan, self.zoom / before);
    }

    pub(super) fn zoom_fit(&mut self) {
        self.fit = true;
        self.pan = (0.0, 0.0);
    }

    pub(super) fn zoom_actual(&mut self, window: &Window) {
        self.fit = false;
        self.pan = (0.0, 0.0);
        self.zoom = 1.0 / window.scale_factor();
    }

    pub(super) fn start_text(&mut self, index: Option<usize>, at: IPoint, initial: String, window: &mut Window, cx: &mut Context<Self>) {
        let state = cx.new(|cx| EditableTextState::new(StringStorage::from(initial), cx));
        let fh = state.read(cx).focus_handle(cx);
        fh.focus(window, cx);
        // Started by a click: gpui would then give the focus to the clicked canvas, and the
        // typing would go nowhere. Keep it in the new field.
        window.prevent_default();
        self.text_edit = Some((index, at, state));
        cx.notify();
    }

    pub(super) fn edit_text_of(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = self.doc.shapes.get(i) else {
            return;
        };
        let text = match &s.kind {
            ShapeKind::Text { text, .. } | ShapeKind::SpeechBalloon { text, .. } => text.clone(),
            _ => return,
        };
        let at = s.start;
        self.select_only(i);
        self.start_text(Some(i), at, text, window, cx);
        // Hide the shape while its text is typed over it, so it isn't seen twice.
        self.render_text_under(i, cx);
    }

    /// Render the image without shape `i` (in the background) and show it while that
    /// shape's text is being edited.
    fn render_text_under(&mut self, i: usize, cx: &mut Context<Self>) {
        self.text_under_token += 1;
        let token = self.text_under_token;
        let doc = self.doc.clone();
        let scale = self.render_scale();
        let task = cx.background_spawn(async move { doc.render_pixmap_without(scale, &[i]).map(|pm| crate::images::into_render(captare_image::from_pixmap(&pm))) });
        cx.spawn(async move |this, cx| {
            let img = task.await;
            let _ = this.update(cx, |e, cx| match img {
                Some(img) if e.text_under_token == token && e.text_edit.as_ref().is_some_and(|(idx, ..)| *idx == Some(i)) => {
                    if let Some(old) = e.text_under.replace(img) {
                        e.stale.push(old);
                    }
                    cx.notify();
                }
                Some(img) => e.stale.push(img),
                None => {}
            });
        })
        .detach();
    }

    /// The text edit is over. `changed`: the shape changed (and a new render is on its
    /// way), so the image without it stays up until then rather than the old one.
    fn drop_text_under(&mut self, changed: bool) {
        self.text_under_token += 1;
        let Some(img) = self.text_under.take() else {
            return;
        };
        if changed {
            if let Some(old) = self.rendered.replace(img) {
                self.stale.push(old);
            }
        } else {
            self.stale.push(img);
        }
    }

    /// End what is being typed, before something else is done with the image.
    pub(super) fn finish_text(&mut self, cx: &mut Context<Self>) {
        let Some((index, at, state)) = self.text_edit.take() else {
            return;
        };
        cx.notify();
        let text = state.read(cx).as_str().to_string();
        did!("editor: text finished ({} characters{})", text.chars().count(), if index.is_some() { ", an existing one" } else { "" });
        match index {
            Some(i) => {
                if text.trim().is_empty() {
                    self.push_undo();
                    if i < self.doc.shapes.len() {
                        self.doc.shapes.remove(i);
                    }
                    self.sel.clear();
                    self.drop_text_under(true);
                    self.commit(cx);
                } else {
                    let changed = matches!(
                        self.doc.shapes.get(i).map(|s| &s.kind),
                        Some(ShapeKind::Text { text: t, .. } | ShapeKind::SpeechBalloon { text: t, .. }) if *t != text
                    );
                    if changed {
                        self.push_undo();
                        if let Some(s) = self.doc.shapes.get_mut(i) {
                            if let ShapeKind::Text { text: t, .. } | ShapeKind::SpeechBalloon { text: t, .. } = &mut s.kind {
                                *t = text;
                            }
                            // A balloon grows to hold all of its text.
                            s.grow_to_fit_text();
                        }
                        self.drop_text_under(true);
                        self.sel = vec![i];
                        self.grow_canvas();
                        self.commit(cx);
                    } else {
                        // The shown image still has the shape as it is.
                        self.drop_text_under(false);
                    }
                }
            }
            None if !text.trim().is_empty() => {
                let balloon = self.tool == Tool::Balloon;
                let kind = if balloon {
                    ShapeKind::SpeechBalloon { text: text.clone(), tail: IPoint { x: at.x - 30.0, y: at.y + 80.0 } }
                } else {
                    let bg = self.tool == Tool::TextBackground;
                    ShapeKind::Text { text: text.clone(), background: bg, outline: !bg }
                };
                let mut s = self.new_shape(kind, at);
                let (w, h) = captare_image::text::measure(&text, s.style.font_size, &s.style.font_family, s.style.bold);
                let pad = if balloon { s.style.font_size * 0.8 } else { 4.0 };
                s.end = IPoint { x: at.x + w + pad * 2.0, y: at.y + h + pad * 2.0 };
                s.grow_to_fit_text();
                if balloon && let ShapeKind::SpeechBalloon { tail, .. } = &mut s.kind {
                    *tail = IPoint { x: at.x + 20.0, y: s.end.y + 50.0 };
                }
                self.add_shape(s, cx);
            }
            None => {}
        }
    }
}

/// The pan that keeps the image point under `at` in place when the zoom changes by `k`. The
/// image is centred on `centre` (the canvas centre) moved by `pan`, and every point's
/// distance from that centre scales by `k`.
fn pan_keeping(at: (f32, f32), centre: (f32, f32), pan: (f32, f32), k: f32) -> (f32, f32) {
    let (cx, cy) = (centre.0 + pan.0, centre.1 + pan.1);
    (pan.0 + (at.0 - cx) * (1.0 - k), pan.1 + (at.1 - cy) * (1.0 - k))
}

/// The box dragged from `start` to `end`, kept inside `region` (the visible part of the
/// base): (left, top, right, bottom).
fn box_in(start: IPoint, end: IPoint, region: captare_core::Rect) -> (f32, f32, f32, f32) {
    let (l, t, r, b) = (region.x as f32, region.y as f32, region.right() as f32, region.bottom() as f32);
    (start.x.min(end.x).clamp(l, r), start.y.min(end.y).clamp(t, b), start.x.max(end.x).clamp(l, r), start.y.max(end.y).clamp(t, b))
}

/// What of the crop's box is under `p`: its edges (-1, 1) or its inside (0, 0).
fn crop_grip((a, b): (IPoint, IPoint), p: IPoint, tol: f32) -> Option<(i8, i8)> {
    if p.x < a.x - tol || p.x > b.x + tol || p.y < a.y - tol || p.y > b.y + tol {
        return None;
    }
    // The nearer edge, in a box so small that both are.
    let edge = |lo: f32, hi: f32, v: f32| match ((v - lo).abs(), (v - hi).abs()) {
        (l, h) if l <= tol && l <= h => -1,
        (_, h) if h <= tol => 1,
        _ => 0,
    };
    Some((edge(a.x, b.x, p.x), edge(a.y, b.y, p.y)))
}

/// The crop's box after a drag: `to` is where its corners would be if all of it moved.
fn dragged_crop((a, b): (IPoint, IPoint), edges: (i8, i8), to: (IPoint, IPoint), region: captare_core::Rect) -> (IPoint, IPoint) {
    let axis = |lo: f32, hi: f32, edge: i8, to_lo: f32, to_hi: f32, min: f32, max: f32| match (edges, edge) {
        ((0, 0), _) => {
            let lo2 = to_lo.clamp(min, (max - (hi - lo)).max(min));
            (lo2, lo2 + hi - lo)
        }
        (_, -1) => (to_lo.clamp(min, hi - 4.0), hi),
        (_, 1) => (lo, to_hi.clamp(lo + 4.0, max)),
        _ => (lo, hi),
    };
    let (x0, x1) = axis(a.x, b.x, edges.0, to.0.x, to.1.x, region.x as f32, region.right() as f32);
    let (y0, y1) = axis(a.y, b.y, edges.1, to.0.y, to.1.y, region.y as f32, region.bottom() as f32);
    (IPoint::new(x0.round(), y0.round()), IPoint::new(x1.round(), y1.round()))
}

/// Give `tool` the key `k`; the tool that had it gets this one's. False: not a key for this.
fn set_key(keys: &mut std::collections::BTreeMap<String, String>, tool: Tool, k: &str) -> bool {
    let mut chars = k.chars();
    // 0 and 1 are for zooming.
    if !matches!((chars.next(), chars.next()), (Some(c), None) if c.is_alphabetic() || ('2'..='9').contains(&c)) {
        return false;
    }
    let old = tool.key_in(keys).to_string();
    if let Some(other) = Tool::by_key_in(k, keys) {
        keys.insert(other.key().into(), old);
    }
    keys.insert(tool.key().into(), k.into());
    keys.retain(|usual, now| usual != now);
    true
}

/// A selection box from `start` to `end` (image px) so small on the screen at `zoom` that it
/// was a click, not a drag.
fn marquee_is_click(start: IPoint, end: IPoint, zoom: f32) -> bool {
    (end.x - start.x).abs() * zoom < 3.0 && (end.y - start.y).abs() * zoom < 3.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wheel_zoom_keeps_the_point_under_the_pointer() {
        let (centre, pan, z) = ((400.0, 300.0), (30.0, -20.0), 1.0);
        let at = (600.0, 100.0);
        // The image point under `at`, relative to the image centre on the screen.
        let image_point = |pan: (f32, f32), z: f32| ((at.0 - centre.0 - pan.0) / z, (at.1 - centre.1 - pan.1) / z);
        let before = image_point(pan, z);
        let after = image_point(pan_keeping(at, centre, pan, 2.0), z * 2.0);
        assert!((before.0 - after.0).abs() < 1e-3 && (before.1 - after.1).abs() < 1e-3, "{before:?} {after:?}");
        assert_eq!(pan_keeping(at, centre, pan, 1.0), pan);
    }

    #[test]
    fn crop_boxes_stay_in_the_visible_part() {
        let p = |x, y| IPoint::new(x, y);
        let region = captare_core::Rect::new(100, 50, 200, 100);
        assert_eq!(box_in(p(0.0, 0.0), p(500.0, 500.0), region), (100.0, 50.0, 300.0, 150.0));
        assert_eq!(box_in(p(250.0, 120.0), p(150.0, 60.0), region), (150.0, 60.0, 250.0, 120.0));
    }

    #[test]
    fn a_crop_is_adjusted_before_it_is_applied() {
        let p = |x, y| IPoint::new(x, y);
        let b = (p(20.0, 20.0), p(80.0, 60.0));
        let region = captare_core::Rect::new(0, 0, 100, 100);
        assert_eq!(crop_grip(b, p(50.0, 40.0), 4.0), Some((0, 0)));
        assert_eq!(crop_grip(b, p(18.0, 40.0), 4.0), Some((-1, 0)));
        assert_eq!(crop_grip(b, p(82.0, 61.0), 4.0), Some((1, 1)));
        assert_eq!(crop_grip(b, p(5.0, 40.0), 4.0), None);
        let drag = |e, dx: f32, dy: f32| dragged_crop(b, e, (p(20.0 + dx, 20.0 + dy), p(80.0 + dx, 60.0 + dy)), region);
        assert_eq!(drag((0, 0), 10.0, -5.0), (p(30.0, 15.0), p(90.0, 55.0)));
        assert_eq!(drag((0, 0), 500.0, 500.0), (p(40.0, 60.0), p(100.0, 100.0)), "kept inside, its size kept");
        assert_eq!(drag((1, 0), -10.0, 30.0), (p(20.0, 20.0), p(70.0, 60.0)));
        assert_eq!(drag((-1, -1), 500.0, -500.0), (p(76.0, 0.0), p(80.0, 60.0)));
    }

    #[test]
    fn own_shortcuts() {
        let mut keys = std::collections::BTreeMap::new();
        assert!(set_key(&mut keys, Tool::Crop, "r"));
        // The rectangle had it: the two are swapped, and no key is left without a tool.
        assert_eq!((Tool::by_key_in("r", &keys), Tool::by_key_in("c", &keys)), (Some(Tool::Crop), Some(Tool::Rectangle)));
        assert!(set_key(&mut keys, Tool::Crop, "3"));
        assert_eq!((Tool::by_key_in("3", &keys), Tool::by_key_in("r", &keys)), (Some(Tool::Crop), None));
        for k in ["0", "1", "enter", "f5", " ", "+"] {
            assert!(!set_key(&mut keys, Tool::Crop, k), "{k}");
        }
        assert!(set_key(&mut keys, Tool::Rectangle, "r") && set_key(&mut keys, Tool::Crop, "c"));
        assert!(keys.is_empty(), "back to the usual ones: {keys:?}");
    }

    #[test]
    fn a_click_is_no_selection_box() {
        let p = |x, y| IPoint::new(x, y);
        assert!(marquee_is_click(p(10.0, 10.0), p(10.0, 10.0), 1.0));
        assert!(marquee_is_click(p(10.0, 10.0), p(12.0, 11.0), 1.0));
        // The same image distance is a drag when zoomed in, a click when zoomed out.
        assert!(!marquee_is_click(p(10.0, 10.0), p(12.0, 10.0), 4.0));
        assert!(marquee_is_click(p(10.0, 10.0), p(30.0, 30.0), 0.1));
        assert!(!marquee_is_click(p(10.0, 10.0), p(10.0, 40.0), 1.0));
    }
}
