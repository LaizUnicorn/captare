//! Selection state machine of the overlay session: hit testing, mouse and keyboard
//! handling, and finishing or cancelling the capture.

use captare_core::config::{RegionClick, SnapInside};

use super::*;

impl Session {
    pub(super) fn shot_for(&self, x: f32, y: f32) -> Option<&MonitorShot> {
        self.shots.iter().find(|s| s.monitor.logical.contains(x.floor() as i32, y.floor() as i32))
    }

    /// Global units per window pixel on the monitor at `p`: sizes meant for the eye or the
    /// hand (stroke widths, text, grab distances) are multiplied by it.
    pub(super) fn units_at(&self, p: (f32, f32)) -> f32 {
        self.shot_for(p.0, p.1).map(|s| s.monitor.units_per_window_px() as f32).unwrap_or(1.0)
    }

    /// Color of the physical pixel under a global logical point.
    pub(super) fn pixel_at(&self, x: f32, y: f32) -> Option<[u8; 4]> {
        let shot = self.shot_for(x, y)?;
        let (sx, sy) = shot.monitor.scale_xy();
        let px = ((x - shot.monitor.logical.x as f32) * sx as f32).floor() as i64;
        let py = ((y - shot.monitor.logical.y as f32) * sy as f32).floor() as i64;
        if px < 0 || py < 0 || px >= shot.image.width() as i64 || py >= shot.image.height() as i64 {
            return None;
        }
        Some(shot.image.get_pixel(px as u32, py as u32).0)
    }

    /// Measure what is under the mouse, unless a line is drawn or a click holds the last one.
    fn follow_edges(&mut self) {
        if self.mode != OverlayMode::Ruler || self.ruler.is_some() || self.edges_held {
            return;
        }
        let (x, y) = self.cursor;
        self.edges = self.shot_for(x, y).and_then(|shot| {
            let (sx, sy) = shot.monitor.scale_xy();
            let (ox, oy) = (shot.monitor.logical.x as f32, shot.monitor.logical.y as f32);
            let (px, py) = (((x - ox) * sx as f32).floor(), ((y - oy) * sy as f32).floor());
            if px < 0.0 || py < 0.0 {
                return None;
            }
            let [l, t, r, b] = reach(&shot.image, px as u32, py as u32, self.tolerance)?;
            let at = |v: u32, scale: f64, from: f32| from + v as f32 / scale as f32;
            Some(Edges { at: self.cursor, left: at(l, sx, ox), right: at(r, sx, ox), top: at(t, sy, oy), bottom: at(b, sy, oy), size: (r - l, b - t) })
        });
    }

    pub(super) fn window_at(&self, x: f32, y: f32) -> Option<usize> {
        // `windows` is in stacking order, topmost first, each window preceded by its
        // client area (`part`); picking a window takes whole windows only. Floored, not
        // truncated: left of the primary monitor coordinates are negative.
        let (x, y) = (x.floor() as i32, y.floor() as i32);
        let whole_only = self.mode == OverlayMode::Window;
        self.windows.iter().position(|w| w.logical.contains(x, y) && !w.logical.is_empty() && !(whole_only && w.part))
    }

    pub(super) fn handle_at(&self, p: (f32, f32)) -> Option<Handle> {
        let s = self.selection?;
        let tol = 8.0 * self.units_at(p);
        let near = |a: f32, b: f32| (a - b).abs() <= tol;
        let (l, t, r, b) = (s.x, s.y, s.x + s.w, s.y + s.h);
        let in_x = p.0 >= l - tol && p.0 <= r + tol;
        let in_y = p.1 >= t - tol && p.1 <= b + tol;
        Some(match () {
            _ if near(p.0, l) && near(p.1, t) => Handle::NW,
            _ if near(p.0, r) && near(p.1, t) => Handle::NE,
            _ if near(p.0, l) && near(p.1, b) => Handle::SW,
            _ if near(p.0, r) && near(p.1, b) => Handle::SE,
            _ if near(p.1, t) && in_x => Handle::N,
            _ if near(p.1, b) && in_x => Handle::S,
            _ if near(p.0, l) && in_y => Handle::W,
            _ if near(p.0, r) && in_y => Handle::E,
            _ => return None,
        })
    }

    /// The Include Mouse Cursor button: show or hide the cursor in this capture, and keep
    /// the choice as the Show Mouse Cursor setting for the next ones.
    pub fn toggle_cursor(&mut self, cx: &mut Context<Self>) {
        self.cursor_on = !self.cursor_on;
        let on = self.cursor_on;
        log::info!(
            "{}overlay: mouse cursor {}{}",
            crate::trail::current(),
            if on { "on" } else { "off" },
            if self.cursor_layer.is_some() { "" } else { " (from the next capture: this one was grabbed as set)" }
        );
        crate::state::AppState::update_config(cx, |c| c.capture.show_cursor = on);
    }

    /// Whether the cursor can be shown and hidden in this capture (it has its own layer).
    pub fn cursor_layer_shown(&self, index: usize) -> Option<(Rect, Arc<RenderImage>)> {
        self.cursor_layer.as_ref().filter(|(l, _)| self.cursor_on && l.monitor == index).map(|(l, r)| (l.rect, r.clone()))
    }

