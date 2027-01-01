//! The actions toolbar (ShareX's): a small bar that stays on the screen with a button for
//! each action chosen in Settings. The grip moves it, a middle click closes it, a right
//! click opens its menu, and files dropped on it are uploaded.

use gpui::{App, Bounds, Context, ElementId, ExternalPaths, Global, MouseButton, Pixels, Point, Size, Window, WindowBounds, WindowHandle, WindowKind, WindowOptions, div, point, prelude::*, px, size};

use captare_core::HotkeyAction;

use crate::command::Command;
use crate::menu_model::{buttons, offered_here};
use crate::state::AppState;
use crate::theme::{Theme, with_alpha};
use crate::ui::main_window::{action_icon, same_group};
use crate::ui::widgets::*;

const BUTTON: f32 = 34.0;
const GRIP: f32 = 20.0;
const PAD: f32 = 4.0;
const DIVIDER: f32 = 9.0;
/// Distance from the screen's corner where it first opens.
const MARGIN: f32 = 12.0;

struct ToolbarHandle(Option<WindowHandle<Toolbar>>);
impl Global for ToolbarHandle {}

struct Toolbar {
    /// As the window is now; the settings may have changed since.
    size: Size<Pixels>,
    /// Whether it stays on top now (Windows: its z-order; elsewhere: the kind of window it
    /// was opened as).
    on_top: bool,
    /// Counts moves, so only the last one is saved.
    moves: u64,
}

pub fn is_open(cx: &App) -> bool {
    cx.try_global::<ToolbarHandle>().is_some_and(|h| h.0.is_some())
}

/// Show the toolbar, or close it when it is open.
pub fn toggle(cx: &mut App) {
    if is_open(cx) { close(cx) } else { open(cx) }
}

fn close(cx: &mut App) {
    if let Some(h) = cx.try_global::<ToolbarHandle>().and_then(|h| h.0) {
        let _ = h.update(cx, |_, w, _| w.remove_window());
    }
    cx.set_global(ToolbarHandle(None));
    crate::app::sync_tray(cx);
    // The Show Toolbar switch in Settings reads whether it is open.
    cx.refresh_windows();
}

/// Whether a thin line separates button `i` from the one before it: another kind of action.
fn divided(actions: &[HotkeyAction], i: usize) -> bool {
    i > 0 && !same_group(&actions[i - 1], &actions[i])
}

fn bar_size(actions: &[HotkeyAction]) -> Size<Pixels> {
    let dividers = (0..actions.len()).filter(|&i| divided(actions, i)).count();
    // Without any action there is one button that leads to the settings.
    let w = 2.0 * PAD + 2.0 + GRIP + actions.len().max(1) as f32 * BUTTON + dividers as f32 * DIVIDER;
    size(px(w), px(BUTTON + 2.0 * PAD + 2.0))
}

/// The areas windows can be in (without taskbars where known), the main one first.
fn areas(cx: &App) -> Vec<Bounds<Pixels>> {
    #[cfg(windows)]
    let mut v: Vec<Bounds<Pixels>> = {
        let mut all = captare_capture::work_areas();
        all.sort_by_key(|a| !a.monitor.primary);
        let f = |n: i32| px(n as f32);
        all.into_iter().map(|a| Bounds::new(point(f(a.area.x), f(a.area.y)), size(f(a.area.w), f(a.area.h)))).collect()
    };
    #[cfg(not(windows))]
    let mut v: Vec<Bounds<Pixels>> = {
        let mut l = crate::ui::window::known_layout().map(|l| l.monitors).unwrap_or_default();
        l.sort_by_key(|m| !m.primary);
        l.iter().map(crate::ui::window::monitor_area).collect()
    };
    if v.is_empty() {
        v.extend(crate::ui::window::primary_area(cx));
    }
    v
}

/// Where a bar of size `s` goes: `saved`, moved into the area it is in (the first one when
/// that monitor is gone), or the bottom right corner.
fn place(saved: Option<[i32; 2]>, s: Size<Pixels>, areas: &[Bounds<Pixels>]) -> Point<Pixels> {
    let Some(first) = areas.first() else { return point(px(100.0), px(100.0)) };
    let corner = |a: &Bounds<Pixels>| point(a.right() - s.width - px(MARGIN), a.bottom() - s.height - px(MARGIN));
    let Some([x, y]) = saved else { return corner(first) };
    let p = point(px(x as f32), px(y as f32));
    let middle = point(p.x + s.width / 2.0, p.y + s.height / 2.0);
    let bar = Bounds::new(p, s);
    match areas.iter().find(|a| a.contains(&middle)).or_else(|| areas.iter().find(|a| a.intersects(&bar))) {
        Some(a) => point(p.x.min(a.right() - s.width).max(a.left()), p.y.min(a.bottom() - s.height).max(a.top())),
        None => corner(first),
    }
}

