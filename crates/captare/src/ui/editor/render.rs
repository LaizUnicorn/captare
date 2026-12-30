//! Rendering of the editor window: header, options bar, canvas (composite, live
//! preview patch, selection, grid) and status bar.

use super::*;

impl Editor {
    fn header(&self, zoom: f32, window: &Window, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let pipeline = matches!(self.mode, EditorMode::Pipeline);
        // In a narrow window the menu buttons show only their icon (name in the tooltip),
        // so translated labels never get squeezed to "…".
        let compact = f32::from(window.viewport_size().width) < 1000.0;
        let menu_button = |id: &'static str, ic: &'static str, label: &'static str, m: Menu, cx: &mut Context<Self>| {
            crate::ui::widgets::button(id, "", ButtonKind::Ghost, theme)
                .flex_none()
                .child(div().flex_none().child(icon(ic, theme.text, 16.0)))
                .when(!compact, |b| b.child(div().flex_none().whitespace_nowrap().child(label)))
                .when(compact, |b| b.tooltip(crate::ui::widgets::tooltip_text(label)))
                .child(div().flex_none().child(icon("chevron-down", theme.text_muted, 12.0)))
                .on_click(cx.listener(move |e, _, _, cx| {
                e.finish_text(cx);
                e.menu = if e.menu == Some(m) { None } else { Some(m) };
                cx.notify();
            }))
        };
        let sep = || div().w(px(1.0)).h(px(24.0)).mx_1().bg(theme.border);
        // A narrow window leaves out what the menus, the wheel and the keyboard also do, so
        // that Save and the window buttons always fit.
        let width = f32::from(window.viewport_size().width);
        let (all, zooms, undo) = (width >= 1120.0, width >= 930.0, width >= 770.0);
        // Client-side decorations: this bar is the title bar (the free space moves the
        // window; the window buttons go at its ends).
        let (tl, tr_) = crate::ui::csd::top_radii(window);
        let left_controls = crate::ui::csd::controls(crate::ui::csd::Side::Left, window, cx);
        let right_controls = crate::ui::csd::controls(crate::ui::csd::Side::Right, window, cx);
        div()
            .flex()
            .items_center()
            .gap_1()
            .px_2()
            .h(px(48.0))
            .bg(theme.bg)
            .rounded_tl(tl)
            .rounded_tr(tr_)
            .border_b_1()
            .border_color(theme.border)
            .children(left_controls.map(|c| c.pl_0()))
            .child(menu_button("edit-menu", "edit", tr("Edit"), Menu::Edit, cx))
            .child(menu_button("image-menu", "image", tr("Image"), Menu::Image, cx))
            .when(undo, |d| {
                d.child(sep()).child(icon_button("undo", tr("Undo (Ctrl+Z)"), theme).on_click(cx.listener(|e, _, _, cx| e.undo_(cx))))
                .child(icon_button("redo", tr("Redo (Ctrl+Y)"), theme).on_click(cx.listener(|e, _, _, cx| e.redo(cx))))
            })
            .when(all, |d| {
                d.child(icon_button("trash", tr("Delete (Del)"), theme).on_click(cx.listener(|e, _, _, cx| e.delete_selected(cx))))
                .child(icon_button("combine", tr("Duplicate (Ctrl+D)"), theme).on_click(cx.listener(|e, _, _, cx| e.duplicate(cx))))
                .child(icon_button("to-front", tr("Bring to Front (Home)"), theme).on_click(cx.listener(|e, _, _, cx| e.reorder(super::selection::Order::Top, cx))))
                .child(icon_button("to-back", tr("Send to Back (End)"), theme).on_click(cx.listener(|e, _, _, cx| e.reorder(super::selection::Order::Bottom, cx))))
            })
            .when(zooms, |d| {
                d.child(sep()).child(icon_button("zoom-out", tr("Zoom Out (-)"), theme).on_click(cx.listener(|e, _, w, cx| {
                    e.zoom_by(0.8, w);
                    cx.notify();
                })))
                .child(
                    div()
                        .id("zoom-actual")
                        .w(px(52.0))
                        .text_center()
                        .text_xs()
                        .text_color(theme.text_muted)
                        .cursor_pointer()
                        .tooltip(crate::ui::widgets::tooltip_text(tr("Actual Size (Ctrl+1)")))
                        .child(format!("{:.0}%", zoom * window.scale_factor() * 100.0))
                        .on_click(cx.listener(|e, _, w, cx| {
                            e.zoom_actual(w);
                            cx.notify();
                        })),
                )
                .child(icon_button("zoom-in", tr("Zoom In (+)"), theme).on_click(cx.listener(|e, _, w, cx| {
                    e.zoom_by(1.25, w);
                    cx.notify();
                })))
                .child(icon_button("fit", tr("Fit to Window (0)"), theme).on_click(cx.listener(|e, _, _, cx| {
                    e.zoom_fit();
                    cx.notify();
                })))
            })
            .when(all, |d| {
                d.child(tool_button("grid", tr("Show Grid"), self.prefs.show_grid, theme).on_click(cx.listener(|e, _, _, cx| {
                    e.prefs.show_grid = !e.prefs.show_grid;
                    cx.notify();
                })))
            })
            .child(crate::ui::csd::drag_area("editor-drag", window).flex_1().h_full())
            .child(menu_button("options-menu", "settings", tr("Options"), Menu::Options, cx))
            .child(sep())
            .child(icon_button("copy", tr("Copy Image (Ctrl+Shift+C)"), theme).on_click(cx.listener(|e, _, _, cx| e.action_copy(cx))))
            .child(icon_button("pin", tr("Pin to Screen (Ctrl+Shift+P)"), theme).on_click(cx.listener(|e, _, w, cx| e.action_pin(w, cx))))
            .child(icon_button("file", tr("Print (Ctrl+P)"), theme).on_click(cx.listener(|e, _, _, cx| e.action_print(cx))))
            .child(icon_button("upload", tr("Upload (Ctrl+U)"), theme).when(crate::state::AppState::config(cx).upload.off(), |b| b.opacity(0.4)).on_click(cx.listener(|e, _, w, cx| e.action_upload(w, cx))))
            .child(icon_button("save", tr("Save As… (Ctrl+Shift+S)"), theme).on_click(cx.listener(|e, _, w, cx| e.action_save_as(w, cx))))
            .child(div().w(px(8.0)))
            .child(
                crate::ui::widgets::button("done", "", ButtonKind::Primary, theme)
                    .flex_none()
                    .child(div().flex_none().child(icon("check", theme.accent_text, 16.0)))
                    .child(div().flex_none().whitespace_nowrap().child(if pipeline { tr("Continue") } else { tr("Save") }))
                    .tooltip(crate::ui::widgets::tooltip_text(if pipeline { tr("Continue the Task (Enter or Space)") } else { tr("Save (Ctrl+S or Enter)") }))
                    .on_click(cx.listener(|e, _, w, cx| e.action_done(w, cx))),
            )
            .children(right_controls.map(|c| c.pr_0()))
    }

    fn status_bar(&self, zoom: f32, theme: &Theme) -> impl IntoElement + use<> {
        let (w, h) = self.doc.output_size();
        let mut parts: Vec<String> = vec![format!("{w} × {h} px")];
        if let Some(p) = self.hover {
            let (ox, oy) = self.view_origin();
            parts.push(format!("X: {}, Y: {}", (p.x - ox).floor() as i32, (p.y - oy).floor() as i32));
        }
        if !self.sel.is_empty() {
            parts.push(trn!("{n} Selected", "{n} Selected", self.sel.len()));
        }
        let _ = zoom;
        if self.prefs.show_fps && self.frames.len() >= 2 {
            let span = self.frames.back().zip(self.frames.front()).map(|(b, a)| b.duration_since(*a).as_secs_f32()).unwrap_or(0.0);
            if span > 0.0 {
                parts.push(format!("{:.0} FPS", (self.frames.len() - 1) as f32 / span));
            }
        }
        let hint = match self.mode {
            EditorMode::Pipeline => tr("Enter / Space: Continue · Esc: Cancel · Right-Click: Delete Shape · Middle-Drag: Pan"),
            _ => tr("Ctrl+S: Save · Esc: Close · Right-Click: Delete Shape · Middle-Drag: Pan · Ctrl+Wheel: Zoom"),
        };
        div()
            .flex()
            .items_center()
            .gap_3()
            .px_3()
            .h(px(26.0))
            .bg(theme.bg_alt)
            .border_t_1()
            .border_color(theme.border)
            .text_xs()
            .text_color(theme.text_muted)
            .child(div().flex_none().font_family(crate::theme::mono_font()).child(parts.join("   ")))
            .child(div().flex_1())
            .child(div().min_w_0().truncate().child(hint))
    }
}

