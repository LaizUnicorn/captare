//! The pixel canvas: pointer handling and painting (pixels, grids, selection, brush).

use super::draw::{self, Px};
use super::*;

impl PixelEditor {
    fn color_for(&self, secondary: bool) -> draw::Color {
        if self.tool == Tool::Eraser {
            [0, 0, 0, 0]
        } else if secondary {
            self.secondary
        } else {
            self.primary
        }
    }

    pub(super) fn on_down(&mut self, ev: &MouseDownEvent, cx: &mut Context<Self>) {
        if ev.button == MouseButton::Middle {
            self.panning = Some(ev.position);
            return;
        }
        let p = self.pixel_at(ev.position);
        let secondary = ev.button == MouseButton::Right;
        let Some(canvas) = self.canvas.as_ref() else {
            return;
        };
        if ev.modifiers.alt || self.tool == Tool::Eyedropper {
            if self.in_canvas(p) {
                let c = canvas.get_pixel(p.0 as u32, p.1 as u32).0;
                if secondary {
                    self.secondary = c;
                } else {
                    self.primary = c;
                }
                if self.tool == Tool::Eyedropper {
                    self.tool = Tool::Pencil;
                }
            }
            cx.notify();
            return;
        }
        match self.tool {
            Tool::Select => {
                let inside = self.selection.is_some_and(|(a, b)| p.0 >= a.0.min(b.0) && p.0 <= a.0.max(b.0) && p.1 >= a.1.min(b.1) && p.1 <= a.1.max(b.1));
                if inside && self.lift_selection() {
                    let at = self.floating.as_ref().map(|f| f.at).unwrap_or(p);
                    self.sel_drag = Some(SelDrag::Move((p.0 - at.0, p.1 - at.1)));
                } else {
                    self.commit_floating();
                    self.selection = Some((p, p));
                    self.sel_drag = Some(SelDrag::Rect);
                }
            }
            Tool::Fill => {
                if self.in_canvas(p) {
                    self.push_undo();
                    let color = self.color_for(secondary);
                    let (mode, tol) = (self.fill_mode, self.tolerance);
                    let n = self.active_image_mut().map(|c| draw::flood_fill(c, p.0, p.1, color, mode, tol)).unwrap_or(0);
                    if n == 0 {
                        self.history.drop_last();
                    }
                    self.use_color(color);
                    self.recomposite();
                }
            }
            Tool::Pencil | Tool::Eraser | Tool::Dither | Tool::Line | Tool::Rect | Tool::Ellipse => {
                self.push_undo();
                let snapshot = self.active_image().cloned().unwrap_or_default();
                // Shift+click continues a straight line from the last pencil point.
                let start = match (self.tool, ev.modifiers.shift, self.last_point) {
                    (Tool::Pencil | Tool::Eraser | Tool::Dither, true, Some(lp)) => lp,
                    _ => p,
                };
                self.stroke = Some(Stroke { start: p, last: start, snapshot, secondary });
                self.stroke_to(p, false);
                let c = self.color_for(secondary);
                self.use_color(c);
            }
            Tool::Eyedropper => {}
        }
        cx.notify();
    }

    /// Extend the current stroke to `p`. `constrain` = Shift (45° lines, squares).
    fn stroke_to(&mut self, p: Px, constrain: bool) {
        let tool = self.tool;
        let (brush, filled, mx, my) = (self.brush, self.filled, self.mirror_x, self.mirror_y);
        let (w, h) = self.size();
        let Some(s) = self.stroke.as_ref() else {
            return;
        };
        let color = self.color_for(s.secondary);
        let (start, last) = (s.start, s.last);
        let end = if constrain && matches!(tool, Tool::Line | Tool::Rect | Tool::Ellipse) { constrained(start, p, tool == Tool::Line) } else { p };
        let pts = match tool {
            Tool::Pencil | Tool::Eraser | Tool::Dither => draw::brush(&draw::line_points(last, p), brush),
            Tool::Line => draw::brush(&draw::line_points(start, end), brush),
            Tool::Rect if filled => draw::rect_points(start, end, true),
            Tool::Rect => draw::brush(&draw::rect_points(start, end, false), brush),
            Tool::Ellipse if filled => draw::ellipse_points(start, end, true),
            Tool::Ellipse => draw::brush(&draw::ellipse_points(start, end, false), brush),
            _ => return,
        };
        let pts = draw::mirror(&pts, w, h, mx, my);
        let pts = if tool == Tool::Dither { draw::dither(pts) } else { pts };
        let reset = matches!(tool, Tool::Line | Tool::Rect | Tool::Ellipse);
        let Some(s) = self.stroke.as_mut() else {
            return;
        };
        let Some(c) = self.layers.as_mut().map(layers::LayerStack::active_image_mut) else {
            return;
        };
        if reset {
            c.clone_from(&s.snapshot);
        }
        draw::plot(c, &pts, color);
        s.last = p;
        self.recomposite();
    }