pub fn open(cx: &mut App) {
    if is_open(cx) {
        return;
    }
    let c = AppState::config(cx).actions_toolbar.clone();
    let s = bar_size(&offered_here(&c.actions));
    let origin = place(c.position, s, &areas(cx));
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(origin, s))),
        titlebar: None,
        kind: if c.stay_on_top || cfg!(windows) { WindowKind::PopUp } else { WindowKind::Normal },
        focus: false,
        show: true,
        is_movable: true,
        is_resizable: false,
        is_minimizable: false,
        app_id: Some(format!("{}.Toolbar", captare_core::APP_ID)),
        icon: crate::icon::window_icon(),
        window_decorations: Some(gpui::WindowDecorations::Client),
        // The bar is round: without this its corners are white.
        #[cfg(windows)]
        windows_window_background: gpui::WindowsWindowBackground::Transparent,
        #[cfg(target_os = "linux")]
        linux_window_background: gpui::LinuxWindowBackground::Transparent,
        ..Default::default()
    };
    let res = cx.open_window(opts, |window, cx| {
        cx.new(|cx| {
            cx.observe_window_bounds(window, |v: &mut Toolbar, window, cx| v.moved(window, cx)).detach();
            cx.on_release(|_, cx| {
                // Closed by the system (Alt+F4): the menus must not call it open.
                cx.defer(|cx| {
                    let gone = cx.try_global::<ToolbarHandle>().and_then(|h| h.0).is_some_and(|h| h.update(cx, |_, _, _| ()).is_err());
                    if gone {
                        close(cx);
                    }
                });
            })
            .detach();
            Toolbar {
                size: s,
                // Windows: `toast_window` below puts it on top; it is set right after.
                on_top: cfg!(windows) || c.stay_on_top,
                moves: 0,
            }
        })
    });
    match res {
        Ok(h) => {
            #[cfg(windows)]
            if let Some(hwnd) = h.update(cx, |_, window, _| crate::ui::overlay::win32_handle(window)).ok().flatten() {
                cx.spawn(async move |cx| {
                    captare_capture::frameless_window(hwnd);
                    // Never takes the focus, so "Active Window" means the user's window.
                    captare_capture::toast_window(hwnd);
                    // That made it topmost, possibly after the first render already
                    // applied "Stay on Top" off: apply the setting again now.
                    let _ = h.update(cx, |v, _, cx| {
                        let on = AppState::config(cx).actions_toolbar.stay_on_top;
                        if !on {
                            captare_capture::set_topmost(hwnd, false);
                        }
                        v.on_top = on;
                        cx.notify();
                    });
                })
                .detach();
                if !crate::debug_hooks::flash_visible_to_capture() {
                    captare_capture::exclude_from_capture(hwnd);
                }
            }
            log::info!("actions toolbar opened with {} button(s)", c.actions.len());
            cx.set_global(ToolbarHandle(Some(h)));
            crate::app::sync_tray(cx);
            cx.refresh_windows();
        }
        Err(e) => log::error!("cannot open the actions toolbar: {e:#}"),
    }
}

impl Toolbar {
    /// Remember where it was left, once it stays there.
    fn moved(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Wayland doesn't tell windows where they are.
        #[cfg(target_os = "linux")]
        if captare_capture::session_kind() != captare_capture::SessionKind::X11 {
            return;
        }
        let o = window.bounds().origin;
        let at = [f32::from(o.x).round() as i32, f32::from(o.y).round() as i32];
        self.moves += 1;
        let this_move = self.moves;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(600)).await;
            let _ = this.update(cx, |v, cx| {
                // Where Captare itself put it is no choice of the user's.
                let own = place(AppState::config(cx).actions_toolbar.position, v.size, &areas(cx));
                let there = (f32::from(own.x) - at[0] as f32).abs() < 2.0 && (f32::from(own.y) - at[1] as f32).abs() < 2.0;
                if v.moves == this_move && !there {
                    AppState::update_config(cx, |c| c.actions_toolbar.position = Some(at));
                }
            });
        })
        .detach();
    }

    /// Bring the window in line with the settings: its width and whether it stays on top.
    fn follow_settings(&mut self, want: Size<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        if self.size != want {
            self.size = want;
            #[cfg(windows)]
            if let Some(hwnd) = crate::ui::overlay::win32_handle(window) {
                // Not gpui's resizing: it adds the frame this window doesn't have.
                let (old, scale) = (window.bounds().origin, window.scale_factor());
                let new = place(AppState::config(cx).actions_toolbar.position, want, &areas(cx));
                let n = |p: Pixels| (f32::from(p) * scale).round() as i32;
                let (dx, dy, w, h) = (n(new.x - old.x), n(new.y - old.y), n(want.width), n(want.height));
                cx.spawn(async move |_, _| captare_capture::move_and_size(hwnd, dx, dy, w, h)).detach();
            }
            #[cfg(not(windows))]
            cx.defer_in(window, move |_, window, _| window.resize(want));
        }
        #[cfg(windows)]
        {
            let on_top = AppState::config(cx).actions_toolbar.stay_on_top;
            if self.on_top != on_top
                && let Some(hwnd) = crate::ui::overlay::win32_handle(window)
            {
                self.on_top = on_top;
                cx.spawn(async move |_, _| captare_capture::set_topmost(hwnd, on_top)).detach();
            }
        }
        #[cfg(not(windows))]
        {
            let on_top = AppState::config(cx).actions_toolbar.stay_on_top;
            if self.on_top != on_top {
                // Here staying on top is the kind of window, fixed when it opens: open it
                // again (at the same place) to follow the setting.
                self.on_top = on_top;
                cx.defer(|cx| {
                    close(cx);
                    open(cx);
                });
            }
        }
    }
}

