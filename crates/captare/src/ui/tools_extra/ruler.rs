//! The classic on-screen ruler window.

use super::*;

struct Ruler {
    vertical: bool,
    cursor: Option<f32>,
    opacity: f32,
    focus: FocusHandle,
    /// Its length when the last turn had to shorten it: (as it was, as shown).
    shortened: Option<(f32, f32)>,
}

/// How long a ruler of `length` is after a turn, with `room` from its corner to the screen's
/// edge: its buttons and grip are at the far end.
fn turned(length: f32, shortened: Option<(f32, f32)>, room: f32) -> f32 {
    let full = shortened.filter(|(_, shown)| (shown - length).abs() < 1.5).map_or(length, |(full, _)| full);
    full.min(room.max(200.0))
}

pub(super) fn open_ruler(cx: &mut App) {
    let origin = crate::ui::window::primary_area(cx).map(|b| b.center()).unwrap_or(point(px(400.0), px(300.0)));
    let bounds = Bounds::centered_at(origin, size(px(800.0), px(64.0)));
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: None,
        kind: crate::ui::window::tool_kind(),
        is_resizable: true,
        is_minimizable: false,
        focus: true,
        show: true,
        app_id: Some(format!("{}.Ruler", captare_core::APP_ID)),
        icon: crate::icon::window_icon(),
        window_decorations: Some(gpui::WindowDecorations::Client),
        window_min_size: Some(size(px(48.0), px(48.0))),
        // See-through (its opacity keys) and round corners on Windows too.
        #[cfg(windows)]
        windows_window_background: gpui::WindowsWindowBackground::Transparent,
        #[cfg(target_os = "linux")]
        linux_window_background: gpui::LinuxWindowBackground::Transparent,
        ..Default::default()
    };
    let res = cx.open_window(opts, |window, cx| {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        cx.new(|_| Ruler { vertical: false, cursor: None, opacity: 0.92, focus, shortened: None })
    });
    if let Err(e) = res {
        crate::pipeline::error(tr("Cannot open the window"), &e, cx);
    }
}

impl Ruler {
    fn toggle_orientation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.vertical = !self.vertical;
        let s = window.viewport_size();
        let (length, across) = if self.vertical { (s.width, s.height) } else { (s.height, s.width) };
        // (Wayland doesn't say where a window is: the whole screen counts there.)
        let room = window.display(cx).map(|d| (d.bounds(), window.bounds().origin)).map_or(f32::MAX, |(screen, at)| {
            let r = if self.vertical { screen.bottom() - at.y } else { screen.right() - at.x };
            f32::from(r) - 8.0
        });
        let length = f32::from(length);
        let new = turned(length, self.shortened, room);
        let full = turned(length, self.shortened, f32::MAX);
        self.shortened = (new < full).then_some((full, new));
        window.resize(if self.vertical { size(across, px(new)) } else { size(px(new), across) });
        cx.notify();
    }
}