    fn dragging(&self) -> bool {
        self.panning.is_some() || self.stroke.is_some() || self.sel_drag.is_some()
    }

    pub(super) fn on_move(&mut self, ev: &MouseMoveEvent, cx: &mut Context<Self>) {
        // The button was released where its release didn't reach us (another window).
        if self.dragging() && ev.pressed_button.is_none() {
            self.on_up(cx);
        }
        if let Some(last) = self.panning {
            self.pan.0 += f32::from(ev.position.x - last.x);
            self.pan.1 += f32::from(ev.position.y - last.y);
            self.panning = Some(ev.position);
            cx.notify();
            return;
        }
        let p = self.pixel_at(ev.position);
        let hover = self.in_canvas(p).then_some(p);
        let mut changed = hover != self.hover;
        self.hover = hover;
        match self.sel_drag {
            Some(SelDrag::Rect) => {
                let (w, h) = self.size();
                let inside = |p: Px| (p.0.min(w as i32 - 1).max(0), p.1.min(h as i32 - 1).max(0));
                if let Some((a, _)) = self.selection {
                    self.selection = Some((inside(a), inside(p)));
                }
                changed = true;
            }
            Some(SelDrag::Move(off)) => {
                let at = (p.0 - off.0, p.1 - off.1);
                if self.floating.as_ref().is_some_and(|f| f.at != at) {
                    self.place_floating(at);
                    changed = true;
                }
            }
            None => {}
        }
        if self.stroke.as_ref().is_some_and(|s| s.last != p) && ev.pressed_button.is_some() {
            self.stroke_to(p, ev.modifiers.shift);
            changed = true;
        }
        if changed {
            cx.notify();
        }
    }

    pub(super) fn on_up(&mut self, cx: &mut Context<Self>) {
        self.panning = None;
        if let Some(s) = self.stroke.take() {
            // Nothing changed (e.g. a click outside the canvas): drop the undo step.
            if self.active_image() == Some(&s.snapshot) {
                self.history.drop_last();
            }
            if matches!(self.tool, Tool::Pencil | Tool::Eraser | Tool::Dither) {
                self.last_point = Some(s.last);
            }
        }
        if let Some(SelDrag::Rect) = self.sel_drag.take()
            && let Some((a, b)) = self.selection
            && a == b
        {
            // A click (no drag) clears the selection.
            self.selection = None;
        }
        cx.notify();
    }