impl Render for Editor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        for img in self.stale.drain(..) {
            let _ = window.drop_image(img);
        }
        if self.prefs.show_fps {
            let now = std::time::Instant::now();
            self.frames.push_back(now);
            while self.frames.len() > 60 || self.frames.front().is_some_and(|t| now.duration_since(*t).as_secs_f32() > 2.0) {
                self.frames.pop_front();
            }
        }
        let theme = Theme::get(cx).clone();
        let zoom = self.effective_zoom(window.scale_factor());
        self.last_zoom = zoom;
        let img_rect = self.image_rect(zoom);
        // The picture on the screen until the grown canvas is rendered.
        let pic_rect = match self.shown_at {
            Some([x, y, w, h]) => Bounds::new(point(img_rect.origin.x + px(x * zoom), img_rect.origin.y + px(y * zoom)), size(px(w * zoom), px(h * zoom))),
            None => img_rect,
        };
        // While a shape's text is edited, the image without that shape.
        let rendered = self.text_under.clone().or_else(|| self.rendered.clone());
        let accent = theme.accent;

        // Screen points of a shape for `paint_preview`: its path, or its start and end.
        let screen_points = |s: &Shape| -> Vec<gpui::Point<Pixels>> {
            match &s.kind {
                ShapeKind::Freehand { points } | ShapeKind::FreehandArrow { points } | ShapeKind::Highlighter { points } => {
                    points.iter().map(|p| self.to_screen(*p, zoom)).collect()
                }
                // Bent lines and arrows: points along the curve.
                ShapeKind::Line | ShapeKind::Arrow { .. } => s.line_points().iter().map(|p| self.to_screen(*p, zoom)).collect(),
                _ => vec![self.to_screen(s.start, zoom), self.to_screen(s.end, zoom)],
            }
        };
        // Exact live preview: background layer + patch of the edited shapes.
        let live = self.live.as_ref().and_then(|l| {
            let under = l.under_img.clone()?;
            let k = zoom / l.scale;
            let patch = l.patch.as_ref().map(|(r, img)| {
                let b = Bounds::new(point(img_rect.origin.x + px(r.x as f32 * k), img_rect.origin.y + px(r.y as f32 * k)), size(px(r.w as f32 * k), px(r.h as f32 * k)));
                (b, img.clone())
            });
            Some((under, patch))
        });
        let has_patch = live.as_ref().is_some_and(|l| l.1.is_some());
        // Fallback (until the first patch arrives): cheap vector outline. Once a patch is
        // there, the same shapes get only their live outline (see `paint_live_outline`).
        let mut fallback: Vec<(Shape, Vec<gpui::Point<Pixels>>)> = Vec::new();
        {
            match &self.drag {
                Some(Drag::Draw { shape, .. }) => fallback.push((shape.clone(), screen_points(shape))),
                Some(Drag::Move { moved: true, .. }) | Some(Drag::Handle { moved: true, .. }) => {
                    for &i in &self.sel {
                        if let Some(s) = self.doc.shapes.get(i) {
                            fallback.push((s.clone(), screen_points(s)));
                        }
                    }
                }
                _ => {}
            }
        }
        let crop_preview = match &self.drag {
            Some(Drag::Crop { start, end }) | Some(Drag::Clone { start, end }) | Some(Drag::CutOut { start, end }) => {
                Some((self.to_screen(*start, zoom), self.to_screen(*end, zoom), true))
            }
            Some(Drag::Marquee { start, end, .. }) => Some((self.to_screen(*start, zoom), self.to_screen(*end, zoom), false)),
            _ => None,
        };
        let crop_box = self.crop_box.map(|(a, b)| Bounds::from_corners(self.to_screen(a, zoom), self.to_screen(b, zoom)));
        let single = self.sel.len() == 1;
        // Each selected shape's outline and handles (`true`: the rotation handle).
        type Handles = Vec<(gpui::Point<Pixels>, bool)>;
        let selection: Vec<(Bounds<Pixels>, Handles)> = self
            .sel
            .iter()
            .filter_map(|&i| self.doc.shapes.get(i))
            .map(|s| {
                let b = s.bounds();
                let a = self.to_screen(IPoint { x: b.x as f32, y: b.y as f32 }, zoom);
                let z = self.to_screen(IPoint { x: b.right() as f32, y: b.bottom() as f32 }, zoom);
                let handles: Vec<_> = if single {
                    // The rotation handle first, marked so it is drawn filled.
                    s.rotate_handle(ROTATE_GAP / zoom)
                        .map(|p| (p, true))
                        .into_iter()
                        .chain(s.handles().into_iter().map(|(_, p)| (p, false)))
                        .map(|(p, r)| (self.to_screen(p, zoom), r))
                        .collect()
                } else {
                    Vec::new()
                };
                (Bounds::from_corners(a, z), handles)
            })
            .collect();
        let grid = self.prefs.show_grid.then(|| (self.prefs.grid_size.max(2) as f32 * zoom, with_alpha(accent, 0.22)));

        let checker = if theme.dark { (gpui::rgb(0x2a2d31), gpui::rgb(0x34383d)) } else { (gpui::rgb(0xe6e6e6), gpui::rgb(0xf5f5f5)) };
        let cursor = match self.tool {
            Tool::Select => CursorStyle::Arrow,
            t if t.is_text() => CursorStyle::IBeam,
            _ => CursorStyle::Crosshair,
        };

        let canvas_el = canvas(
            |bounds, _, _| bounds,
            move |bounds, _, window, _| {
                window.paint_quad(fill(bounds, checker.0));
                // Checkerboard under the image for transparency.
                let cell = 12.0;
                let r = img_rect.intersect(&bounds);
                if r.size.width > px(0.0) {
                    let mut y = f32::from(r.origin.y);
                    let mut row = 0;
                    while y < f32::from(r.origin.y + r.size.height) {
                        let mut x = f32::from(r.origin.x) + if row % 2 == 0 { 0.0 } else { cell };
                        while x < f32::from(r.origin.x + r.size.width) {
                            let q = Bounds::new(point(px(x), px(y)), size(px(cell), px(cell))).intersect(&r);
                            window.paint_quad(fill(q, checker.1));
                            x += cell * 2.0;
                        }
                        y += cell;
                        row += 1;
                    }
                }
                match &live {
                    Some((under, patch)) => {
                        let _ = window.paint_image(bounds, img_rect, Default::default(), 0.0, under.clone(), 0, false);
                        if let Some((b, img)) = patch {
                            let _ = window.paint_image(bounds, *b, Default::default(), 0.0, img.clone(), 0, false);
                        }
                    }
                    None => {
                        if let Some(img) = rendered.clone() {
                            let _ = window.paint_image(bounds, pic_rect, Default::default(), 0.0, img, 0, false);
                        }
                    }
                }
                for (s, pts) in &fallback {
                    if has_patch {
                        paint_live_outline(window, s, pts, zoom, accent);
                    } else {
                        paint_preview(window, s, pts, zoom, accent);
                    }
                }
                if let Some((step, color)) = grid
                    && step >= 4.0
                {
                    let r = img_rect.intersect(&bounds);
                    let mut x = f32::from(img_rect.origin.x);
                    while x <= f32::from(img_rect.origin.x + img_rect.size.width) {
                        if x >= f32::from(r.origin.x) {
                            window.paint_quad(fill(Bounds::new(point(px(x), r.origin.y), size(px(1.0), r.size.height)), color));
                        }
                        x += step;
                    }
                    let mut y = f32::from(img_rect.origin.y);
                    while y <= f32::from(img_rect.origin.y + img_rect.size.height) {
                        if y >= f32::from(r.origin.y) {
                            window.paint_quad(fill(Bounds::new(point(r.origin.x, px(y)), size(r.size.width, px(1.0))), color));
                        }
                        y += step;
                    }
                }
                if let Some((a, b, dim)) = crop_preview {
                    let r = Bounds::from_corners(point(a.x.min(b.x), a.y.min(b.y)), point(a.x.max(b.x), a.y.max(b.y)));
                    if dim {
                        window.paint_quad(fill(img_rect, gpui::Rgba::new(0.0, 0.0, 0.0, 0.45)));
                    } else {
                        window.paint_quad(fill(r, with_alpha(accent, 0.12)));
                    }
                    window.paint_quad(crate::ui::widgets::outline(r, accent, gpui::BorderStyle::Dashed));
                }
                if let Some(r) = crop_box {
                    // Dark where the image will be cut away.
                    let (i, shade) = (img_rect, gpui::Rgba::new(0.0, 0.0, 0.0, 0.5));
                    for cut in [
                        Bounds::from_corners(i.origin, point(i.right(), r.top())),
                        Bounds::from_corners(point(i.left(), r.bottom()), i.bottom_right()),
                        Bounds::from_corners(point(i.left(), r.top()), point(r.left(), r.bottom())),
                        Bounds::from_corners(point(r.right(), r.top()), point(i.right(), r.bottom())),
                    ] {
                        window.paint_quad(fill(cut, shade));
                    }
                    window.paint_quad(crate::ui::widgets::outline(r, accent, gpui::BorderStyle::Solid));
                    let c = r.center();
                    for at in [(r.left(), r.top()), (c.x, r.top()), (r.right(), r.top()), (r.left(), c.y), (r.right(), c.y), (r.left(), r.bottom()), (c.x, r.bottom()), (r.right(), r.bottom())] {
                        let hb = Bounds::centered_at(point(at.0, at.1), size(px(9.0), px(9.0)));
                        window.paint_quad(fill(hb, gpui::rgb(0xffffff)).corner_radii(px(2.0)).border_widths(px(1.5)).border_color(accent));
                    }
                }
                for (b, handles) in &selection {
                    window.paint_quad(crate::ui::widgets::outline(b.dilate(px(3.0)), with_alpha(accent, 0.9), gpui::BorderStyle::Dashed));
                    for (h, rotate) in handles {
                        if *rotate {
                            let hb = Bounds::centered_at(*h, size(px(11.0), px(11.0)));
                            window.paint_quad(fill(hb, accent).corner_radii(px(5.5)).border_widths(px(1.5)).border_color(gpui::rgb(0xffffff)));
                        } else {
                            let hb = Bounds::centered_at(*h, size(px(9.0), px(9.0)));
                            window.paint_quad(fill(hb, gpui::rgb(0xffffff)).corner_radii(px(4.5)).border_widths(px(1.5)).border_color(accent));
                        }
                    }
                }
            },
        )
        .size_full();

        let ent = cx.entity();
        let canvas_host = div()
            .id("editor-canvas")
            .on_drop(cx.listener(|e, paths: &gpui::ExternalPaths, w, cx| {
                let zoom = e.effective_zoom(w.scale_factor());
                let at = e.to_image(w.mouse_position(), zoom);
                let Some(path) = paths.paths().first().cloned() else {
                    return;
                };
                cx.spawn(async move |this, cx| {
                    let img = cx.background_spawn(async move { super::edit::Insert::new(&captare_image::encode::open(&path)?) }).await;
                    let _ = this.update(cx, |e, cx| match img {
                        Ok(img) => e.insert_image(img, Some(at), false, cx),
                        Err(err) => crate::pipeline::error(tr("Cannot insert image"), &err, cx),
                    });
                })
                .detach();
            }))
            .flex_1()
            .min_w_0()
            .relative()
            .overflow_hidden()
            .cursor(cursor)
            .on_mouse_down(MouseButton::Left, cx.listener(|e, ev: &MouseDownEvent, w, cx| e.on_down(ev, w, cx)))
            .on_mouse_down(MouseButton::Middle, cx.listener(|e, ev: &MouseDownEvent, w, cx| e.on_down(ev, w, cx)))
            .on_mouse_down(MouseButton::Right, cx.listener(|e, ev: &MouseDownEvent, w, cx| e.on_down(ev, w, cx)))
            .on_mouse_move(cx.listener(|e, ev: &MouseMoveEvent, w, cx| e.on_move(ev, w, cx)))
            .on_mouse_up(MouseButton::Left, cx.listener(|e, _: &MouseUpEvent, _, cx| e.end_drag(cx)))
            .on_mouse_up(MouseButton::Middle, cx.listener(|e, _: &MouseUpEvent, _, cx| e.end_drag(cx)))
            // Released over the toolbars or outside the window.
            .on_mouse_up_out(MouseButton::Left, cx.listener(|e, _: &MouseUpEvent, _, cx| e.end_drag(cx)))
            .on_mouse_up_out(MouseButton::Middle, cx.listener(|e, _: &MouseUpEvent, _, cx| e.end_drag(cx)))
            .on_scroll_wheel(cx.listener(|e, ev: &ScrollWheelEvent, w, cx| {
                let d = ev.delta.pixel_delta(px(20.0));
                if ev.modifiers.control || ev.modifiers.platform {
                    // Sideways or empty scrolls don't zoom; the point under the pointer
                    // stays put.
                    let dy = f32::from(d.y);
                    if dy == 0.0 {
                        return;
                    }
                    e.zoom_at(if dy > 0.0 { 1.1 } else { 0.9 }, ev.position, w);
                } else if ev.modifiers.shift {
                    // Shift+wheel arrives as a sideways scroll, except from a Mac
                    // touchpad.
                    let (dx, dy) = (f32::from(d.x), f32::from(d.y));
                    e.pan.0 += if dx.abs() > dy.abs() { dx } else { dy };
                } else {
                    e.pan.0 += f32::from(d.x);
                    e.pan.1 += f32::from(d.y);
                }
                cx.notify();
            }))
            .child(canvas_el)
            .child(
                // Measure the canvas each frame for coordinate mapping.
                canvas(
                    move |b, _, cx| {
                        ent.update(cx, |e, cx| {
                            if e.canvas != b {
                                e.canvas = b;
                                crate::ui::widgets::notify_after_draw(cx);
                            }
                        })
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            );

        let canvas_host = if let Some((index, at, state)) = &self.text_edit {
            let p = self.to_screen(*at, zoom);
            let origin = self.canvas.origin;
            // Typed in the look it will have: the edited shape's own style, else the
            // style a new one gets. (Shown upright even when the shape is turned.)
            let edited = index.and_then(|i| self.doc.shapes.get(i));
            let new_shape;
            let shown = match edited {
                Some(s) => s,
                None => {
                    let kind = if self.tool == Tool::Balloon {
                        ShapeKind::SpeechBalloon { text: String::new(), tail: *at }
                    } else {
                        ShapeKind::Text { text: String::new(), background: false, outline: false }
                    };
                    new_shape = Shape::new(kind, *at, *at, self.style().clone());
                    &new_shape
                }
            };
            let st = &shown.style;
            let fs = (st.font_size * zoom).max(10.0);
            // A balloon's text wraps inside it: the box is as wide as the balloon.
            let min_w = match &shown.kind {
                ShapeKind::SpeechBalloon { .. } if edited.is_some() => px(((shown.end.x - shown.start.x).abs() * zoom).max(160.0)),
                _ => px(160.0),
            };
            let family = st.font_family.clone();
            let text_inset = if matches!(shown.kind, ShapeKind::Text { .. }) { (px(9.0), px(5.0)) } else { (px(0.0), px(0.0)) };
            canvas_host.child(
                // A text's field is moved up-left by its padding and border (8 + 1, 4 + 1),
                // so the typed text sits where it is drawn (as in the capture overlay).
                div().absolute().left(p.x - origin.x - text_inset.0).top(p.y - origin.y - text_inset.1).min_w(min_w).child(
                    text_area("editor-text")
                        .state(state.downgrade())
                        .placeholder(tr("Type text · Ctrl+Enter to finish"))
                        .placeholder_color(theme.text_muted)
                        .caret_color(crate::ui::widgets::hsla(theme.accent))
                        .min_w(min_w)
                        .px_2()
                        .py_1()
                        .text_size(px(fs))
                        .text_color(from_core(shown.text_color()))
                        // The generic "sans-serif" keeps the theme's font; "monospace" uses the platform face.
                        .when(family != "sans-serif" && !family.is_empty(), |t| t.font_family(if family == "monospace" { crate::theme::mono_font().to_string() } else { family }))
                        .when(st.bold, |t| t.font_weight(gpui::FontWeight::BOLD))
                        .when(st.italic, |t| t.italic())
                        .bg(with_alpha(theme.surface, 0.85))
                        .border_1()
                        .border_color(theme.accent)
                        .rounded_md(),
                ),
            )
        } else {
            canvas_host
        };

        let header = self.header(zoom, window, &theme, cx);
        let props = self.props(&theme, cx);
        let menu: Option<gpui::AnyElement> = match self.menu {
            Some(Menu::Edit) => Some(self.edit_menu(&theme, cx).into_any_element()),
            Some(Menu::Image) => Some(self.image_menu(&theme, cx).into_any_element()),
            Some(Menu::Options) => Some(self.options_menu(&theme, cx).into_any_element()),
            Some(Menu::Color) => Some(self.color_menu(&theme, window, cx).into_any_element()),
            Some(Menu::Font) => Some(self.font_menu(&theme, cx).into_any_element()),
            Some(Menu::Shadow) => Some(self.shadow_menu(&theme, cx).into_any_element()),
            Some(Menu::Emoji(at)) => Some(self.emoji_menu(at, &theme, cx).into_any_element()),
            Some(Menu::Dialog(d)) => Some(self.dialog(d, &theme, window, cx).into_any_element()),
            None => None,
        };
        if self.prefs.show_fps {
            // Keep frames coming so the readout is live.
            window.request_animation_frame();
        }
        let bg_panel = self.show_bg_panel.then(|| {
            const GRADS: &[(u32, u32)] = &[
                (0x6366f1, 0xec4899),
                (0x0ea5e9, 0x22c55e),
                (0xf97316, 0xef4444),
                (0x1e293b, 0x475569),
                (0x8b5cf6, 0x06b6d4),
                (0xf59e0b, 0xd946ef),
            ];
            let rgb = |h: u32| CRgba([(h >> 16) as u8, (h >> 8) as u8, h as u8, 255]);
            let (from, to) = GRADS[self.bg_preset.min(GRADS.len() - 1)];
            let (pad, radius, shadow) = (self.bg_pad, self.bg_radius, self.bg_shadow);
            let swatches = div().flex().flex_wrap().gap_1p5().children(GRADS.iter().enumerate().map(|(i, &(a, _))| {
                color_swatch(gpui::ElementId::Name(format!("bg-grad-{i}").into()), gpui::rgb(a), 20.0, i == self.bg_preset, if i == self.bg_preset { theme.accent } else { theme.border })
                    .cursor_pointer()
                    .on_click(cx.listener(move |e, _, _, cx| {
                        e.bg_preset = i;
                        cx.notify();
                    }))
            }));
            div()
                .w(px(230.0))
                .flex_none()
                .flex()
                .flex_col()
                .gap_3()
                .p_3()
                .border_l_1()
                .border_color(theme.border)
                .bg(theme.bg_alt)
                .child(div().flex().items_center().justify_between().child(div().text_sm().font_weight(gpui::FontWeight::SEMIBOLD).child(tr("Background"))).child(icon_button("close", tr("Close"), &theme).size(px(24.0)).on_click(cx.listener(|e, _, _, cx| {
                    e.show_bg_panel = false;
                    cx.notify();
                }))))
                .child(div().flex().flex_col().gap_1().child(div().text_xs().text_color(theme.text_muted).child(tr("Gradient"))).child(swatches))
                .child(div().flex().items_center().justify_between().text_xs().child(tr("Padding")).child(crate::ui::widgets::stepper("bg-pad", format!("{pad} px"), 56.0, true, &theme, cx, |e: &mut Editor, d, shift, cx| {
                    e.bg_pad = (e.bg_pad as i64 + d * if shift { 16 } else { 8 }).clamp(0, 256) as u32;
                    cx.notify();
                })))
                .child(div().flex().items_center().justify_between().text_xs().child(tr("Corner Radius")).child(crate::ui::widgets::stepper("bg-rad", format!("{radius} px"), 56.0, true, &theme, cx, |e: &mut Editor, d, shift, cx| {
                    e.bg_radius = (e.bg_radius as i64 + d * if shift { 8 } else { 2 }).clamp(0, 128) as u32;
                    cx.notify();
                })))
                .child(div().flex().items_center().justify_between().text_xs().child(tr("Shadow")).child(crate::ui::widgets::stepper("bg-shd", format!("{shadow:.0} px"), 56.0, true, &theme, cx, |e: &mut Editor, d, shift, cx| {
                    e.bg_shadow = (e.bg_shadow + d as f32 * if shift { 8.0 } else { 4.0 }).clamp(0.0, 64.0);
                    cx.notify();
                })))
                .child(crate::ui::widgets::button("bg-apply", tr("Apply Background"), ButtonKind::Primary, &theme).on_click(cx.listener(move |e, _, _, cx| {
                    e.apply_image_op(ImageOp::BgShowcase { pad, radius, shadow, from: rgb(from), to: rgb(to) }, cx);
                })))
        });
        let root = div()
            .id("editor")
            .relative()
            .track_focus(&self.focus)
            .key_context("CaptareEditor")
            .on_key_down(cx.listener(|e, ev: &KeyDownEvent, w, cx| e.on_key(ev, w, cx)))
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.bg)
            .text_color(theme.text)
            .map(|d| crate::ui::widgets::ThemeFont::theme_font(d, &theme))
            .child(header)
            .when(self.show_toolbars, |d| d.child(props))
            .child(div().flex().flex_1().min_h_0().when(self.show_toolbars, |d| d.child(self.toolbar(&theme, cx))).child(canvas_host).children(bg_panel))
            .when(self.show_toolbars, |d| d.child(self.status_bar(zoom, &theme)));
        crate::ui::csd::bare(root.children(menu), window, cx)
    }
}

