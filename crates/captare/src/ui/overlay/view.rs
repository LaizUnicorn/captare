//! One overlay surface per monitor: coordinate mapping and rendering.

use super::*;

impl OverlayView {
    pub(super) fn global(&self, p: Point<Pixels>) -> (f32, f32) {
        let k = self.units();
        (f32::from(p.x) * k + self.monitor.logical.x as f32, f32::from(p.y) * k + self.monitor.logical.y as f32)
    }

    /// Global units per pixel of this surface.
    fn units(&self) -> f32 {
        self.monitor.units_per_window_px() as f32
    }

    pub(super) fn local(&self, x: f32, y: f32) -> Point<Pixels> {
        let k = self.units();
        point(px((x - self.monitor.logical.x as f32) / k), px((y - self.monitor.logical.y as f32) / k))
    }

    pub(super) fn local_rect(&self, r: RectF) -> Bounds<Pixels> {
        Bounds::from_corners(self.local(r.x, r.y), self.local(r.x + r.w, r.y + r.h))
    }

    /// Local screen points of a shape for [`crate::ui::editor::paint_preview`].
    pub(super) fn preview_points(&self, s: &Shape) -> Vec<Point<Pixels>> {
        match &s.kind {
            ShapeKind::Freehand { points } | ShapeKind::FreehandArrow { points } | ShapeKind::Highlighter { points } => points.iter().map(|p| self.local(p.x, p.y)).collect(),
            // Bent lines and arrows: points along the curve.
            ShapeKind::Line | ShapeKind::Arrow { .. } => s.line_points().iter().map(|p| self.local(p.x, p.y)).collect(),
            _ => vec![self.local(s.start.x, s.start.y), self.local(s.end.x, s.end.y)],
        }
    }

    /// After an event: give keyboard focus back to the surface once no text field is open.
    pub(super) fn refocus(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.session.read(cx).text_edit.is_none() && !self.focus.is_focused(window) {
            self.focus.focus(window, cx);
        }
    }
}