    pub(super) fn canvas_area(&mut self, t: &Theme, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let ent = cx.entity();
        let checker = checker_colors(t);
        let grid_color = if t.dark { with_alpha(gpui::rgb(0xffffff), 0.12) } else { with_alpha(gpui::rgb(0x000000), 0.12) };
        let tile_color = with_alpha(t.accent, 0.55);
        let accent = t.accent;
        let zoom = self.zoom;
        let (ox, oy) = self.origin();
        let canvas_size = self.canvas.as_ref().map(|c| c.dimensions());
        // The pixels themselves are only needed when they are painted one by one.
        let pixels = self.canvas.as_ref().filter(|_| zoom >= 6.0).cloned();
        let onion = self.onion_img.as_ref().filter(|_| zoom >= 6.0).cloned();
        let cache = self.cache.clone();
        let grid = self.grid && zoom >= 6.0;
        let tile = self.tile;
        let hover = self.hover;
        let brush = if self.tool.uses_brush() && !self.filled || matches!(self.tool, Tool::Pencil | Tool::Eraser | Tool::Dither) { self.brush as i32 } else { 1 };
        let selection = self.selection;
        let (mx, my) = (self.mirror_x, self.mirror_y);
        div()
            .id("pixel-canvas")
            .flex_1()
            .min_w_0()
            .h_full()
            .relative()
            .overflow_hidden()
            .bg(t.bg_alt)
            .cursor(if self.panning.is_some() { gpui::CursorStyle::ClosedHand } else { gpui::CursorStyle::Crosshair })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|v, ev: &MouseDownEvent, w, cx| {
                    v.focus.focus(w, cx);
                    v.on_down(ev, cx)
                }),
            )
            .on_mouse_down(MouseButton::Right, cx.listener(|v, ev: &MouseDownEvent, _, cx| v.on_down(ev, cx)))
            .on_mouse_down(MouseButton::Middle, cx.listener(|v, ev: &MouseDownEvent, _, cx| v.on_down(ev, cx)))
            .on_mouse_move(cx.listener(|v, ev: &MouseMoveEvent, _, cx| v.on_move(ev, cx)))
            .on_mouse_up(MouseButton::Left, cx.listener(|v, _: &MouseUpEvent, _, cx| v.on_up(cx)))
            .on_mouse_up(MouseButton::Right, cx.listener(|v, _: &MouseUpEvent, _, cx| v.on_up(cx)))
            .on_mouse_up(MouseButton::Middle, cx.listener(|v, _: &MouseUpEvent, _, cx| v.on_up(cx)))
            // Released over the panels or outside the window.
            .on_mouse_up_out(MouseButton::Left, cx.listener(|v, _: &MouseUpEvent, _, cx| v.on_up(cx)))
            .on_mouse_up_out(MouseButton::Right, cx.listener(|v, _: &MouseUpEvent, _, cx| v.on_up(cx)))
            .on_mouse_up_out(MouseButton::Middle, cx.listener(|v, _: &MouseUpEvent, _, cx| v.on_up(cx)))
            .on_scroll_wheel(cx.listener(|v, ev: &ScrollWheelEvent, _, cx| {
                let d = ev.delta.pixel_delta(px(20.0));
                if ev.modifiers.control || ev.modifiers.platform {
                    // Sideways or empty scrolls don't zoom.
                    let dy = f32::from(d.y);
                    if dy == 0.0 {
                        return;
                    }
                    v.zoom_step(dy > 0.0);
                } else {
                    v.pan.0 += f32::from(d.x);
                    v.pan.1 += f32::from(d.y);
                }
                cx.notify();
            }))
            .child(
                canvas(
                    move |b, _, cx| {
                        ent.update(cx, |v, cx| {
                            if v.area != b {
                                v.area = b;
                                crate::ui::widgets::notify_after_draw(cx);
                            }
                            if v.fit_pending && v.canvas.is_some() && f32::from(b.size.width) > 0.0 {
                                v.fit_pending = false;
                                v.fit_zoom();
                                crate::ui::widgets::notify_after_draw(cx);
                            }
                        })
                    },
                    move |b, _, w, _| {
                        let Some((img_w, img_h)) = canvas_size else {
                            return;
                        };
                        let (cw, ch) = (img_w as f32 * zoom, img_h as f32 * zoom);
                        let r = Bounds::new(point(px(ox), px(oy)), size(px(cw), px(ch)));
                        let vis = r.intersect(&b);
                        if vis.size.width <= px(0.0) || vis.size.height <= px(0.0) {
                            return;
                        }
                        w.paint_quad(fill(r.dilate(px(1.0)), grid_color));
                        paint_checker(w, vis, 8.0, checker);
                        // Visible pixel range.
                        let x0 = ((f32::from(vis.origin.x) - ox) / zoom).floor().max(0.0) as u32;
                        let y0 = ((f32::from(vis.origin.y) - oy) / zoom).floor().max(0.0) as u32;
                        let x1 = (((f32::from(vis.origin.x + vis.size.width) - ox) / zoom).ceil() as u32).min(img_w);
                        let y1 = (((f32::from(vis.origin.y + vis.size.height) - oy) / zoom).ceil() as u32).min(img_h);
                        if let Some(oimg) = &onion {
                            let (ow, oh) = oimg.dimensions();
                            for y in y0..y1.min(oh) {
                                let mut x = x0;
                                while x < x1.min(ow) {
                                    let c = oimg.get_pixel(x, y).0;
                                    let mut end = x + 1;
                                    while end < x1.min(ow) && oimg.get_pixel(end, y).0 == c {
                                        end += 1;
                                    }
                                    if c[3] > 0 {
                                        let mut ghost = c;
                                        ghost[3] = (c[3] as u16 * 30 / 100) as u8;
                                        let q = Bounds::new(point(px(ox + x as f32 * zoom), px(oy + y as f32 * zoom)), size(px((end - x) as f32 * zoom), px(zoom)));
                                        w.paint_quad(fill(q, rgba(ghost)));
                                    }
                                    x = end;
                                }
                            }
                        }
                        if let Some(img) = &pixels {
                            // Merge horizontal runs of equal colour into one quad.
                            for y in y0..y1 {
                                let mut x = x0;
                                while x < x1 {
                                    let c = img.get_pixel(x, y).0;
                                    let mut end = x + 1;
                                    while end < x1 && img.get_pixel(end, y).0 == c {
                                        end += 1;
                                    }
                                    if c[3] > 0 {
                                        let q = Bounds::new(point(px(ox + x as f32 * zoom), px(oy + y as f32 * zoom)), size(px((end - x) as f32 * zoom), px(zoom)));
                                        w.paint_quad(fill(q, rgba(c)));
                                    }
                                    x = end;
                                }
                            }
                        } else if let Some(cache) = cache.clone() {
                            let _ = w.paint_image(r, r, Default::default(), 0.0, cache, 0, false);
                        }
                        let vline = |w: &mut Window, x: u32, color: gpui::Rgba| {
                            w.paint_quad(fill(Bounds::new(point(px(ox + x as f32 * zoom), vis.origin.y), size(px(1.0), vis.size.height)), color))
                        };
                        let hline = |w: &mut Window, y: u32, color: gpui::Rgba| {
                            w.paint_quad(fill(Bounds::new(point(vis.origin.x, px(oy + y as f32 * zoom)), size(vis.size.width, px(1.0))), color))
                        };
                        if grid {
                            for x in x0..=x1 {
                                vline(w, x, grid_color);
                            }
                            for y in y0..=y1 {
                                hline(w, y, grid_color);
                            }
                        }
                        if tile >= 2 && zoom * tile as f32 >= 6.0 {
                            for x in (x0..=x1).filter(|x| x % tile == 0) {
                                vline(w, x, tile_color);
                            }
                            for y in (y0..=y1).filter(|y| y % tile == 0) {
                                hline(w, y, tile_color);
                            }
                        }
                        // Mirror axes.
                        let axis = with_alpha(accent, 0.8);
                        if mx {
                            let x = ox + img_w as f32 * zoom / 2.0;
                            w.paint_quad(fill(Bounds::new(point(px(x - 1.0), vis.origin.y), size(px(2.0), vis.size.height)), axis));
                        }
                        if my {
                            let y = oy + img_h as f32 * zoom / 2.0;
                            w.paint_quad(fill(Bounds::new(point(vis.origin.x, px(y - 1.0)), size(vis.size.width, px(2.0))), axis));
                        }
                        if let Some((a, c)) = selection {
                            let (sx0, sy0) = (a.0.min(c.0) as f32, a.1.min(c.1) as f32);
                            let (sx1, sy1) = (a.0.max(c.0) as f32 + 1.0, a.1.max(c.1) as f32 + 1.0);
                            let q = Bounds::new(point(px(ox + sx0 * zoom), px(oy + sy0 * zoom)), size(px((sx1 - sx0) * zoom), px((sy1 - sy0) * zoom)));
                            w.paint_quad(fill(q, with_alpha(accent, 0.12)));
                            w.paint_quad(outline(q, accent, gpui::BorderStyle::Dashed));
                        }
                        if let Some((hx, hy)) = hover {
                            let lo = -(brush / 2);
                            let q = Bounds::new(point(px(ox + (hx + lo) as f32 * zoom), px(oy + (hy + lo) as f32 * zoom)), size(px(brush as f32 * zoom), px(brush as f32 * zoom)));
                            w.paint_quad(outline(q, accent, gpui::BorderStyle::Solid));
                        }
                    },
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
    }
}

/// Shift-constrained end point: 45° steps for lines, squares for boxes.
fn constrained(a: Px, b: Px, line: bool) -> Px {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    if line {
        let (ax, ay) = (dx.abs(), dy.abs());
        if ax > ay * 2 {
            (b.0, a.1)
        } else if ay > ax * 2 {
            (a.0, b.1)
        } else {
            let d = ax.max(ay);
            (a.0 + d * dx.signum(), a.1 + d * dy.signum())
        }
    } else {
        let d = dx.abs().max(dy.abs());
        (a.0 + d * if dx < 0 { -1 } else { 1 }, a.1 + d * if dy < 0 { -1 } else { 1 })
    }
}

#[cfg(test)]
mod tests {
    use super::constrained;

    #[test]
    fn shift_constraints() {
        assert_eq!(constrained((0, 0), (10, 2), true), (10, 0));
        assert_eq!(constrained((0, 0), (1, 9), true), (0, 9));
        assert_eq!(constrained((0, 0), (5, -4), true), (5, -5));
        assert_eq!(constrained((2, 2), (5, 9), false), (9, 9));
        assert_eq!(constrained((2, 2), (-3, 0), false), (-3, -3));
    }
}