impl Render for Toolbar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx).clone();
        let c = AppState::config(cx).actions_toolbar.clone();
        let actions = offered_here(&c.actions);
        self.follow_settings(bar_size(&actions), window, cx);
        let locked = c.lock_position;
        let shown = buttons(&actions, cx);
        let a = t.accent;
        let mut bar = div()
            .id("actions-toolbar")
            .size_full()
            .flex()
            .items_center()
            .p(px(PAD))
            .rounded(px(t.radius + 4.0))
            .bg(t.bg)
            .border_1()
            .border_color(t.border)
            .text_color(t.text)
            .theme_font(&t)
            .drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(with_alpha(a, 0.25)).border_color(a))
            .on_drop(|paths: &ExternalPaths, _, cx| crate::pipeline::upload_dropped(paths, None, cx))
            .on_mouse_down(MouseButton::Middle, |_, _, cx| cx.defer(close))
            .on_mouse_up(MouseButton::Right, |ev, window, cx| {
                let p = window.bounds().origin + ev.position;
                cx.defer(move |cx| crate::ui::tray_menu::open_toolbar_menu(f32::from(p.x) as i32, f32::from(p.y) as i32, cx));
            })
            .child(
                div()
                    .id("toolbar-grip")
                    .w(px(GRIP))
                    .h_full()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(!locked, |d| d.cursor_move().on_mouse_down(MouseButton::Left, |_, w, _| w.start_window_move()))
                    .child(icon(if locked { "lock" } else { "grip" }, t.text_muted, 14.0)),
            );
        if shown.is_empty() {
            bar = bar.child(
                tile("toolbar-add".into(), "plus", t.accent, &t)
                    .tooltip(text_tooltip(crate::i18n::tr("Edit Buttons…")))
                    .on_click(|_, _, cx| AppState::get(cx).commands.send(Command::ShowSetting { search: crate::i18n::tr("Actions Toolbar").into() })),
            );
        }
        for (i, action) in shown.into_iter().enumerate() {
            if divided(&actions, i) {
                bar = bar.child(div().w(px(DIVIDER)).flex_none().flex().justify_center().child(div().w(px(1.0)).h(px(20.0)).bg(t.border)));
            }
            let stop = action == HotkeyAction::StopRecording;
            bar = bar.child(
                tile(ElementId::Name(format!("toolbar-{i}").into()), action_icon(&action), if stop { t.danger } else { t.text }, &t)
                    .tooltip(text_tooltip(crate::i18n::action_label(&action)))
                    .on_click(move |_, _, cx| AppState::get(cx).commands.from("the actions toolbar").send(Command::run(action.clone()))),
            );
        }
        bar
    }
}

fn tile(id: ElementId, ic: &'static str, color: gpui::Rgba, t: &Theme) -> gpui::Stateful<gpui::Div> {
    let hover = t.surface_hover;
    div().id(id).size(px(BUTTON)).flex_none().flex().items_center().justify_center().rounded(px(t.radius)).cursor_pointer().hover(move |s| s.bg(hover)).active(|s| s.opacity(0.8)).child(icon(ic, color, 18.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use captare_core::CaptureKind as C;
    use captare_core::config::ActionsToolbar;

    fn area(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
    }

    #[test]
    fn it_opens_where_it_was_left_and_always_on_a_screen() {
        let s = size(px(200.0), px(40.0));
        let two = [area(0.0, 0.0, 1000.0, 700.0), area(1000.0, 0.0, 800.0, 600.0)];
        assert_eq!(place(None, s, &two), point(px(788.0), px(648.0)));
        assert_eq!(place(Some([1100, 50]), s, &two), point(px(1100.0), px(50.0)));
        // Partly off the edge: moved in.
        assert_eq!(place(Some([-50, 690]), s, &two), point(px(0.0), px(660.0)));
        // Its monitor is gone: back to the corner.
        assert_eq!(place(Some([1100, 50]), s, &two[..1]), point(px(788.0), px(648.0)));
    }

    #[test]
    fn kinds_of_actions_are_divided() {
        let a = ActionsToolbar::default_actions();
        // Captures | recording | uploads.
        assert_eq!((0..a.len()).filter(|&i| divided(&a, i)).collect::<Vec<_>>(), [2, 3]);
        let one = bar_size(&[HotkeyAction::Capture(C::Region)]);
        assert_eq!(bar_size(&[]), one);
        assert_eq!(bar_size(&a).width - one.width, px(4.0 * BUTTON + 2.0 * DIVIDER));
    }
}