impl Render for OverlayView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Free GPU memory of composites replaced since the last frame.
        let stale = self.session.update(cx, |s, _| s.layers.get_mut(self.index).map(|l| std::mem::take(&mut l.stale)).unwrap_or_default());
        for img in stale {
            let _ = window.drop_image(img);
        }
        let theme = Theme::get(cx).clone();
        // The fade starts with the second frame: the first one brings the screenshot to the
        // graphics card, which can take longer than the whole fade.
        let shown_at = if std::mem::replace(&mut self.drawn, true) { *self.shown_at.get_or_insert_with(std::time::Instant::now) } else { std::time::Instant::now() };
        let s = self.session.read(cx);
        if crate::debug_hooks::flag(crate::debug_hooks::OVERLAY_FRAMES) {
            static T0: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
            let t = T0.get_or_init(std::time::Instant::now).elapsed().as_secs_f64() * 1000.0;
            let wall = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
            eprintln!("overlay-frame mon={} t={t:.1} wall={wall:.3} active={} cursor={:.0},{:.0}", self.index, window.is_window_active(), s.cursor.0, s.cursor.1);
        }
        let accent = crate::theme::from_core(s.settings.border_color);
        // Animation: the dimming fades in on open and out on close; a capture flashes the
        // selection; the selection border's dashes crawl ("marching ants").
        let now = std::time::Instant::now();
        let since_open = now.duration_since(shown_at).as_secs_f32();
        let open_t = ease_out(since_open * 1000.0 / OPEN_FADE_MS as f32);
        let (close_t, flash) = match s.closed_at {
            Some((at, captured)) => {
                let ms = if captured { CAPTURE_FADE_MS } else { CANCEL_FADE_MS } as f32;
                (ease_out(now.duration_since(at).as_secs_f32() * 1000.0 / ms), captured)
            }
            None => (0.0, false),
        };
        let fade = open_t * (1.0 - close_t);
        let ants_phase = since_open * ANTS_SPEED;
        let dim = with_alpha(gpui::rgb(0x000000), if s.selection.is_some() && !s.settings.dim_all_except_selection { 0.0 } else { s.settings.dim_opacity * fade });
        let mode = s.mode;
        let selection = s.selection;
        let hovered = s.hovered_window.and_then(|i| s.windows.get(i)).map(|w| RectF::from_rect(w.logical));
        let cursor = s.cursor;
        let on_this_monitor = self.monitor.logical.contains(cursor.0.floor() as i32, cursor.1.floor() as i32);
        let dragging = s.drag.is_some() || s.adrag.is_some();
        let (ruler, edges) = (s.ruler, s.edges.filter(|_| s.ruler.is_none()));
        let annotate = s.annotate;
        let tool = s.tool;
        let drawing_tool = s.annotating() && tool != ATool::Select;
        let show_mag = mode != OverlayMode::Transparent
            && !s.closing
            && !drawing_tool
            && s.settings.show_magnifier
            && on_this_monitor
            && (mode == OverlayMode::ColorPicker || selection.is_none() || s.drag.is_some());
        // Crosshair only while choosing or dragging out a region, never once one is picked.
        // As in ShareX its lines run across every monitor, under the magnifier: each surface
        // draws the part of them over its monitor.
        let show_cross = mode != OverlayMode::Transparent
            && !s.closing
            && (s.settings.show_crosshair || s.settings.show_screen_crosshair || s.settings.show_center_crosshair)
            && s.layout.monitor_at(cursor.0.floor() as i32, cursor.1.floor() as i32).is_some()
            && mode != OverlayMode::Window
            && (selection.is_none() || matches!(s.drag, Some(Drag::New { .. })));
        let m = self.monitor.logical;
        let cross_h = show_cross && cursor.1 >= m.y as f32 && cursor.1 < (m.y + m.h) as f32;
        let cross_v = show_cross && cursor.0 >= m.x as f32 && cursor.0 < (m.x + m.w) as f32;
        let mag_px = s.settings.magnifier_pixels.clamp(5, 41) | 1;
        let mag_zoom = s.magnifier_zoom;
        let mag_circle = s.settings.magnifier_shape == captare_core::config::MagnifierShape::Circle;
        let mag_grid = s.settings.magnifier_grid;
        let mag_pixels: Vec<Option<[u8; 4]>> = if show_mag {
            let half = (mag_px / 2) as i32;
            // Sample at physical resolution around the cursor.
            let shot = s.shot_for(cursor.0, cursor.1);
            let (sx, sy) = shot.map(|sh| sh.monitor.scale_xy()).unwrap_or((1.0, 1.0));
            let mut v = Vec::with_capacity((mag_px * mag_px) as usize);
            for dy in -half..=half {
                for dx in -half..=half {
                    v.push(s.pixel_at(cursor.0 + dx as f32 / sx as f32, cursor.1 + dy as f32 / sy as f32));
                }
            }
            v
        } else {
            vec![]
        };
        let center_color = s.pixel_at(cursor.0, cursor.1);
        let size_label = s.size_label();
        let ruler_text = s.ruler_text();
        let show_toolbar = matches!(mode, OverlayMode::Region | OverlayMode::Ellipse) && s.settings.quick_annotate && selection.is_some() && !dragging && s.text_edit.is_none();
        // Only the monitor holding most of the selection shows its action bar (every
        // surface would otherwise draw one, clamped to its own edge).
        let bar_monitor = selection.and_then(|r| {
            let overlap = |m: &captare_core::Rect| {
                let w = ((m.x + m.w) as f32).min(r.x + r.w) - (m.x as f32).max(r.x);
                let h = ((m.y + m.h) as f32).min(r.y + r.h) - (m.y as f32).max(r.y);
                w.max(0.0) * h.max(0.0)
            };
            s.shots.iter().map(|sh| sh.monitor.logical).max_by(|a, b| overlap(a).total_cmp(&overlap(b)))
        });
        let show_toolbar = show_toolbar && bar_monitor.is_none_or(|m| m == self.monitor.logical);
        let show_info = s.settings.show_info;
        let hint = match mode {
            OverlayMode::Region | OverlayMode::Ellipse | OverlayMode::Select | OverlayMode::Transparent if !s.settings.snap_sizes.is_empty() => {
                tr("Drag to select · Shift: square · Alt: preset sizes · Click a window or screen · Enter to capture · Esc to cancel")
            }
            OverlayMode::Region | OverlayMode::Ellipse | OverlayMode::Select | OverlayMode::Transparent => tr("Drag to select · Shift: square · Click a window or screen · Enter to capture · Esc to cancel"),
            OverlayMode::Freehand => tr("Draw a shape around the area · Esc to cancel"),
            OverlayMode::Window => tr("Click a window to capture it · Esc to cancel"),
            OverlayMode::ColorPicker => tr("Click to pick a color · Arrows move by one pixel · Scroll to zoom · Esc to cancel"),
            OverlayMode::Ruler => tr("Point at something or drag to measure · Click holds · Ctrl+Wheel: color tolerance · Shift snaps angle · Ctrl+C copies · Esc to close"),
        };
        let first_monitor = s.shots.first().map(|m| m.monitor.name == self.monitor.name).unwrap_or(true);
        let cursor_monitor = s.layout.monitor_at(cursor.0.floor() as i32, cursor.1.floor() as i32).map(|m| m.name == self.monitor.name);
        let hint_here = s.pointer_known() && cursor_monitor.unwrap_or(first_monitor);
        let image = (mode != OverlayMode::Transparent).then(|| s.layers.get(self.index).map(|l| l.composite.clone().unwrap_or_else(|| l.original.clone()))).flatten();
        let mon = self.monitor.clone();
        // This surface's size, in its own pixels.
        let view = crate::ui::window::monitor_area(&mon).size;
        let preview_zoom = 1.0 / self.units();
        let sess = self.session.clone();

        // Annotation overlays in local coordinates.
        // The edited shape drawn exactly: a patch over the composite, in screenshot pixels.
        let shot_width = s.shots.get(self.index).map(|m| m.image.width()).unwrap_or(1).max(1) as f32;
        let patch = s.layers.get(self.index).and_then(|l| l.patch.clone());
        // The mouse cursor, when it has its own layer and is on.
        let mouse = s.cursor_layer_shown(self.index);
        let (cursor_on, cursor_live) = (s.cursor_on, s.cursor_layer.is_some());
        // Until the first patch arrives: a quick outline of the live geometry.
        // Over a patch, only the live outline (see `paint_live_outline`).
        let preview = s.live_shape().map(|sh| {
            let pts = self.preview_points(&sh);
            (sh, pts)
        });
        let outline_only = patch.is_some();
        if crate::debug_hooks::flag(crate::debug_hooks::OVERLAY_FRAMES) && s.live_shape().is_some() {
            let l = s.layers.get(self.index);
            eprintln!(
                "overlay-live mon={} patch={:?} outline={} patch_busy={} rendered={:?} generation={:?} busy={}",
                self.index,
                patch.as_ref().map(|(r, _)| (r.x, r.y, r.w, r.h)),
                preview.is_some(),
                l.map(|l| l.patch_busy).unwrap_or_default(),
                l.map(|l| l.rendered),
                l.map(|l| l.generation),
                l.map(|l| l.busy).unwrap_or_default()
            );
        }
        let clone_rect = match &s.adrag {
            Some(ADrag::Clone { start, end }) => Some(self.local_rect(RectF::from_points(*start, *end))),
            _ => None,
        };
        let editing_index = s.text_edit.as_ref().and_then(|t| t.index);
        let selected_shape = s.selected_shape.filter(|i| annotate && Some(*i) != editing_index).and_then(|i| s.shapes.get(i)).map(|sh| {
            let b = sh.bounds();
            let r = Bounds::from_corners(self.local(b.x as f32, b.y as f32), self.local(b.right() as f32, b.bottom() as f32));
            // `true`: the rotation handle, drawn filled.
            let rotate = s.rotation_handle_of(sh).map(|(p, _)| (p, true));
            let hs: Vec<_> = rotate.into_iter().chain(sh.handles().into_iter().map(|(_, p)| (p, false))).map(|(p, r)| (self.local(p.x, p.y), r)).collect();
            (r, hs)
        });
        let region_handles = !annotate || tool == ATool::Region;
        // Toolbar placement.
        let toolbar_here = annotate
            && !s.closing
            && match s.toolbar_pos {
                Some((x, y)) => s.layout.monitor_at(x as i32 + 20, y as i32 + 10).map(|m| m.name == self.monitor.name).unwrap_or(self.index == s.toolbar_monitor.unwrap_or(0)),
                None => s.pointer_known() && self.index == s.toolbar_monitor.or_else(|| s.shots.iter().position(|sh| sh.monitor.primary)).unwrap_or(0),
            };
        let toolbar_local = s.toolbar_pos.map(|(x, y)| self.local(x, y));
        let grabbing = s.toolbar_grab.is_some();
        let (color, width_level, font_level, strength_level) = s.shown_style();
        let tb_state = ToolbarState {
            tool,
            opts: s.options_tool().opts(),
            color,
            width_level,
            font_level,
            strength_level,
            can_undo: !s.history.is_empty(),
            can_redo: !s.future.is_empty(),
            has_selected: s.selected_shape.is_some(),
        };
        let text_edit =
            s.text_edit.as_ref().filter(|t| self.monitor.logical.contains(t.at.0.floor() as i32, t.at.1.floor() as i32)).map(|t| (self.local(t.at.0, t.at.1), t.state.clone(), t.balloon));
        // Typed in the colour it will be drawn in (a balloon's text is black or white).
        let text_style = match s.text_edit.as_ref().and_then(|t| t.index).and_then(|i| s.shapes.get(i)) {
            Some(sh) => (sh.text_color(), sh.style.font_size / self.units()),
            None => {
                let color = match s.text_edit.as_ref() {
                    Some(t) if t.balloon => s.new_shape(ShapeKind::SpeechBalloon { text: String::new(), tail: IPoint::new(t.at.0, t.at.1) }, IPoint::new(t.at.0, t.at.1)).text_color(),
                    _ => s.style.stroke,
                };
                (color, FONT_SIZES[s.font_level])
            }
        };
        let emoji_at = s.emoji_at.filter(|p| self.monitor.logical.contains(p.0.floor() as i32, p.1.floor() as i32)).map(|p| self.local(p.0, p.1));

        // Convert selection etc. to local coordinates.
        let sel_local = selection.map(|r| self.local_rect(r));
        let monitor_under = s.layout.monitor_at(cursor.0.floor() as i32, cursor.1.floor() as i32).map(|m| RectF::from_rect(m.logical));
        // Undimmed and bordered.
        let clear: Vec<_> = match mode {
            OverlayMode::ColorPicker | OverlayMode::Ruler => vec![],
            _ => shown_areas(selection, hovered, monitor_under, s.drag.is_some(), &s.extra).into_iter().map(|r| self.local_rect(r)).collect(),
        };
        let cur_local = self.local(cursor.0, cursor.1);
        let fading = open_t < 1.0 || (s.closed_at.is_some() && close_t < 1.0);
        // Only the surface whose monitor the box reaches has dashes to crawl: the others
        // draw once and wait for the next change.
        let ants = !s.closing && ants_here(clear.iter().copied(), Bounds::new(point(px(0.0), px(0.0)), view));
        let free_local: Vec<Point<Pixels>> = s.freehand.iter().map(|p| self.local(p.0, p.1)).collect();
        // The shapes inside the areas.
        let rounds: Vec<Vec<Point<Pixels>>> = s
            .extra
            .iter()
            .copied()
            .chain(selection.filter(|_| !s.whole))
            .filter_map(|r| session::outline(mode, r))
            .map(|shape| shape.into_iter().map(|p| self.local(p.0, p.1)).collect())
            .collect();
        let ruler_local = ruler.map(|(a, b)| (self.local(a.0, a.1), self.local(b.0, b.1)));
        let edges_local = edges.map(|e| [(e.left, e.at.1), (e.right, e.at.1), (e.at.0, e.top), (e.at.0, e.bottom)].map(|(x, y)| self.local(x, y)));
        let label_at = ruler_local.map(|(_, b)| b).or(edges.map(|e| self.local(e.at.0, e.at.1)));

        let closing = s.closing;
        let shapes_empty = s.shapes.is_empty();
        let region_cursor = if region_handles { s.region_cursor() } else { None };
        let cursor_style = match mode {
            _ if closing => CursorStyle::Arrow,
            OverlayMode::Window => CursorStyle::PointingHand,
            _ if s.toolbar_grab.is_some() => CursorStyle::ClosedHand,
            _ => match region_cursor {
                Some(c) => c,
                None if annotate && tool == ATool::Select => CursorStyle::Arrow,
                None if annotate && matches!(tool, ATool::Text | ATool::Balloon) => CursorStyle::IBeam,
                None => CursorStyle::Crosshair,
            },
        };
        // During a drag the pointer leaves this surface for the other monitors while this
        // surface still gets its moves (the press holds the pointer). gpui then finds no
        // element under it and shows the arrow: set the drag's pointer for the whole window.
        let drag_cursor = (s.dragging() && !closing).then_some(cursor_style);

        let mut root = div()
            .id(gpui::ElementId::Name(format!("overlay-{}", mon.name).into()))
            .track_focus(&self.focus)
            .size_full()
            .relative()
            .cursor(cursor_style)
            .map(|d| crate::ui::widgets::ThemeFont::theme_font(d, &theme))
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                this.session.update(cx, |s, cx| s.on_key(ev, cx));
                this.refocus(window, cx);
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                    let p = this.global(ev.position);
                    this.session.update(cx, |s, cx| s.on_down(p, ev.button, ev.modifiers, ev.click_count, window, cx));
                    this.refocus(window, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                    let p = this.global(ev.position);
                    this.session.update(cx, |s, cx| s.on_down(p, ev.button, ev.modifiers, ev.click_count, window, cx));
                    this.refocus(window, cx);
                }),
            )
            .map(|d| {
                // Those that can be given something to do.
                let others = [MouseButton::Middle, MouseButton::Navigate(gpui::NavigationDirection::Back), MouseButton::Navigate(gpui::NavigationDirection::Forward)];
                others.into_iter().fold(d, |d, b| {
                    d.on_mouse_down(
                        b,
                        cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                            let p = this.global(ev.position);
                            this.session.update(cx, |s, cx| s.on_down(p, ev.button, ev.modifiers, ev.click_count, window, cx));
                        }),
                    )
                })
            })
            // Moves and the release reach the surface the press was on even when the
            // pointer is over another monitor (Windows keeps the mouse there during a
            // drag), so they are taken wherever the pointer is.
            .on_mouse_move_all({
                let view = cx.entity().downgrade();
                move |ev: &MouseMoveEvent, phase, _, _, cx: &mut App| {
                    if phase != gpui::DispatchPhase::Bubble {
                        return;
                    }
                    let _ = view.update(cx, |this, cx| {
                        let p = this.global(ev.position);
                        this.session.update(cx, |s, cx| {
                            // A release that never arrived (it happened outside every
                            // surface, or the press lost its hold on the pointer): end
                            // the drag instead of carrying on with no button held. Only
                            // when no button is held: Wayland reports just the latest
                            // button, so a side or middle button pressed during the drag
                            // would otherwise end it.
                            if ev.pressed_button.is_none() && s.dragging() {
                                s.on_up(p, cx);
                            }
                            s.on_move(p, ev.modifiers, cx)
                        });
                    });
                }
            })
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseUpEvent, _, cx| {
                    let p = this.global(ev.position);
                    this.session.update(cx, |s, cx| s.release(p, ev.modifiers, cx));
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseUpEvent, _, cx| {
                    let p = this.global(ev.position);
                    this.session.update(cx, |s, cx| s.release(p, ev.modifiers, cx));
                }),
            )
            .on_scroll_wheel(cx.listener(|this, ev: &ScrollWheelEvent, _, cx| {
                this.session.update(cx, |s, cx| s.on_scroll(ev, cx));
            }))
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, _cx| {
                        if let Some(c) = drag_cursor {
                            window.set_window_cursor_style(c);
                        }
                        if let Some(image) = image.clone() {
                            let _ = window.paint_image(bounds, bounds, Default::default(), 0.0, image, 0, false);
                            let k = f32::from(bounds.size.width) / shot_width;
                            for (r, img) in patch.clone().into_iter().chain(mouse.clone()) {
                                let at = Bounds::new(bounds.origin + point(px(r.x as f32 * k), px(r.y as f32 * k)), size(px(r.w as f32 * k), px(r.h as f32 * k)));
                                let _ = window.paint_image(bounds, at, Default::default(), 0.0, img, 0, false);
                            }
                        }
                        // Everything else goes in a layer above the screenshot: within one
                        // layer gpui draws images after quads, which hid the dimming.
                        window.paint_layer(bounds, |window| {
                            // Dim everything except what a capture takes.
                            paint_dim(window, bounds, &clear, dim, mode == OverlayMode::Ruler);
                            if flash {
                                let a = 0.45 * (1.0 - close_t);
                                paint_flash(window, bounds, &clear, with_alpha(gpui::rgb(0xffffff), a));
                            }
                            if !closing {
                                // Just outside the area, but kept 2 px inside this monitor:
                                // a maximized window or a whole screen has its edges on
                                // the monitor's edges, and a border drawn past them was
                                // off-screen, so the hovered area showed no border at all
                                // (ShareX draws it inside the area for the same reason).
                                let inner = bounds.dilate(px(-2.0));
                                for r in &clear {
                                    let a = r.dilate(px(1.0)).intersect(&inner);
                                    if a.size.width > px(0.0) && a.size.height > px(0.0) {
                                        paint_marching_ants(window, a, ants_phase, accent);
                                    }
                                }
                            }
                            if let (Some(s), true, false) = (sel_local, region_handles, closing) {
                                paint_handles(window, s, accent);
                            }
                            if let Some((shape, pts)) = &preview {
                                if outline_only {
                                    crate::ui::editor::paint_live_outline(window, shape, pts, preview_zoom, accent);
                                } else {
                                    crate::ui::editor::paint_preview(window, shape, pts, preview_zoom, accent);
                                }
                            }
                            if let Some(r) = clone_rect {
                                window.paint_quad(crate::ui::widgets::outline(r, accent, gpui::BorderStyle::Dashed).border_widths(px(1.5)));
                            }
                            if let Some((b, hs)) = &selected_shape {
                                window.paint_quad(crate::ui::widgets::outline(b.dilate(px(3.0)), with_alpha(accent, 0.9), gpui::BorderStyle::Dashed));
                                for (h, rotate) in hs {
                                    let (d, inside, edge) = if *rotate { (11.0, accent, gpui::rgb(0xffffff)) } else { (9.0, gpui::rgb(0xffffff), accent) };
                                    let hb = Bounds::centered_at(*h, size(px(d), px(d)));
                                    window.paint_quad(fill(hb, inside).corner_radii(px(d / 2.0)).border_widths(px(1.5)).border_color(edge));
                                }
                            }
                            for round in rounds.iter().filter(|_| !closing) {
                                let mut pb = PathBuilder::stroke(px(1.5));
                                pb.move_to(round[0]);
                                round[1..].iter().for_each(|p| pb.line_to(*p));
                                pb.close();
                                if let Ok(path) = pb.build() {
                                    window.paint_path(path, accent);
                                }
                            }
                            if free_local.len() > 1 {
                                let mut pb = PathBuilder::stroke(px(2.0));
                                pb.move_to(free_local[0]);
                                for p in &free_local[1..] {
                                    pb.line_to(*p);
                                }
                                if let Ok(path) = pb.build() {
                                    window.paint_path(path, accent);
                                }
                            }
                            if let Some((a, b)) = ruler_local {
                                let mut pb = PathBuilder::stroke(px(2.0));
                                pb.move_to(a);
                                pb.line_to(b);
                                if let Ok(path) = pb.build() {
                                    window.paint_path(path, accent);
                                }
                                let r = Bounds::from_corners(point(a.x.min(b.x), a.y.min(b.y)), point(a.x.max(b.x), a.y.max(b.y)));
                                window.paint_quad(crate::ui::widgets::outline(r, with_alpha(accent, 0.6), gpui::BorderStyle::Dashed));
                                for p in [a, b] {
                                    window.paint_quad(fill(Bounds::centered_at(p, size(px(7.0), px(7.0))), accent).corner_radii(px(3.5)));
                                }
                            }
                            if let Some([l, r, t, b]) = edges_local {
                                let bar = |a: gpui::Point<Pixels>, b: gpui::Point<Pixels>| fill(Bounds::from_corners(a, b), accent);
                                let (one, cap) = (px(1.0), px(5.0));
                                window.paint_quad(bar(l, point(r.x, r.y + one)));
                                window.paint_quad(bar(t, point(b.x + one, b.y)));
                                for p in [l, r] {
                                    window.paint_quad(bar(point(p.x, p.y - cap), point(p.x + one, p.y + cap)));
                                }
                                for p in [t, b] {
                                    window.paint_quad(bar(point(p.x - cap, p.y), point(p.x + cap, p.y + one)));
                                }
                            }
                            let c = with_alpha(accent, 0.55);
                            if cross_h {
                                let y = px(f32::from(cur_local.y).floor());
                                window.paint_quad(fill(Bounds::new(point(bounds.origin.x, bounds.origin.y + y), size(bounds.size.width, px(1.0))), c));
                            }
                            if cross_v {
                                let x = px(f32::from(cur_local.x).floor());
                                window.paint_quad(fill(Bounds::new(point(bounds.origin.x + x, bounds.origin.y), size(px(1.0), bounds.size.height)), c));
                            }
                            if show_mag {
                                paint_magnifier(window, bounds, cur_local, &mag_pixels, mag_px, mag_zoom, accent, mag_circle, mag_grid);
                            }
                        });
                    },
                )
                .absolute()
                .size_full(),
            );

        // Labels.
        let label = |text: String| div().whitespace_nowrap().opacity(fade).px_2().py_1().rounded_md().bg(with_alpha(gpui::rgb(0x101214), 0.85)).text_color(gpui::rgb(0xffffff)).text_xs().child(text);
        if show_info {
            if let (Some(s), Some(text)) = (sel_local, size_label.clone()) {
                let y = if s.origin.y > px(28.0) { s.origin.y - px(26.0) } else { s.origin.y + px(4.0) };
                root = root.child(div().absolute().left(s.origin.x).top(y).child(label(text)));
            }
            if let (Some(text), Some(b)) = (ruler_text, label_at) {
                root = root.child(div().absolute().left(b.x + px(12.0)).top(b.y + px(12.0)).child(label(text)));
            }
            if on_this_monitor
                && !drawing_tool
                && mode != OverlayMode::Transparent
                && (mode == OverlayMode::ColorPicker || (selection.is_none() && !dragging))
                && let Some(c) = center_color
            {
                let (cx_i, cy_i) = (cursor.0.floor() as i32, cursor.1.floor() as i32);
                let text = if s.settings.use_custom_info_text && !s.settings.custom_info_text.trim().is_empty() {
                    let hex_upper = format!("#{:02X}{:02X}{:02X}", c[0], c[1], c[2]);
                    let hex_lower = format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2]);
                    s.settings
                        .custom_info_text
                        .replace("$x", &cx_i.to_string())
                        .replace("$y", &cy_i.to_string())
                        .replace("$r", &c[0].to_string())
                        .replace("$g", &c[1].to_string())
                        .replace("$b", &c[2].to_string())
                        .replace("$HEX", &hex_upper)
                        .replace("$hex", &hex_lower)
                        .replace("$n", "\n")
                } else {
                    format!("{cx_i}, {cy_i}  #{:02X}{:02X}{:02X}", c[0], c[1], c[2])
                };
                let mag_size = mag_px as f32 * mag_zoom as f32;
                let (lx, ly) = mag_origin(cur_local, mag_size, view);
                let swatch = div().size(px(10.0)).rounded_sm().bg(gpui::rgb(u32::from_be_bytes([0, c[0], c[1], c[2]])));
                root = root
                    .child(div().absolute().left(px(lx)).top(px(ly + if show_mag { mag_size + 6.0 } else { 20.0 })).child(label(text).flex().items_center().gap_1().child(swatch)));
            }
        }
        if hint_here && !dragging && selection.is_none() && !(annotate && !shapes_empty) {
            let top = match (toolbar_here, toolbar_local, self.tb_bounds) {
                (true, None, Some(b)) => f32::from(b.origin.y + b.size.height) + 10.0,
                (true, None, None) => 110.0,
                _ => 18.0,
            };
            root = root.child(
                div()
                    .absolute()
                    .top(px(top))
                    .w_full()
                    .flex()
                    .justify_center()
                    .px_4()
                    // Wraps on a narrow monitor instead of running past the edges.
                    .child(div().min_w_0().px_4().py_2().rounded_lg().bg(with_alpha(gpui::rgb(0x101214), 0.82)).text_color(gpui::rgb(0xe8e8e8)).text_sm().child(hint)),
            );
        }
        if show_toolbar && let Some(s) = sel_local {
            let tb_w = 10.0 * 34.0 + 12.0;
            let view_w: f32 = window.viewport_size().width.into();
            let view_h: f32 = window.viewport_size().height.into();
            let sx: f32 = s.origin.x.into();
            let sy: f32 = (s.origin.y + s.size.height).into();
            let x = (sx + f32::from(s.size.width) - tb_w).clamp(4.0, (view_w - tb_w - 4.0).max(4.0));
            let y = if sy + 48.0 < view_h { sy + 8.0 } else { (f32::from(s.origin.y) - 46.0).max(4.0) };
            let act = |icon: &'static str, tip: &'static str, a: QuickAction| {
                let sess = sess.clone();
                icon_button(icon, tip, &theme).on_click(move |_, _, cx| {
                    sess.update(cx, |s, cx| s.finish(a, cx));
                })
            };
            let sess2 = sess.clone();
            let sess3 = sess.clone();
            // Include Mouse Cursor: lit while on. Without a layer of its own the cursor of
            // this capture is as it was grabbed; the choice counts from the next one.
            let cursor_tip = if cursor_live { tr("Include Mouse Cursor") } else { tr("Include Mouse Cursor (from the next capture)") };
            let cursor_button = icon_button("cursor", cursor_tip, &theme)
                .when(cursor_on, |d| d.bg(with_alpha(theme.accent, 0.28)).border_1().border_color(theme.accent))
                .on_click(move |_, _, cx| {
                    sess3.update(cx, |s, cx| s.toggle_cursor(cx));
                });
            root = root.child(
                div()
                    .absolute()
                    .left(px(x))
                    .top(px(y))
                    .flex()
                    .gap_0p5()
                    .p_1()
                    .rounded_lg()
                    .bg(with_alpha(theme.bg, 0.96))
                    .border_1()
                    .border_color(theme.border)
                    .shadow_lg()
                    .cursor(CursorStyle::Arrow)
                    // A right click on the bar is not one on the screen behind it (that
                    // would drop the area or cancel), as on the annotation toolbar.
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                    .child(act("edit", tr("Annotate (Ctrl+E)"), QuickAction::Edit))
                    .child(cursor_button)
                    .child(act("copy", tr("Copy (Ctrl+C)"), QuickAction::Copy))
                    .child(act("save", tr("Save (Ctrl+S)"), QuickAction::Save))
                    .child(act("upload", tr("Upload (Ctrl+U)"), QuickAction::Upload))
                    .child(act("pin", tr("Pin to Screen (Ctrl+P)"), QuickAction::Pin))
                    .child(act("text", tr("Recognize Text"), QuickAction::Ocr))
                    .child(act("qr", tr("Scan QR Code"), QuickAction::Qr))
                    .child(act("check", tr("Capture (Enter)"), QuickAction::Default))
                    .child(icon_button("close", tr("Cancel (Esc)"), &theme).on_click(move |_, _, cx| {
                        sess2.update(cx, |s, cx| s.cancel(cx));
                    })),
            );
        }
        if let Some((p, state, balloon)) = text_edit {
            let (color, fs) = text_style;
            root = root.child(
                div().absolute().left(p.x - px(9.0)).top(p.y - px(5.0)).cursor(CursorStyle::IBeam).on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()).child(
                    text_area("overlay-text")
                        .state(state.downgrade())
                        .placeholder(if balloon { tr("Balloon text · Ctrl+Enter to finish") } else { tr("Type text · Ctrl+Enter to finish") })
                        .placeholder_color(theme.text_muted)
                        .caret_color(crate::ui::widgets::hsla(theme.accent))
                        .min_w(px(180.0))
                        .px_2()
                        .py_1()
                        .text_size(px(fs))
                        .text_color(from_core(color))
                        .bg(with_alpha(theme.surface, 0.85))
                        .border_1()
                        .border_color(theme.accent)
                        .rounded_md(),
                ),
            );
        }
        if let Some(p) = emoji_at {
            let w = crate::ui::emoji::width() + 16.0;
            let x = f32::from(p.x).min(f32::from(view.width) - w - 8.0).max(8.0);
            let y = f32::from(p.y).min(f32::from(view.height) - 330.0).max(8.0);
            let sess = sess.clone();
            let grid = crate::ui::emoji::picker("ann-emoji", &theme, cx, move |e, _, cx| {
                sess.update(cx, |s, cx| s.place_emoji(e, cx));
            });
            root = root.child(
                div()
                    .absolute()
                    .left(px(x))
                    .top(px(y))
                    .p_2()
                    .rounded_lg()
                    .bg(theme.bg)
                    .border_1()
                    .border_color(theme.border)
                    .shadow_lg()
                    .cursor(CursorStyle::Arrow)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(grid),
            );
        }
        if toolbar_here {
            let tb = self.annotation_toolbar(&tb_state, &theme, cx).on_mouse_up(
                MouseButton::Left,
                cx.listener(|_, _, window, cx| {
                    cx.defer_in(window, |this, window, cx| this.refocus(window, cx));
                }),
            );
            root = match toolbar_local {
                Some(p) => root.child(div().absolute().left(p.x).top(p.y).opacity(fade).child(tb)),
                None => root.child(div().absolute().top(px(12.0) - px(10.0 * (1.0 - open_t))).left_0().w_full().flex().justify_center().opacity(fade).child(tb)),
            };
        }
        // While the toolbar is dragged, the pointer is a closed hand everywhere (it can
        // leave the grip mid-drag); it opens again on release.
        if grabbing {
            root = root.child(div().absolute().inset_0().cursor(CursorStyle::ClosedHand));
        }
        // Keep redrawing while something moves: with every frame of the display for the fades
        // (a timer beside the display's own pace skips some), fewer frames for the slow crawl
        // of the dashes alone (same speed, pattern and direction); idle overlays draw nothing.
        if fading {
            window.request_animation_frame();
        } else if ants && !self.tick_pending {
            self.tick_pending = true;
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(std::time::Duration::from_millis(ANTS_FRAME_MS)).await;
                let _ = this.update(cx, |v, cx| {
                    v.tick_pending = false;
                    cx.notify();
                });
            })
            .detach();
        }
        root
    }
}