/// Draw a shape outline live (cheap approximation of the final render).
pub(crate) fn paint_preview(window: &mut Window, s: &Shape, pts: &[gpui::Point<Pixels>], zoom: f32, accent: gpui::Rgba) {
    let col = from_core(s.style.stroke);
    let w = px((s.style.width * zoom).max(1.0));
    let stroke = |window: &mut Window, pts: &[gpui::Point<Pixels>], color: gpui::Rgba, width: Pixels| {
        if pts.len() < 2 {
            return;
        }
        let mut pb = PathBuilder::stroke(width);
        pb.move_to(pts[0]);
        for p in &pts[1..] {
            pb.line_to(*p);
        }
        if let Ok(path) = pb.build() {
            window.paint_path(path, color);
        }
    };
    match &s.kind {
        ShapeKind::Freehand { .. } => stroke(window, pts, col, w),
        ShapeKind::Highlighter { .. } => stroke(window, pts, with_alpha(col, 0.45), px((s.style.width * zoom).max(8.0))),
        ShapeKind::Line | ShapeKind::Arrow { .. } | ShapeKind::FreehandArrow { .. } => {
            stroke(window, pts, col, w);
            let (at_start, at_end) = match s.kind {
                ShapeKind::Arrow { head, .. } => (matches!(head, ArrowHead::Start | ArrowHead::Both), matches!(head, ArrowHead::End | ArrowHead::Both)),
                ShapeKind::FreehandArrow { .. } => (false, true),
                _ => (false, false),
            };
            // A head at each chosen end, pointing along the last stretch of the path.
            let head = |window: &mut Window, tip: gpui::Point<Pixels>, from: gpui::Point<Pixels>| {
                let ang = f32::from(tip.y - from.y).atan2(f32::from(tip.x - from.x));
                let len = (f32::from(w) * 4.0).max(12.0);
                let l = point(tip.x - px(len * (ang - 0.45).cos()), tip.y - px(len * (ang - 0.45).sin()));
                let r = point(tip.x - px(len * (ang + 0.45).cos()), tip.y - px(len * (ang + 0.45).sin()));
                let mut pb = PathBuilder::fill();
                pb.move_to(tip);
                pb.line_to(l);
                pb.line_to(r);
                pb.close();
                if let Ok(path) = pb.build() {
                    window.paint_path(path, col);
                }
            };
            // The point a few pixels back from an end, so a curve's head follows the curve.
            let back = |ends: Vec<gpui::Point<Pixels>>| {
                let tip = *ends.first()?;
                let from = ends.iter().find(|p| (f32::from(p.x - tip.x)).hypot(f32::from(p.y - tip.y)) >= 3.0).copied()?;
                Some((tip, from))
            };
            if at_end && let Some((tip, from)) = back(pts.iter().rev().copied().collect()) {
                head(window, tip, from);
            }
            if at_start && let Some((tip, from)) = back(pts.to_vec()) {
                head(window, tip, from);
            }
        }
        // Kinds whose drawn box isn't their start and end points: a box around them.
        ShapeKind::Text { .. } | ShapeKind::Step { .. } | ShapeKind::Cursor => outline_box(window, s, pts, zoom, accent),
        ShapeKind::Ellipse if pts.len() == 2 => {
            let b = Bounds::from_corners(point(pts[0].x.min(pts[1].x), pts[0].y.min(pts[1].y)), point(pts[0].x.max(pts[1].x), pts[0].y.max(pts[1].y)));
            let c = b.center();
            let (cx0, cy0) = (f32::from(c.x), f32::from(c.y));
            let (rx, ry) = (f32::from(b.size.width) / 2.0, f32::from(b.size.height) / 2.0);
            let rot = s.rot();
            let ring: Vec<_> = (0..=48)
                .map(|i| {
                    let t = i as f32 / 48.0 * std::f32::consts::TAU;
                    turn(point(px(cx0 + rx * t.cos()), px(cy0 + ry * t.sin())), c, rot)
                })
                .collect();
            stroke(window, &ring, col, w);
        }
        _ if pts.len() == 2 && s.rot() != 0.0 => {
            // A turned box: its corners, turned with it.
            let Some(corners) = s.box_corners() else {
                return outline_box(window, s, pts, zoom, accent);
            };
            let o = pts[0];
            let at = |p: IPoint| point(o.x + px((p.x - s.start.x) * zoom), o.y + px((p.y - s.start.y) * zoom));
            let mut ring: Vec<_> = corners.iter().map(|p| at(*p)).collect();
            ring.push(ring[0]);
            if matches!(s.kind, ShapeKind::Rectangle) {
                if s.style.fill.0[3] > 0 {
                    let mut pb = PathBuilder::fill();
                    pb.move_to(ring[0]);
                    for p in &ring[1..4] {
                        pb.line_to(*p);
                    }
                    pb.close();
                    if let Ok(path) = pb.build() {
                        window.paint_path(path, from_core(s.style.fill));
                    }
                }
                stroke(window, &ring, col, w);
            } else {
                stroke(window, &ring, accent, px(1.5));
            }
        }
        _ if pts.len() == 2 => {
            let b = Bounds::from_corners(point(pts[0].x.min(pts[1].x), pts[0].y.min(pts[1].y)), point(pts[0].x.max(pts[1].x), pts[0].y.max(pts[1].y)));
            match s.kind {
                ShapeKind::Rectangle => {
                    if s.style.fill.0[3] > 0 {
                        window.paint_quad(fill(b, from_core(s.style.fill)));
                    }
                    window.paint_quad(crate::ui::widgets::outline(b, col, gpui::BorderStyle::Solid).border_widths(w));
                }
                ShapeKind::Highlight => {
                    // In its own colour (it was always yellow, so another colour flipped
                    // between yellow and itself while drawing), see-through, with its edge.
                    window.paint_quad(fill(b, with_alpha(col, 0.4)));
                    window.paint_quad(crate::ui::widgets::outline(b, col, gpui::BorderStyle::Solid).border_widths(px(1.5)));
                }
                _ => window.paint_quad(crate::ui::widgets::outline(b, accent, gpui::BorderStyle::Dashed).border_widths(px(1.5))),
            }
        }
        _ => outline_box(window, s, pts, zoom, accent),
    }
}