    pub(super) fn finish(&mut self, action: QuickAction, cx: &mut Context<Self>) {
        self.finish_text(cx);
        did!("overlay: confirmed ({action:?}, {} shape(s))", self.shapes.len());
        let result = match self.mode {
            OverlayMode::ColorPicker => {
                let c = self.pixel_at(self.cursor.0, self.cursor.1);
                Some(OverlayResult {
                    region: Rect::new(self.cursor.0.floor() as i32, self.cursor.1.floor() as i32, 1, 1),
                    polygon: None,
                    window: None,
                    action,
                    color: c,
                    shots: self.shots.clone(),
                    extra_regions: vec![],
                    annotations: vec![],
                    cursor_on: self.cursor_on,
                })
            }
            OverlayMode::Ruler => None,
            _ => {
                let window = self.hovered_window.and_then(|i| self.windows.get(i).cloned());
                let (region, polygon) = if self.mode == OverlayMode::Freehand && self.freehand.len() > 2 {
                    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
                    for &(x, y) in &self.freehand {
                        x0 = x0.min(x);
                        y0 = y0.min(y);
                        x1 = x1.max(x);
                        y1 = y1.max(y);
                    }
                    (RectF::from_points((x0, y0), (x1, y1)).to_rect(), Some(self.freehand.clone()))
                } else if let Some(s) = self.selection.filter(|s| s.w >= 1.0 && s.h >= 1.0) {
                    (s.to_rect(), outline(self.mode, s).filter(|_| !self.whole))
                } else if let Some(w) = &window {
                    (w.logical, None)
                } else if let Some(m) = self.layout.monitor_at(self.cursor.0.floor() as i32, self.cursor.1.floor() as i32) {
                    (m.logical, None)
                } else {
                    return self.cancel(cx);
                };
                let region = self.layout.clamp(&region);
                if region.is_empty() {
                    log::debug!("overlay: the selection is outside every monitor, cancelled");
                    return self.cancel(cx);
                }
                let window = if self.selection.is_some() { None } else { window };
                Some(OverlayResult {
                    region,
                    polygon,
                    window,
                    action,
                    color: None,
                    shots: self.shots.clone(),
                    extra_regions: earlier_areas(self.mode, &self.layout, &self.extra),
                    annotations: if self.annotate { self.shapes.clone() } else { vec![] },
                    cursor_on: self.cursor_on,
                })
            }
        };
        let captured = result.is_some();
        if let Some(tx) = self.done.take() {
            let _ = tx.send(result);
        }
        self.close_with(captured, cx);
    }

    pub(super) fn cancel(&mut self, cx: &mut Context<Self>) {
        did!("overlay: cancelled ({} shape(s) dropped)", self.shapes.len());
        if let Some(tx) = self.done.take() {
            let _ = tx.send(None);
        }
        self.close_all(cx);
    }

    pub(super) fn close_all(&mut self, cx: &mut Context<Self>) {
        self.close_with(false, cx);
    }