/// The areas a capture takes as things are, which the screen leaves clear of the dimming:
/// the selection, else the hovered window, then those set aside by Ctrl-drag. With neither,
/// `monitor` (the one under the pointer) is taken along with those, so it is shown too;
/// alone it gets no mark, nor while `dragging` out an area, or the whole screen would flash
/// at the start of every Ctrl-drag.
fn shown_areas(selection: Option<RectF>, hovered: Option<RectF>, monitor: Option<RectF>, dragging: bool, extra: &[RectF]) -> Vec<RectF> {
    let current = selection.or(hovered).or(monitor.filter(|_| !dragging && !extra.is_empty()));
    current.into_iter().chain(extra.iter().copied()).collect()
}

/// Time between frames while only the marching ants move (28 px/s: under 1.5 px a frame).
const ANTS_FRAME_MS: u64 = 50;

/// Whether any of the boxes (local coordinates) gets marching ants on a surface of
/// `area`: the same test the painting makes (just outside the box, 2 px inside the edge).
fn ants_here(boxes: impl Iterator<Item = Bounds<Pixels>>, area: Bounds<Pixels>) -> bool {
    let inner = area.dilate(px(-2.0));
    boxes.map(|r| r.dilate(px(1.0)).intersect(&inner)).any(|a| a.size.width > px(0.0) && a.size.height > px(0.0))
}