impl Render for Ruler {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx).clone();
        let vertical = self.vertical;
        let vs = window.viewport_size();
        let len = if vertical { f32::from(vs.height) } else { f32::from(vs.width) };
        // Ticks, labels and the readout count physical (screen) pixels, not logical ones.
        let scale = window.scale_factor().max(0.01);
        let len_px = len * scale;
        let bg = with_alpha(t.surface, self.opacity);
        let tick = t.text;
        let accent = t.accent;
        let cursor = self.cursor;
        let mut root = div()
            .id("ruler")
            .track_focus(&self.focus)
            .size_full()
            .relative()
            .rounded_md()
            .bg(bg)
            .border_1()
            .border_color(with_alpha(t.border, 0.9))
            .text_color(t.text)
            .theme_font(&t)
            .cursor(gpui::CursorStyle::OpenHand)
            .on_key_down(cx.listener(|r, ev: &KeyDownEvent, w, cx| match ev.keystroke.key.as_str() {
                "escape" | "q" => w.remove_window(),
                "r" | "v" | "h" => r.toggle_orientation(w, cx),
                k if crate::ui::keys::zoom_out(k) => {
                    r.opacity = (r.opacity - 0.1).max(0.3);
                    cx.notify();
                }
                k if crate::ui::keys::zoom_in(k) => {
                    r.opacity = (r.opacity + 0.1).min(1.0);
                    cx.notify();
                }
                _ => {}
            }))
            .on_mouse_down(MouseButton::Left, |_, w, _| w.start_window_move())
            .on_mouse_move(cx.listener(move |r, ev: &MouseMoveEvent, _, cx| {
                let p = if vertical { f32::from(ev.position.y) } else { f32::from(ev.position.x) };
                r.cursor = Some(p);
                cx.notify();
            }))
            .child(
                canvas(
                    |_, _, _| {},
                    move |b, _, w, _| {
                        let mut i = 0u32;
                        while (i as f32) < len_px {
                            let at = i as f32 / scale;
                            let l = if i.is_multiple_of(100) {
                                22.0
                            } else if i.is_multiple_of(50) {
                                16.0
                            } else if i.is_multiple_of(10) {
                                10.0
                            } else {
                                5.0
                            };
                            let c = with_alpha(tick, if i.is_multiple_of(10) { 0.85 } else { 0.45 });
                            let q = if vertical {
                                Bounds::new(point(b.origin.x, b.origin.y + px(at)), size(px(l), px(1.0)))
                            } else {
                                Bounds::new(point(b.origin.x + px(at), b.origin.y), size(px(1.0), px(l)))
                            };
                            w.paint_quad(fill(q, c));
                            i += 5;
                        }
                        if let Some(p) = cursor {
                            let q = if vertical {
                                Bounds::new(point(b.origin.x, b.origin.y + px(p)), size(b.size.width, px(1.0)))
                            } else {
                                Bounds::new(point(b.origin.x + px(p), b.origin.y), size(px(1.0), b.size.height))
                            };
                            w.paint_quad(fill(q, accent));
                        }
                    },
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            );
        // Labels every 100 physical px.
        let mut i = 100u32;
        while (i as f32) / scale < len - 20.0 {
            let at = i as f32 / scale;
            let label = div().absolute().text_xs().text_color(t.text_muted).child(i.to_string());
            root = root.child(if vertical { label.top(px(at + 2.0)).left(px(24.0)) } else { label.left(px(at + 3.0)).top(px(20.0)) });
            i += 100;
        }
        let readout = cursor.map(|p| format!("{:.0} px", (p * scale).max(0.0))).unwrap_or_else(|| format!("{len_px:.0} px"));
        let controls = div()
            .absolute()
            .flex()
            .items_center()
            .gap_1()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(div().px_1().text_xs().font_family(crate::theme::mono_font()).child(readout))
            .child(icon_button("redo", tr("Rotate (R)"), &t).size(px(24.0)).on_click(cx.listener(|r, _, w, cx| r.toggle_orientation(w, cx))))
            .child(icon_button("close", tr("Close (Esc)"), &t).size(px(24.0)).on_click(|_, w, _| w.remove_window()));
        let controls = if vertical { controls.bottom(px(4.0)).right(px(2.0)).flex_col() } else { controls.right(px(18.0)).bottom(px(4.0)) };
        // Resize grip at the far end.
        let grip = div()
            .id("grip")
            .absolute()
            .bg(with_alpha(t.accent, 0.35))
            .cursor(if vertical { gpui::CursorStyle::ResizeUpDown } else { gpui::CursorStyle::ResizeLeftRight })
            .on_mouse_down(MouseButton::Left, move |_, w, cx| {
                cx.stop_propagation();
                w.start_window_resize(if vertical { ResizeEdge::Bottom } else { ResizeEdge::Right });
            });
        let grip = if vertical { grip.bottom_0().left_0().w_full().h(px(6.0)) } else { grip.right_0().top_0().h_full().w(px(6.0)) };
        root.child(controls).child(grip)
    }
}

#[cfg(test)]
mod tests {
    use super::turned;

    #[test]
    fn a_turned_ruler_stays_on_the_screen() {
        assert_eq!(turned(800.0, None, 1200.0), 800.0);
        assert_eq!(turned(800.0, None, 540.0), 540.0);
        // Turned back: as long as before, unless it was resized meanwhile.
        assert_eq!(turned(540.0, Some((800.0, 540.0)), 1200.0), 800.0);
        assert_eq!(turned(400.0, Some((800.0, 540.0)), 1200.0), 400.0);
        assert_eq!(turned(800.0, None, 10.0), 200.0);
    }
}