/// While a shape is drawn, moved or reshaped, its exact patch can be a few frames behind
/// the pointer. Kinds whose look has no edge of their own (a highlight, a blur, a
/// pixelated area...) keep the outline of where they are now on top of it, so the box
/// always follows the pointer instead of only showing until the first patch.
pub(crate) fn paint_live_outline(window: &mut Window, s: &Shape, pts: &[gpui::Point<Pixels>], zoom: f32, accent: gpui::Rgba) {
    match s.kind {
        ShapeKind::Highlight if pts.len() == 2 && s.rot() == 0.0 => {
            let b = Bounds::from_corners(point(pts[0].x.min(pts[1].x), pts[0].y.min(pts[1].y)), point(pts[0].x.max(pts[1].x), pts[0].y.max(pts[1].y)));
            window.paint_quad(crate::ui::widgets::outline(b, from_core(s.style.stroke), gpui::BorderStyle::Solid).border_widths(px(1.5)));
        }
        ShapeKind::Highlight | ShapeKind::Blur | ShapeKind::Pixelate | ShapeKind::SmartEraser | ShapeKind::Magnify | ShapeKind::Spotlight => outline_box(window, s, pts, zoom, accent),
        _ => {}
    }
}

/// `p` turned by `deg` degrees around `c` (screen points; the same turn as the shapes').
fn turn(p: gpui::Point<Pixels>, c: gpui::Point<Pixels>, deg: f32) -> gpui::Point<Pixels> {
    if deg == 0.0 {
        return p;
    }
    let (sin, cos) = deg.to_radians().sin_cos();
    let (dx, dy) = (f32::from(p.x - c.x), f32::from(p.y - c.y));
    point(c.x + px(dx * cos - dy * sin), c.y + px(dx * sin + dy * cos))
}

/// A dashed box around the whole shape, for kinds the quick preview has no outline
/// for. `pts[0]` is where the shape's start point shows.
fn outline_box(window: &mut Window, s: &Shape, pts: &[gpui::Point<Pixels>], zoom: f32, accent: gpui::Rgba) {
    let Some(o) = pts.first().copied() else {
        return;
    };
    let r = s.bounds();
    let at = |x: f32, y: f32| point(o.x + px((x - s.start.x) * zoom), o.y + px((y - s.start.y) * zoom));
    let b = Bounds::from_corners(at(r.x as f32, r.y as f32), at(r.right() as f32, r.bottom() as f32));
    window.paint_quad(crate::ui::widgets::outline(b, accent, gpui::BorderStyle::Dashed).border_widths(px(1.5)));
}