    /// Close every surface after a short fade-out (with a flash over the selection when
    /// a capture was taken). The live-screen "transparent" mode closes at once, since the
    /// screen is grabbed right after the overlay is gone.
    fn close_with(&mut self, captured: bool, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        self.closing = true;
        self.closed_at = Some((std::time::Instant::now(), captured));
        self.drag = None;
        self.adrag = None;
        cx.notify();
        let handles = std::mem::take(&mut self.handles);
        let delay = if self.mode == OverlayMode::Transparent {
            50
        } else if captured {
            CAPTURE_FADE_MS
        } else {
            CANCEL_FADE_MS
        };
        cx.spawn(async move |_, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(delay)).await;
            cx.update(|cx| {
                let n = handles.len();
                for h in handles {
                    let _ = h.update(cx, |_, window, _| window.remove_window());
                }
                log::debug!("overlay: {n} surface(s) closed");
            });
        })
        .detach();
    }

    /// What a mouse button other than the left one does (Settings > Region Selection).
    fn clicked(&mut self, act: RegionClick, p: (f32, f32), cx: &mut Context<Self>) {
        // Nothing to capture in the other overlays: there the buttons only take back.
        let regions = matches!(self.mode, OverlayMode::Region | OverlayMode::Freehand | OverlayMode::Ellipse | OverlayMode::Select | OverlayMode::Transparent);
        let area = match act {
            RegionClick::CaptureFullscreen => Some(self.layout.bounds()),
            RegionClick::CaptureMonitor => self.layout.monitor_at(p.0.floor() as i32, p.1.floor() as i32).map(|m| m.logical),
            RegionClick::CaptureLastRegion => self.last_region.filter(|r| !self.layout.clamp(r).is_empty()),
            _ => None,
        };
        match act {
            RegionClick::Nothing => {}
            RegionClick::Back => self.step_back(cx),
            RegionClick::Cancel => self.cancel(cx),
            RegionClick::SwapToolType => {
                if self.annotating() {
                    self.tool = if self.tool == ATool::Select { ATool::Rectangle } else { ATool::Select };
                    cx.notify();
                }
            }
            RegionClick::CaptureSelection => {
                if self.selection.is_some() {
                    self.finish(QuickAction::Default, cx);
                }
            }
            _ if !regions || self.dragging() => {}
            _ => {
                if let Some(r) = area {
                    self.selection = Some(RectF::from_rect(r));
                    self.freehand.clear();
                    self.whole = true;
                    self.finish(QuickAction::Default, cx);
                }
            }
        }
    }

    /// Take back the last thing: the drag, the selected shape, the area, then the capture.
    fn step_back(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        if self.adrag.is_some() {
            return self.cancel_adrag(cx);
        }
        if self.drag.take().is_some() {
            if self.mode == OverlayMode::Freehand {
                self.freehand.clear();
            }
        } else if self.selected_shape.take().is_none() && self.selection.take().is_none() {
            return self.cancel(cx);
        }
        // The hover isn't followed over a drag or an area: take the window under the mouse.
        self.refresh_hover(cx);
    }

    pub(super) fn on_down(&mut self, p: (f32, f32), button: MouseButton, modifiers: gpui::Modifiers, click_count: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        self.cursor = p;
        crate::stall::awake();
        if self.emoji_at.take().is_some() {
            did!("overlay: the emoji list closes");
            cx.notify();
            return;
        }
        if self.text_edit.is_some() {
            self.finish_text(cx);
            cx.notify();
            return;
        }
        if button != MouseButton::Left {
            let c = &self.settings;
            let act = match button {
                MouseButton::Right => c.right_click,
                MouseButton::Middle => c.middle_click,
                MouseButton::Navigate(gpui::NavigationDirection::Back) => c.back_click,
                MouseButton::Navigate(gpui::NavigationDirection::Forward) => c.forward_click,
                _ => return,
            };
            return self.clicked(act, p, cx);
        }
        if self.annotating() {
            return self.annotate_down(p, click_count, window, cx);
        }
        match self.mode {
            OverlayMode::ColorPicker => return self.finish(QuickAction::Default, cx),
            OverlayMode::Ruler => {
                // A click after a line only takes the line away.
                self.edges_held |= self.ruler.is_some();
                self.ruler = Some((p, p));
                self.drag = Some(Drag::New { anchor: p, held: modifiers.control || modifiers.platform });
            }
            OverlayMode::Freehand => {
                self.freehand = vec![p];
                self.drag = Some(Drag::Freehand);
            }
            OverlayMode::Window => {}
            _ => {
                if click_count >= 2 && self.selection.is_some_and(|s| s.contains(p)) {
                    return self.finish(QuickAction::Default, cx);
                }
                if let Some(h) = self.handle_at(p) {
                    self.drag = Some(Drag::Resize { handle: h, orig: self.selection.unwrap_or_default(), grab: p });
                } else if let Some(s) = self.selection.filter(|s| s.contains(p)) {
                    self.drag = Some(Drag::Move { grab: p, orig: s });
                } else {
                    // A `Select` overlay's callers take one area: none is set aside there.
                    // Ctrl+click is a right click on a Mac, so Cmd adds a region there.
                    if self.settings.multi_region
                        && self.mode != OverlayMode::Select
                        && (modifiers.control || cfg!(target_os = "macos") && modifiers.platform)
                        && let Some(s) = self.selection.take()
                    {
                        self.extra.push(s);
                    }
                    self.selection = None;
                    self.drag = Some(Drag::New { anchor: p, held: modifiers.control || modifiers.platform });
                }
            }
        }
        cx.notify();
    }

    /// Keep the annotation toolbar on the monitor the mouse is on. Where the user dragged
    /// it on the last monitor, it goes to the same place on the next one.
    fn toolbar_follow(&mut self, p: (f32, f32)) {
        let Some(to) = self.shots.iter().position(|s| s.monitor.logical.contains(p.0.floor() as i32, p.1.floor() as i32)) else { return };
        let from = self.toolbar_monitor.replace(to);
        // While it is being dragged, it is wherever the mouse takes it.
        if from == Some(to) || self.toolbar_grab.is_some() {
            return;
        }
        if let Some(pos) = self.toolbar_pos {
            let at = |i: usize| self.shots.get(i).map(|s| s.monitor.logical);
            let old = self.layout.monitor_at(pos.0 as i32 + 20, pos.1 as i32 + 10).map(|m| m.logical).or_else(|| from.and_then(at));
            if let (Some(old), Some(new)) = (old, at(to)) {
                self.toolbar_pos = Some(same_place(pos, self.toolbar_size, old, new));
            }
        }
    }

    /// A mouse drag of any kind is in progress.
    pub(super) fn dragging(&self) -> bool {
        self.adrag.is_some() || self.drag.is_some() || self.toolbar_grab.is_some()
    }

    pub(super) fn on_move(&mut self, p: (f32, f32), modifiers: gpui::Modifiers, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        let before = std::mem::replace(&mut self.cursor, p);
        self.follow_edges();
        self.toolbar_follow(p);
        if let Some(g) = self.toolbar_grab {
            self.toolbar_pos = Some((p.0 - g.0, p.1 - g.1));
            cx.notify();
            return;
        }
        if self.adrag.is_some() {
            return self.annotate_move(p, modifiers, cx);
        }
        match self.drag {
            Some(Drag::New { anchor, held }) => {
                // Ctrl moves the area while it is drawn, as in ShareX.
                let ctrl = modifiers.control || modifiers.platform;
                let anchor = if ctrl && !held && self.selection.is_some() && self.mode != OverlayMode::Ruler {
                    moved_anchor(anchor, before, p, self.layout.bounds())
                } else {
                    anchor
                };
                self.drag = Some(Drag::New { anchor, held: held && ctrl });
                if self.mode == OverlayMode::Ruler {
                    let mut end = p;
                    if modifiers.shift {
                        // Snap to horizontal / vertical / 45°.
                        let dx = p.0 - anchor.0;
                        let dy = p.1 - anchor.1;
                        let ang = dy.atan2(dx);
                        let snapped = (ang / std::f32::consts::FRAC_PI_4).round() * std::f32::consts::FRAC_PI_4;
                        let len = (dx * dx + dy * dy).sqrt();
                        end = (anchor.0 + len * snapped.cos(), anchor.1 + len * snapped.sin());
                    }
                    self.ruler = Some((anchor, end));
                } else {
                    let r = if modifiers.alt && !self.settings.snap_sizes.is_empty() {
                        // Snap to the nearest preset size (physical pixels on the monitor
                        // under the anchor), keeping the drag direction.
                        // Floored: left of or above the primary monitor coordinates are negative.
                        let scale = self.layout.monitor_at(anchor.0.floor() as i32, anchor.1.floor() as i32).map(|m| m.scale_xy().0 as f32).unwrap_or(1.0).max(0.1);
                        let dragged = drag_rect(anchor, p);
                        preset_rect(anchor, p, snap_size((dragged.w, dragged.h), &self.settings.snap_sizes, scale))
                    } else if modifiers.shift {
                        square_rect(anchor, p)
                    } else {
                        drag_rect(anchor, p)
                    };
                    // A tiny jitter while clicking should still count as a click (window pick).
                    let moved = (p.0 - anchor.0).abs() >= 3.0 || (p.1 - anchor.1).abs() >= 3.0;
                    self.selection = moved.then_some(r);
                }
            }
            Some(Drag::Move { grab, orig }) => {
                // By whole units, so the area stays on the pixels it covered.
                let b = self.layout.bounds();
                let nx = (orig.x + (p.0 - grab.0).round()).clamp(b.x as f32, (b.right() as f32 - orig.w).max(b.x as f32));
                let ny = (orig.y + (p.1 - grab.1).round()).clamp(b.y as f32, (b.bottom() as f32 - orig.h).max(b.y as f32));
                self.selection = Some(RectF { x: nx, y: ny, ..orig });
            }
            Some(Drag::Resize { handle, orig, grab }) => {
                self.selection = Some(resized(orig, handle, (p.0 - grab.0, p.1 - grab.1)));
            }
            Some(Drag::Freehand) if self.freehand.last().is_none_or(|q| (q.0 - p.0).abs() + (q.1 - p.1).abs() > 1.5) => {
                self.freehand.push(p);
            }
            Some(Drag::Freehand) | None => {}
        }
        if self.drag.is_none() {
            self.refresh_hover(cx);
        }
        cx.notify();
    }

    /// Whether it is known where the mouse is (on Linux it isn't in the first frames).
    pub(super) fn pointer_known(&self) -> bool {
        self.cursor.0 > -1.0e6
    }

    /// A key was pressed before the mouse's place is known: go on from the centre of the
    /// primary monitor.
    fn settle_pointer(&mut self, cx: &mut Context<Self>) {
        if !self.pointer_known()
            && let Some(m) = self.layout.primary().map(|m| m.logical)
        {
            self.cursor = (m.x as f32 + m.w as f32 / 2.0, m.y as f32 + m.h as f32 / 2.0);
            self.refresh_hover(cx);
        }
    }

    /// Pick the window under the cursor again, when windows are being picked (no area
    /// selected, not annotating).
    pub(super) fn refresh_hover(&mut self, cx: &mut Context<Self>) {
        if self.selection.is_none() && !self.annotating() && (self.settings.snap_to_windows || self.mode == OverlayMode::Window) {
            self.hovered_window = self.window_at(self.cursor.0, self.cursor.1);
            self.look_into(cx);
        }
    }

    /// Find the parts of the hovered window the selection can snap to: only of windows the mouse
    /// is on, each once, off this thread.
    fn look_into(&mut self, cx: &mut Context<Self>) {
        if !cfg!(windows) || self.mode == OverlayMode::Window || self.settings.snap_inside == SnapInside::Nothing {
            return;
        }
        let Some(id) = self.hovered_window.and_then(|i| self.windows.get(i)).map(|w| w.id.clone()) else { return };
        if !self.looked_into.insert(id.clone()) {
            return;
        }
        let controls = self.settings.snap_inside == SnapInside::Controls;
        cx.spawn(async move |this, cx| {
            let of = id.clone();
            let parts = cx.background_spawn(async move { captare_capture::window_parts(&of, controls) }).await;
            let _ = this.update(cx, |s, cx| {
                // Before the window's own entries: the smallest under the mouse is taken.
                let Some(at) = s.windows.iter().position(|w| w.id == id).filter(|_| !parts.is_empty()) else { return };
                let window = s.windows[at].clone();
                s.windows.splice(at..at, parts.into_iter().map(|logical| WindowInfo { logical, part: true, ..window.clone() }));
                s.hovered_window = None;
                s.refresh_hover(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// The button went up at `p`: take that last position first (the release can come
    /// without a move to where it happened), then end the drag.
    pub(super) fn release(&mut self, p: (f32, f32), modifiers: gpui::Modifiers, cx: &mut Context<Self>) {
        if self.dragging() && p != self.cursor {
            self.on_move(p, modifiers, cx);
        }
        // Ctrl let go while the pointer was still brought no move to notice it.
        if let Some(Drag::New { held, .. }) = &mut self.drag {
            *held &= modifiers.control || modifiers.platform;
        }
        self.on_up(p, cx);
    }

    /// The pointer of the region tool: resize arrows over an edge or corner of the area
    /// and while resizing, a closed hand while moving it (as ShareX), `None` for the
    /// crosshair.
    pub(super) fn region_cursor(&self) -> Option<CursorStyle> {
        let resize = |h: Handle| match h {
            Handle::N | Handle::S => CursorStyle::ResizeUpDown,
            Handle::E | Handle::W => CursorStyle::ResizeLeftRight,
            Handle::NW | Handle::SE => CursorStyle::ResizeUpLeftDownRight,
            Handle::NE | Handle::SW => CursorStyle::ResizeUpRightDownLeft,
        };
        match self.drag {
            Some(Drag::Resize { handle, .. }) => Some(resize(handle)),
            Some(Drag::Move { .. }) => Some(CursorStyle::ClosedHand),
            Some(_) => None,
            None if self.adrag.is_none() && self.toolbar_grab.is_none() && matches!(self.mode, OverlayMode::Region | OverlayMode::Ellipse | OverlayMode::Select | OverlayMode::Transparent) => {
                self.handle_at(self.cursor).map(resize)
            }
            None => None,
        }
    }

    pub(super) fn on_up(&mut self, p: (f32, f32), cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        self.cursor = p;
        if self.toolbar_grab.take().is_some() {
            cx.notify();
            return;
        }
        if let Some(d) = self.adrag.take() {
            return self.annotate_up(d, cx);
        }
        let drag = self.drag.take();
        // A click takes the window under the release point. The hover is only followed
        // while no button is down, and the press can come before any move at all (the
        // overlay opened under a still pointer), so what it holds may be another window.
        self.refresh_hover(cx);
        match (self.mode, drag) {
            (OverlayMode::Window, _) => return self.finish(QuickAction::Default, cx),
            (OverlayMode::Freehand, Some(Drag::Freehand)) => {
                // A click without a shape is no selection (it used to capture the whole
                // monitor): start again.
                if self.freehand.len() <= 2 {
                    self.freehand.clear();
                    cx.notify();
                    return;
                }
                return self.finish(QuickAction::Default, cx);
            }
            (OverlayMode::Ruler, _) => {
                if self.ruler.is_some_and(|(a, b)| (a.0 - b.0).abs() < 1.0 && (a.1 - b.1).abs() < 1.0) {
                    self.ruler = None;
                    self.edges_held = !self.edges_held;
                    self.follow_edges();
                }
            }
            (_, Some(Drag::New { held, .. })) => {
                let toolbar = self.annotate || (self.settings.quick_annotate && matches!(self.mode, OverlayMode::Region | OverlayMode::Ellipse));
                if self.selection.is_none() {
                    // Plain click: capture the window (or monitor) under the cursor.
                    return self.finish(QuickAction::Default, cx);
                }
                if let Some(s) = self.selection {
                    let r = s.to_rect();
                    did!("overlay: selected {}×{} at {},{}", r.w, r.h, r.x, r.y);
                }
                if captures_on_release(&self.settings, self.mode, toolbar, held) {
                    return self.finish(QuickAction::Default, cx);
                }
            }
            _ => {}
        }
        cx.notify();
    }

    pub(super) fn on_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        self.settle_pointer(cx);
        crate::stall::awake();
        let k = ev.keystroke.key.as_str();
        let m = &ev.keystroke.modifiers;
        let step = if m.shift { 10.0 } else { 1.0 };
        let ctrl = m.control || m.platform;
        if self.text_edit.is_some() {
            // Everything else goes to the text field.
            if k == "escape" || (k == "enter" && ctrl) {
                self.finish_text(cx);
                cx.notify();
            }
            return;
        }
        // In the middle of a drag only Esc counts: it cancels that drag. Other keys would
        // act on a shape that is still moving, or capture without the one being drawn.
        if self.adrag.is_some() {
            if k == "escape" {
                self.cancel_adrag(cx);
                cx.notify();
            }
            return;
        }
        if self.drag.is_some() && self.mode != OverlayMode::ColorPicker {
            if k == "escape" {
                self.drag = None;
                if self.mode == OverlayMode::Freehand {
                    self.freehand.clear();
                }
                cx.notify();
            }
            return;
        }
        match k {
            "escape" => {
                // Close the picker / deselect / leave the tool first; cancel last.
                if self.emoji_at.take().is_some() || self.selected_shape.take().is_some() {
                } else if self.annotate && self.tool != ATool::Region {
                    self.set_tool(ATool::Region, cx);
                } else {
                    return self.cancel(cx);
                }
            }
            "enter" | "space" => return self.finish(QuickAction::Default, cx),
            "z" if ctrl && m.shift => self.redo(cx),
            "z" if ctrl => self.undo(cx),
            "y" if ctrl => self.redo(cx),
            "delete" | "backspace" if self.selected_shape.is_some() => self.delete_selected(cx),
            "c" if ctrl => {
                if self.mode == OverlayMode::Ruler {
                    if let Some(text) = self.ruler_text() {
                        crate::trail::failed("cannot copy the measurement", captare_capture::clipboard::set_text(text));
                    }
                    return self.cancel(cx);
                }
                return self.finish(QuickAction::Copy, cx);
            }
            "s" if ctrl => return self.finish(QuickAction::Save, cx),
            "u" if ctrl => return self.finish(QuickAction::Upload, cx),
            "e" if ctrl => return self.finish(QuickAction::Edit, cx),
            "p" if ctrl => return self.finish(QuickAction::Pin, cx),
            "a" if ctrl => {
                self.selection = Some(RectF::from_rect(self.layout.bounds()));
            }
            "m" => self.settings.show_magnifier = !self.settings.show_magnifier,
            "left" | "right" | "up" | "down" => {
                let (dx, dy) = match k {
                    "left" => (-step, 0.0),
                    "right" => (step, 0.0),
                    "up" => (0.0, -step),
                    _ => (0.0, step),
                };
                if let Some(i) = self.selected_shape.filter(|i| *i < self.shapes.len()) {
                    self.push_undo();
                    self.shapes[i].translate(dx, dy);
                    self.schedule_render(cx);
                } else if let Some(s) = self.selection {
                    self.selection = Some(nudged(s, (dx, dy), m.alt, self.layout.bounds()));
                } else {
                    // Move the cursor-point by one screen pixel (precise color picking and
                    // magnifier), however the monitor is scaled. Kept on the screens: off
                    // them there is no pixel to pick and nothing to capture.
                    let (sx, sy) = self.shot_for(self.cursor.0, self.cursor.1).map(|s| s.monitor.scale_xy()).unwrap_or((1.0, 1.0));
                    let b = self.layout.bounds();
                    self.cursor.0 = (self.cursor.0 + dx / sx.max(0.1) as f32).clamp(b.x as f32, (b.right() as f32 - 0.5).max(b.x as f32));
                    self.cursor.1 = (self.cursor.1 + dy / sy.max(0.1) as f32).clamp(b.y as f32, (b.bottom() as f32 - 0.5).max(b.y as f32));
                    self.refresh_hover(cx);
                }
            }
            key if self.annotate && !ctrl && !m.alt && ATool::by_key(key).is_some() => {
                if let Some(t) = ATool::by_key(key) {
                    self.set_tool(t, cx);
                }
            }
            _ => return,
        }
        cx.notify();
    }

    pub(super) fn on_scroll(&mut self, ev: &ScrollWheelEvent, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        let Some(dy) = vertical_scroll(ev) else { return };
        if self.mode == OverlayMode::Ruler && (ev.modifiers.control || ev.modifiers.platform) {
            self.tolerance = if dy > 0.0 { self.tolerance.saturating_add(4) } else { self.tolerance.saturating_sub(4) };
            self.follow_edges();
            return cx.notify();
        }
        let resize_mode = (self.settings.magnifier_scroll == captare_core::config::MagnifierScroll::Resize) ^ (ev.modifiers.control || ev.modifiers.platform);
        if resize_mode {
            let cur = self.settings.magnifier_pixels.clamp(5, 41) | 1;
            self.settings.magnifier_pixels = if dy > 0.0 { (cur + 2).min(41) } else { cur.saturating_sub(2).max(5) };
        } else if dy > 0.0 {
            self.magnifier_zoom = (self.magnifier_zoom + 2).min(40);
        } else if dy < 0.0 {
            self.magnifier_zoom = self.magnifier_zoom.saturating_sub(2).max(4);
        }
        cx.notify();
    }

    pub(super) fn ruler_text(&self) -> Option<String> {
        let Some((a, b)) = self.ruler else {
            return self.edges.map(|e| format!("{} × {} px", e.size.0, e.size.1));
        };
        // In screen pixels, as the size label and screenshots count them.
        let (sx, sy) = self.shot_for(a.0, a.1).map(|s| s.monitor.scale_xy()).unwrap_or((1.0, 1.0));
        let dx = (b.0 - a.0) * sx as f32;
        let dy = (b.1 - a.1) * sy as f32;
        let len = (dx * dx + dy * dy).sqrt();
        let ang = (-dy).atan2(dx).to_degrees();
        Some(trf!("W {w}  H {h}  Length {length}  Angle {angle}°", w = format!("{:.0}", dx.abs()), h = format!("{:.0}", dy.abs()), length = format!("{len:.1}"), angle = format!("{ang:.1}")))
    }

    pub(super) fn size_label(&self) -> Option<String> {
        let s = self.selection?;
        let r = s.to_rect();
        let scale = self.layout.max_scale_in(&r);
        if (scale - 1.0).abs() < 0.01 {
            Some(format!("{} × {}", r.w, r.h))
        } else {
            Some(format!("{} × {}  ({} × {} px)", r.w, r.h, (r.w as f64 * scale).round(), (r.h as f64 * scale).round()))
        }
    }
}

/// Whether letting go of a newly drawn area captures it. `held`: Ctrl was down from the
/// press on, so with Multiple Regions the overlay stays open for another area (except in a
/// `Select` overlay, whose callers take one).
fn captures_on_release(settings: &RegionSettings, mode: OverlayMode, toolbar: bool, held: bool) -> bool {
    let adds = held && settings.multi_region && mode != OverlayMode::Select;
    settings.confirm_on_release && !toolbar && !adds
}

/// The vertical movement of a scroll, up being positive. `None` when there is none, as in a
/// sideways scroll (which Shift makes of the wheel): that is no step either way.
fn vertical_scroll(ev: &ScrollWheelEvent) -> Option<f32> {
    let dy: f32 = ev.delta.pixel_delta(px(20.0)).y.into();
    (dy != 0.0).then_some(dy)
}

/// The preset size (`[w, h]` in physical pixels) closest to a dragged logical size, as a
/// logical size at `scale`.
pub(super) fn snap_size(dragged: (f32, f32), sizes: &[[u32; 2]], scale: f32) -> (f32, f32) {
    sizes
        .iter()
        .map(|[w, h]| (*w as f32 / scale, *h as f32 / scale))
        .min_by(|a, b| {
            let da = (a.0 - dragged.0).abs() + (a.1 - dragged.1).abs();
            let db = (b.0 - dragged.0).abs() + (b.1 - dragged.1).abs();
            da.total_cmp(&db)
        })
        .unwrap_or(dragged)
}

/// The area dragged from `anchor` to `p`, in whole units (screen pixels unless the monitors
/// are scaled), holding the unit under each of the two points, as ShareX does: the pixel
/// the magnifier marks is taken whichever way the drag goes, and a drag to the last row or
/// column of the screen (where the pointer stops) takes that row or column too.
pub(super) fn drag_rect(anchor: (f32, f32), p: (f32, f32)) -> RectF {
    let (ax, ay, bx, by) = (anchor.0.floor(), anchor.1.floor(), p.0.floor(), p.1.floor());
    RectF { x: ax.min(bx), y: ay.min(by), w: (bx - ax).abs() + 1.0, h: (by - ay).abs() + 1.0 }
}

/// Where the start of a drag goes when the area moves along with the pointer from `before` to
/// `p`; it stays on the screens.
pub(super) fn moved_anchor(anchor: (f32, f32), before: (f32, f32), p: (f32, f32), b: captare_core::Rect) -> (f32, f32) {
    let to = |a: f32, d: f32, low: i32, high: i32| (a + d).clamp(low as f32, (high as f32 - 0.5).max(low as f32));
    (to(anchor.0, p.0 - before.0, b.x, b.right()), to(anchor.1, p.1 - before.1, b.y, b.bottom()))
}

/// The areas set aside by Ctrl-drag, as they are captured.
fn earlier_areas(mode: OverlayMode, layout: &Layout, extra: &[RectF]) -> Vec<Area> {
    extra.iter().map(|r| (layout.clamp(&r.to_rect()), outline(mode, *r))).collect()
}

/// What the area `r` is cut to: its ellipse in an ellipse capture, else nothing.
pub(super) fn outline(mode: OverlayMode, r: RectF) -> Option<Vec<(f32, f32)>> {
    (mode == OverlayMode::Ellipse).then(|| ellipse(r))
}

/// The ellipse inside `r`, as a polygon fine enough to look round.
fn ellipse(r: RectF) -> Vec<(f32, f32)> {
    let (rx, ry) = (r.w / 2.0, r.h / 2.0);
    let n = ((rx.max(ry) * 2.0) as usize).clamp(32, 720);
    (0..n).map(|i| (i as f32 / n as f32 * std::f32::consts::TAU).sin_cos()).map(|(s, c)| (r.x + rx + rx * c, r.y + ry + ry * s)).collect()
}

/// [`drag_rect`] made square (Shift), on the side of the anchor the pointer is on.
pub(super) fn square_rect(anchor: (f32, f32), p: (f32, f32)) -> RectF {
    let (ax, ay, bx, by) = (anchor.0.floor(), anchor.1.floor(), p.0.floor(), p.1.floor());
    let d = (bx - ax).abs().max((by - ay).abs());
    let dir = |v: f32| if v < 0.0 { -1.0 } else { 1.0 };
    drag_rect((ax, ay), (ax + d * dir(bx - ax), ay + d * dir(by - ay)))
}

/// An area of `size` (a preset, Alt) from the anchor's unit towards the pointer.
pub(super) fn preset_rect(anchor: (f32, f32), p: (f32, f32), size: (f32, f32)) -> RectF {
    let (ax, ay) = (anchor.0.floor(), anchor.1.floor());
    let x = if p.0.floor() < ax { ax + 1.0 - size.0 } else { ax };
    let y = if p.1.floor() < ay { ay + 1.0 - size.1 } else { ay };
    RectF { x, y, w: size.0, h: size.1 }
}

/// `orig` with the edges of `handle` moved by `delta` (whole units: the grab point's offset
/// from the edge is kept, so the edge does not jump to the pointer). Dragged past the
/// opposite edge it turns over; it never gets thinner than one unit.
pub(super) fn resized(orig: RectF, handle: Handle, delta: (f32, f32)) -> RectF {
    let (dx, dy) = (delta.0.round(), delta.1.round());
    let (mut l, mut t, mut r, mut b) = (orig.x, orig.y, orig.x + orig.w, orig.y + orig.h);
    match handle {
        Handle::N => t += dy,
        Handle::S => b += dy,
        Handle::W => l += dx,
        Handle::E => r += dx,
        Handle::NW => (l, t) = (l + dx, t + dy),
        Handle::NE => (r, t) = (r + dx, t + dy),
        Handle::SW => (l, b) = (l + dx, b + dy),
        Handle::SE => (r, b) = (r + dx, b + dy),
    }
    let mut out = RectF::from_points((l, t), (r, b));
    out.w = out.w.max(1.0);
    out.h = out.h.max(1.0);
    out
}

/// `s` moved by `delta` with the arrow keys, or resized with Alt held, kept inside
/// `bounds` (the screens), as a mouse drag keeps it: arrows held down could otherwise push
/// the area off every monitor, and the capture would then be cut down or cancelled.
pub(super) fn nudged(s: RectF, delta: (f32, f32), resize: bool, bounds: captare_core::Rect) -> RectF {
    let (bl, bt, br, bb) = (bounds.x as f32, bounds.y as f32, bounds.right() as f32, bounds.bottom() as f32);
    if resize {
        let w = (s.w + delta.0).max(1.0).min((br - s.x).max(1.0));
        let h = (s.h + delta.1).max(1.0).min((bb - s.y).max(1.0));
        RectF { w, h, ..s }
    } else {
        let x = (s.x + delta.0).clamp(bl, (br - s.w).max(bl));
        let y = (s.y + delta.1).clamp(bt, (bb - s.h).max(bt));
        RectF { x, y, ..s }
    }
}

/// Where a box of `size` at `pos` on monitor `old` goes on monitor `new`: as far from the
/// edges in proportion (a box in a corner stays in that corner), and never past them.
fn same_place(pos: (f32, f32), size: (f32, f32), old: captare_core::Rect, new: captare_core::Rect) -> (f32, f32) {
    let axis = |pos: f32, size: f32, (old_at, old_len): (i32, i32), (new_at, new_len): (i32, i32)| {
        let room = |len: i32| (len as f32 - size).max(0.0);
        let part = if room(old_len) > 0.0 { ((pos - old_at as f32) / room(old_len)).clamp(0.0, 1.0) } else { 0.0 };
        new_at as f32 + part * room(new_len)
    };
    (axis(pos.0, size.0, (old.x, old.w), (new.x, new.w)), axis(pos.1, size.1, (old.y, old.h), (new.y, new.h)))
}

/// How far a color reaches left, up, right and down from a pixel: the first and one past
/// the last pixel each way that is like it.
pub(super) fn reach(img: &image::RgbaImage, x: u32, y: u32, tolerance: u8) -> Option<[u32; 4]> {
    let from = img.get_pixel_checked(x, y)?.0;
    let like = |x: u32, y: u32| img.get_pixel(x, y).0.iter().zip(from).take(3).all(|(a, b)| a.abs_diff(b) <= tolerance);
    let left = (0..x).rev().take_while(|x| like(*x, y)).last().unwrap_or(x);
    let top = (0..y).rev().take_while(|y| like(x, *y)).last().unwrap_or(y);
    let right = (x + 1..img.width()).take_while(|x| like(*x, y)).last().unwrap_or(x) + 1;
    let bottom = (y + 1..img.height()).take_while(|y| like(x, *y)).last().unwrap_or(y) + 1;
    Some([left, top, right, bottom])
}

#[cfg(test)]
mod snap_tests {
    use super::*;

    #[test]
    fn a_scroll_without_vertical_movement_is_no_step() {
        let scroll = |x, y| vertical_scroll(&ScrollWheelEvent { delta: gpui::ScrollDelta::Lines(gpui::point(x, y)), ..Default::default() });
        assert_eq!(scroll(3.0, 0.0), None);
        assert_eq!(scroll(0.0, 0.0), None);
        assert_eq!(scroll(0.0, 1.0), Some(20.0));
        assert_eq!(scroll(0.0, -1.0), Some(-20.0));
    }

    #[test]
    fn colors_are_followed_to_their_edges() {
        let mut img = image::RgbaImage::from_pixel(50, 40, image::Rgba([240, 240, 240, 255]));
        for (x, y, p) in img.enumerate_pixels_mut() {
            if (10..30).contains(&x) && (5..12).contains(&y) {
                *p = image::Rgba([200 + (x % 3) as u8, 0, 0, 255]);
            }
        }
        assert_eq!(reach(&img, 15, 8, 4), Some([10, 5, 30, 12]));
        assert_eq!(reach(&img, 15, 8, 0), Some([15, 5, 16, 12]));
        assert_eq!(reach(&img, 0, 0, 4), Some([0, 0, 50, 40]));
        assert_eq!(reach(&img, 49, 8, 255), Some([0, 0, 50, 40]));
        assert_eq!(reach(&img, 50, 8, 4), None);
    }

    #[test]
    fn the_area_moves_while_it_is_drawn() {
        let b = captare_core::Rect::new(0, 0, 100, 100);
        assert_eq!(moved_anchor((10.0, 10.0), (30.0, 30.0), (35.0, 28.0), b), (15.0, 8.0));
        assert_eq!(moved_anchor((10.0, 90.0), (30.0, 95.0), (5.0, 99.0), b), (0.0, 94.0));
        assert_eq!(moved_anchor((10.0, 98.0), (30.0, 95.0), (30.0, 99.0), b), (10.0, 99.5));
    }

    #[test]
    fn an_ellipse_touches_the_sides_of_its_area() {
        let e = ellipse(RectF { x: 10.0, y: 20.0, w: 200.0, h: 100.0 });
        let near = |a: f32, b: f32| (a - b).abs() < 0.1;
        assert!(near(e.iter().map(|p| p.0).fold(f32::MAX, f32::min), 10.0) && near(e.iter().map(|p| p.0).fold(f32::MIN, f32::max), 210.0));
        assert!(near(e.iter().map(|p| p.1).fold(f32::MAX, f32::min), 20.0) && near(e.iter().map(|p| p.1).fold(f32::MIN, f32::max), 120.0));
    }

    #[test]
    fn earlier_areas_of_an_ellipse_capture_are_ellipses() {
        use captare_core::Rect;
        let logical = Rect::new(0, 0, 1920, 1080);
        let monitor = Monitor { name: "A".into(), description: String::new(), logical, physical_width: 1920, physical_height: 1080, scale: 1.0, refresh_mhz: 0, primary: true };
        let layout = Layout { monitors: vec![monitor] };
        let drawn = [RectF { x: 10.0, y: 20.0, w: 200.0, h: 100.0 }];
        let rect = Rect::new(10, 20, 200, 100);
        assert_eq!(earlier_areas(OverlayMode::Ellipse, &layout, &drawn), [(rect, Some(ellipse(drawn[0])))]);
        assert_eq!(earlier_areas(OverlayMode::Region, &layout, &drawn), [(rect, None)]);
    }

    #[test]
    fn a_dragged_toolbar_keeps_its_place_on_the_next_monitor() {
        use captare_core::Rect;
        let (a, b) = (Rect::new(0, 0, 1920, 1080), Rect::new(-1280, 200, 1280, 720));
        let size = (720.0, 80.0);
        // Corners stay corners, the middle stays the middle.
        assert_eq!(super::same_place((0.0, 0.0), size, a, b), (-1280.0, 200.0));
        assert_eq!(super::same_place((1200.0, 1000.0), size, a, b), (-720.0, 840.0));
        assert_eq!(super::same_place((600.0, 500.0), size, a, b), (-1000.0, 520.0));
        // Dragged partly off the screen: fully visible on the next one.
        assert_eq!(super::same_place((1800.0, -30.0), size, a, b), (-720.0, 200.0));
        // Wider than the monitor: from its left edge.
        assert_eq!(super::same_place((600.0, 0.0), (1500.0, 80.0), a, b).0, -1280.0);
    }

    #[test]
    fn a_drag_holds_the_pixels_under_both_ends() {
        use super::{Handle, RectF, drag_rect, preset_rect, resized, square_rect};
        let r = |x: f32, y: f32, w: f32, h: f32| RectF { x, y, w, h };
        // Down-right and up-left from the same pixel take the same pixels.
        assert_eq!(drag_rect((10.0, 10.0), (20.0, 15.0)), r(10.0, 10.0, 11.0, 6.0));
        assert_eq!(drag_rect((20.7, 15.2), (10.4, 10.9)), r(10.0, 10.0, 11.0, 6.0));
        // To the last pixel of a 1920×1080 screen (where the pointer stops): the whole width.
        assert_eq!(drag_rect((0.0, 0.0), (1919.0, 1079.0)), r(0.0, 0.0, 1920.0, 1080.0));
        // Left of the primary monitor (negative coordinates).
        assert_eq!(drag_rect((-0.5, 5.0), (-10.2, 5.0)), r(-11.0, 5.0, 11.0, 1.0));
        // Shift: a square on the pointer's side of the anchor.
        assert_eq!(square_rect((10.0, 10.0), (4.0, 30.0)), r(-10.0, 10.0, 21.0, 21.0));
        assert_eq!(square_rect((10.0, 10.0), (14.0, 12.0)), r(10.0, 10.0, 5.0, 5.0));
        // Alt: a preset from the anchor's pixel, exactly its size either way.
        assert_eq!(preset_rect((100.0, 100.0), (150.0, 160.0), (64.0, 48.0)), r(100.0, 100.0, 64.0, 48.0));
        assert_eq!(preset_rect((100.0, 100.0), (50.0, 40.0), (64.0, 48.0)), r(37.0, 53.0, 64.0, 48.0));
        // Resizing keeps the grab offset, moves by whole units and turns over past the far edge.
        let o = r(100.0, 100.0, 50.0, 40.0);
        assert_eq!(resized(o, Handle::E, (9.6, 3.0)), r(100.0, 100.0, 60.0, 40.0));
        assert_eq!(resized(o, Handle::NW, (-5.0, -5.0)), r(95.0, 95.0, 55.0, 45.0));
        assert_eq!(resized(o, Handle::W, (70.0, 0.0)), r(150.0, 100.0, 20.0, 40.0));
        assert_eq!(resized(o, Handle::S, (0.0, -40.0)), r(100.0, 100.0, 50.0, 1.0));
    }

    #[test]
    fn a_ctrl_drag_leaves_room_for_another_region() {
        let settings = |multi_region| RegionSettings { multi_region, confirm_on_release: true, ..Default::default() };
        let captures = |multi_region, mode, held| captures_on_release(&settings(multi_region), mode, false, held);
        assert!(!captures(true, OverlayMode::Region, true));
        assert!(captures(true, OverlayMode::Region, false));
        // Ctrl adds nothing while Multiple Regions is off, or where one area is taken.
        assert!(captures(false, OverlayMode::Region, true));
        assert!(captures(true, OverlayMode::Select, true));
    }

    #[test]
    fn arrow_keys_keep_the_area_on_the_screens() {
        use super::{RectF, nudged};
        let b = captare_core::Rect::new(-1280, 0, 3200, 1080);
        let r = |x: f32, y: f32, w: f32, h: f32| RectF { x, y, w, h };
        let s = r(100.0, 100.0, 200.0, 100.0);
        assert_eq!(nudged(s, (10.0, -1.0), false, b), r(110.0, 99.0, 200.0, 100.0));
        // Against an edge it stops there, keeping its size.
        assert_eq!(nudged(r(-1275.0, 2.0, 200.0, 100.0), (-10.0, -10.0), false, b), r(-1280.0, 0.0, 200.0, 100.0));
        assert_eq!(nudged(r(1715.0, 975.0, 200.0, 100.0), (10.0, 10.0), false, b), r(1720.0, 980.0, 200.0, 100.0));
        // Alt: grows up to the edge, never thinner than one unit.
        assert_eq!(nudged(r(1715.0, 975.0, 200.0, 100.0), (10.0, 10.0), true, b), r(1715.0, 975.0, 205.0, 105.0));
        assert_eq!(nudged(r(100.0, 100.0, 1.0, 5.0), (-10.0, -10.0), true, b), r(100.0, 100.0, 1.0, 1.0));
    }

    #[test]
    fn snaps_to_the_nearest_preset_in_physical_pixels() {
        let sizes = [[1280, 720], [1920, 1080], [800, 600]];
        assert_eq!(super::snap_size((1000.0, 560.0), &sizes, 1.25), (1024.0, 576.0));
        assert_eq!(super::snap_size((700.0, 500.0), &sizes, 1.0), (800.0, 600.0));
        assert_eq!(super::snap_size((10.0, 10.0), &[], 1.0), (10.0, 10.0));
    }
}
