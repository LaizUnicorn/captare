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
            .child(icon_button("pin", tr("Pin to Screen (Ctrl+Shift+P)"), theme).on_click(cx.listener(|e, _, _, cx| e.action_pin(cx))))
            .child(icon_button("file", tr("Print (Ctrl+P)"), theme).on_click(cx.listener(|e, _, _, cx| e.action_print(cx))))
            .child(icon_button("upload", tr("Upload (Ctrl+U)"), theme).on_click(cx.listener(|e, _, w, cx| e.action_upload(w, cx))))
            .child(icon_button("save", tr("Save As… (Ctrl+Shift+S)"), theme).on_click(cx.listener(|e, _, w, cx| e.action_save_as(w, cx))))
            .child(div().w(px(8.0)))
            .child(
                crate::ui::widgets::button("done", "", ButtonKind::Primary, theme)
                    .flex_none()
                    .child(div().flex_none().child(icon("check", theme.accent_text, 16.0)))
                    .child(div().flex_none().whitespace_nowrap().child(if pipeline { tr("Continue") } else { tr("Save") }))
                    .tooltip(crate::ui::widgets::tooltip_text(if pipeline { tr("Continue the Task (Enter or Space)") } else { tr("Save (Ctrl+S)") }))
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
            .child(div().flex_none().font_family("monospace").child(parts.join("   ")))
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
        let rendered = self.rendered.clone();
        let accent = theme.accent;

        // Screen points of a shape for `paint_preview`: its path, or its start and end.
        let screen_points = |s: &Shape| -> Vec<gpui::Point<Pixels>> {
            match &s.kind {
                ShapeKind::Freehand { points } | ShapeKind::FreehandArrow { points } | ShapeKind::Highlighter { points } => {
                    points.iter().map(|p| self.to_screen(*p, zoom)).collect()
                }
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
        // Fallback (until the first patch arrives): cheap vector outline.
        let mut fallback: Vec<(Shape, Vec<gpui::Point<Pixels>>)> = Vec::new();
        if !has_patch {
            match &self.drag {
                Some(Drag::Draw { shape, .. }) => fallback.push((shape.clone(), screen_points(shape))),
                Some(Drag::Move { moved: true, .. }) | Some(Drag::Handle { .. }) => {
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
                            let _ = window.paint_image(bounds, img_rect, Default::default(), 0.0, img, 0, false);
                        }
                    }
                }
                for (s, pts) in &fallback {
                    paint_preview(window, s, pts, zoom, accent);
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
                    let img = cx.background_spawn(async move { captare_image::encode::open(&path) }).await;
                    let _ = this.update(cx, |e, cx| match img {
                        Ok(img) => e.insert_image(&img, Some(at), false, cx),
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
                    let f = if f32::from(d.y) > 0.0 { 1.1 } else { 0.9 };
                    e.zoom_by(f, w);
                } else if ev.modifiers.shift {
                    e.pan.0 += f32::from(d.y);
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

        let canvas_host = if let Some((_, at, state)) = &self.text_edit {
            let p = self.to_screen(*at, zoom);
            let origin = self.canvas.origin;
            let st = self.style();
            let fs = (st.font_size * zoom).max(10.0);
            canvas_host.child(
                div().absolute().left(p.x - origin.x).top(p.y - origin.y).min_w(px(160.0)).child(
                    text_area("editor-text")
                        .state(state.downgrade())
                        .placeholder(tr("Type text · Ctrl+Enter to finish"))
                        .placeholder_color(theme.text_muted)
                        .caret_color(crate::ui::widgets::hsla(theme.accent))
                        .min_w(px(160.0))
                        .px_2()
                        .py_1()
                        .text_size(px(fs))
                        .text_color(from_core(if self.tool == Tool::Balloon { CRgba::BLACK } else { st.stroke }))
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
            .child(props)
            .child(div().flex().flex_1().min_h_0().child(self.toolbar(&theme, cx)).child(canvas_host))
            .child(self.status_bar(zoom, &theme));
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
        ShapeKind::Line | ShapeKind::Arrow { .. } => {
            stroke(window, pts, col, w);
            if matches!(s.kind, ShapeKind::Arrow { .. }) && pts.len() == 2 {
                let (a, b) = (pts[0], pts[1]);
                let ang = f32::from(b.y - a.y).atan2(f32::from(b.x - a.x));
                let len = (f32::from(w) * 4.0).max(12.0);
                let l = point(b.x - px(len * (ang - 0.45).cos()), b.y - px(len * (ang - 0.45).sin()));
                let r = point(b.x - px(len * (ang + 0.45).cos()), b.y - px(len * (ang + 0.45).sin()));
                let mut pb = PathBuilder::fill();
                pb.move_to(b);
                pb.line_to(l);
                pb.line_to(r);
                pb.close();
                if let Ok(path) = pb.build() {
                    window.paint_path(path, col);
                }
            }
        }
        ShapeKind::Ellipse if pts.len() == 2 => {
            let b = Bounds::from_corners(point(pts[0].x.min(pts[1].x), pts[0].y.min(pts[1].y)), point(pts[0].x.max(pts[1].x), pts[0].y.max(pts[1].y)));
            let (cx0, cy0) = (f32::from(b.center().x), f32::from(b.center().y));
            let (rx, ry) = (f32::from(b.size.width) / 2.0, f32::from(b.size.height) / 2.0);
            let ring: Vec<_> = (0..=48)
                .map(|i| {
                    let t = i as f32 / 48.0 * std::f32::consts::TAU;
                    point(px(cx0 + rx * t.cos()), px(cy0 + ry * t.sin()))
                })
                .collect();
            stroke(window, &ring, col, w);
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
                ShapeKind::Highlight => window.paint_quad(fill(b, gpui::Rgba::new(1.0, 0.92, 0.23, 0.4))),
                _ => window.paint_quad(crate::ui::widgets::outline(b, accent, gpui::BorderStyle::Dashed).border_widths(px(1.5))),
            }
        }
        _ => {}
    }
}