#[cfg(test)]
mod ants_tests {
    use super::*;

    #[test]
    fn only_the_monitor_the_box_reaches_animates() {
        let area = Bounds::new(point(px(0.0), px(0.0)), size(px(1920.0), px(1080.0)));
        let b = |x: f32, y: f32, w: f32, h: f32| Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
        assert!(ants_here([b(100.0, 100.0, 50.0, 50.0)].into_iter(), area));
        // Crossing in from the monitor on the left.
        assert!(ants_here([b(-300.0, 10.0, 400.0, 50.0)].into_iter(), area));
        // Wholly on another monitor, or only touching this one's edge.
        assert!(!ants_here([b(-500.0, 10.0, 400.0, 50.0)].into_iter(), area));
        assert!(!ants_here([b(1920.0, 10.0, 400.0, 50.0)].into_iter(), area));
        assert!(!ants_here(std::iter::empty(), area));
    }
}

#[cfg(test)]
mod shown_tests {
    use super::*;

    #[test]
    fn every_area_that_is_captured_is_shown() {
        let r = |x: f32| RectF { x, y: 0.0, w: 10.0, h: 10.0 };
        let (current, window, monitor, earlier) = (r(0.0), r(20.0), r(40.0), [r(60.0)]);
        let xs = |areas: Vec<RectF>| areas.iter().map(|a| a.x).collect::<Vec<_>>();
        let shown = |selection, hovered, extra: &[RectF]| xs(shown_areas(selection, hovered, Some(monitor), false, extra));
        assert_eq!(shown(Some(current), Some(window), &earlier), [0.0, 60.0]);
        // No selection (Back dropped it): Enter takes the window, else the monitor, and the
        // areas set aside with it.
        assert_eq!(shown(None, Some(window), &earlier), [20.0, 60.0]);
        assert_eq!(shown(None, None, &earlier), [40.0, 60.0]);
        // Nothing set aside: the hovered window, and no mark for a monitor alone.
        assert_eq!(shown(None, Some(window), &[]), [20.0]);
        assert!(shown(None, None, &[]).is_empty());
        // While the next area is dragged out: no mark for the monitor yet.
        assert_eq!(xs(shown_areas(None, None, Some(monitor), true, &earlier)), [60.0]);
    }
}
