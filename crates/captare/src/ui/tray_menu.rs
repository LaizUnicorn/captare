//! The tray menu as a small popup window in Captare's own look: on Windows (instead of the
//! plain system menu) and for the XEmbed tray icon (X11 trays have no menu protocol).
//! Same entries as the other tray menus ([`crate::tray::menu_model`]), with icons, a
//! header with quick capture buttons, and submenus that open in place with a back row,
//! so the window never needs room beside it.
//!
//! It closes after an item ran, on Esc, when the icon is clicked again, when another
//! window is clicked (Windows), or when the pointer has left it for a moment.

use std::time::{Duration, Instant};

use gpui::{App, Bounds, Context, ElementId, MouseButton, SharedString, Window, WindowBounds, WindowHandle, WindowKind, WindowOptions, div, point, prelude::*, px, size};

use captare_core::{AfterCaptureTask, HotkeyAction};

use crate::command::Command;
use crate::i18n::tr;
use crate::state::AppState;
use crate::theme::{Theme, with_alpha};
use crate::tray::Entry;
use crate::ui::widgets::*;

const WIDTH: f32 = 300.0;
const ROW: f32 = 32.0;
const SEP: f32 = 9.0;
/// The header: title row and quick capture buttons.
const HEADER: f32 = 104.0;
const MAX_H: f32 = 640.0;

/// A menu row resolved against the current config.
enum Row {
    Run { label: SharedString, icon: &'static str, enabled: bool, cmd: Command },
    Toggle { label: SharedString, checked: bool, task: AfterCaptureTask },
    Sub { label: SharedString, icon: &'static str, items: Vec<Row> },
    Sep,
}

fn cmd_icon(cmd: &Command) -> &'static str {
    match cmd {
        Command::ShowMain { page: Some(_) } => "settings",
        Command::ShowMain { page: None } => "home",
        _ => "image",
    }
}

/// A submenu's icon: the icon of what it opens with (a group of groups: tools).
fn sub_icon(items: &[Entry]) -> &'static str {
    match items.first() {
        Some(Entry::Action(a)) => crate::ui::main_window::action_icon(a),
        Some(Entry::Sub(..)) => "tools",
        Some(Entry::Toggle(_)) => "check",
        _ => "more",
    }
}

fn rows(entries: Vec<Entry>, cx: &App) -> Vec<Row> {
    let cfg = AppState::config(cx);
    let recording = crate::ui::recording::is_recording(cx);
    entries
        .into_iter()
        .filter_map(|e| {
            Some(match e {
                Entry::Separator => Row::Sep,
                Entry::Action(a) => {
                    let enabled = !matches!(a, HotkeyAction::StopRecording | HotkeyAction::PauseRecording | HotkeyAction::AbortRecording) || recording;
                    Row::Run { label: crate::i18n::action_label(&a).into(), icon: crate::ui::main_window::action_icon(&a), enabled, cmd: Command::run(a) }
                }
                Entry::Cmd(label, cmd) => Row::Run { label: label.into(), icon: cmd_icon(&cmd), enabled: true, cmd },
                Entry::Toggle(task) => Row::Toggle { label: tr(task.label()).into(), checked: cfg.task.after_capture.contains(&task), task },
                Entry::Sub(label, items) => Row::Sub { label: label.into(), icon: sub_icon(&items), items: rows(items, cx) },
                Entry::Workflows => {
                    let items: Vec<Row> = cfg
                        .workflows
                        .iter()
                        .filter(|w| w.enabled)
                        .map(|w| Row::Run { label: w.name.clone().into(), icon: "workflow", enabled: true, cmd: Command::run(HotkeyAction::RunWorkflow(w.name.clone())) })
                        .collect();
                    if items.is_empty() {
                        return None;
                    }
                    Row::Sub { label: tr("Workflows").into(), icon: "workflow", items }
                }
            })
        })
        .collect()
}

fn height(items: &[Row]) -> f32 {
    items.iter().map(|r| if matches!(r, Row::Sep) { SEP } else { ROW }).sum::<f32>() + 12.0
}

/// Height of the level at `path` (the top level has the header, others a back row).
#[cfg(windows)]
fn level_height(all: &[Row], path: &[usize]) -> f32 {
    let mut level = all;
    for &i in path {
        match level.get(i) {
            Some(Row::Sub { items, .. }) => level = items,
            _ => break,
        }
    }
    height(level) + if path.is_empty() { HEADER } else { ROW }
}

/// The tallest level, so the window fits every submenu without resizing.
#[cfg_attr(windows, allow(dead_code))]
fn max_height(items: &[Row], depth: usize) -> f32 {
    let own = height(items) + if depth > 0 { ROW } else { 0.0 };
    items.iter().filter_map(|r| if let Row::Sub { items, .. } = r { Some(max_height(items, depth + 1)) } else { None }).fold(own, f32::max)
}

pub struct TrayMenu {
    /// Indices of the open submenus.
    path: Vec<usize>,
    opened: Instant,
    last_hover: Option<Instant>,
    /// The popup has had the focus (it closes when it loses it).
    was_active: bool,
    focus: gpui::FocusHandle,
    /// Opened above the click (taskbar at the bottom): resizing keeps the bottom edge.
    #[cfg_attr(not(windows), allow(dead_code))]
    upward: bool,
}

impl TrayMenu {
    fn close(window: &mut Window) {
        window.remove_window();
    }

    /// Move into or out of a submenu.
    fn go(&mut self, path: Vec<usize>, window: &mut Window, cx: &mut Context<Self>) {
        self.path = path;
        self.fit(window, cx);
        cx.notify();
    }

    /// Windows: size the popup to the shown level (other systems size it once for the
    /// tallest level).
    #[cfg(windows)]
    fn fit(&self, window: &mut Window, cx: &App) {
        use windows::Win32::Foundation::{HWND, RECT};
        use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos};
        let h = level_height(&rows(crate::tray::menu_model(), cx), &self.path).min(MAX_H);
        let Some(hwnd) = crate::ui::overlay::win32_handle(window) else { return };
        let s = window.scale_factor();
        let hwnd = HWND(hwnd as *mut _);
        let mut r = RECT::default();
        // SAFETY: the handle is this live window's; the rectangle is a valid out pointer.
        if unsafe { GetWindowRect(hwnd, &mut r) }.is_err() {
            return;
        }
        // gpui resizes (keeping the top left corner) so it draws at the new size; a menu
        // above the taskbar then moves up to keep its bottom edge.
        window.resize(gpui::size(px(WIDTH), px(h)));
        if self.upward {
            let new_h = (h * s).round() as i32;
            // SAFETY: as above.
            unsafe {
                let _ = SetWindowPos(hwnd, None, r.left, r.bottom - new_h, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS);
            }
        }
    }

    #[cfg(not(windows))]
    fn fit(&self, _: &mut Window, _: &App) {}
}

impl Render for TrayMenu {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx).clone();
        let all = rows(crate::tray::menu_model(), cx);
        // Walk down the open submenus.
        let mut level: &[Row] = &all;
        let mut title: Option<SharedString> = None;
        for &i in &self.path {
            match level.get(i) {
                Some(Row::Sub { label, items, .. }) => {
                    title = Some(label.clone());
                    level = items;
                }
                _ => break,
            }
        }
        if window.is_window_hovered() {
            self.last_hover = Some(Instant::now());
        }
        let mut list = div().id("tray-menu-list").flex().flex_col().p(px(6.0)).flex_1().min_h_0();
        if let Some(title) = title {
            list = list.child(
                row_base("tray-back".into(), &t)
                    .child(icon("chevron-left", t.text_muted, 16.0))
                    .child(div().flex_1().truncate().font_weight(gpui::FontWeight::SEMIBOLD).child(title))
                    .on_click(cx.listener(|v, _, window, cx| {
                        let mut p = v.path.clone();
                        p.pop();
                        v.go(p, window, cx);
                    })),
            );
        }
        for (i, r) in level.iter().enumerate() {
            let id: ElementId = ElementId::Name(format!("tray-{}-{i}", self.path.iter().map(|p| p.to_string()).collect::<Vec<_>>().join(".")).into());
            list = list.child(match r {
                Row::Sep => div().h(px(SEP)).flex_none().flex().items_center().px_2().child(div().h(px(1.0)).w_full().bg(with_alpha(t.border, 0.8))).into_any_element(),
                Row::Run { label, icon: ic, enabled, cmd } => {
                    let cmd = cmd.clone();
                    let d = row_base(id, &t).child(icon(ic, t.text_muted, 16.0)).child(div().flex_1().truncate().child(label.clone()));
                    if *enabled {
                        d.on_click(move |_, window, cx| {
                            AppState::get(cx).commands.from("the tray menu").send(cmd.clone());
                            TrayMenu::close(window);
                        })
                        .into_any_element()
                    } else {
                        d.opacity(0.45).cursor_default().into_any_element()
                    }
                }
                Row::Toggle { label, checked, task } => {
                    let task = *task;
                    row_base(id, &t)
                        .child(div().w(px(16.0)).when(*checked, |d| d.child(icon("check", t.accent, 16.0))))
                        .child(div().flex_1().truncate().child(label.clone()))
                        .child(mini_switch(*checked, &t))
                        .on_click(cx.listener(move |_, _, _, cx| {
                            let mut tasks = AppState::config(cx).task.after_capture.clone();
                            crate::tray::toggle_task(&mut tasks, task);
                            AppState::get(cx).commands.from("the tray menu").send(Command::SetAfterCapture { tasks });
                            cx.notify();
                        }))
                        .into_any_element()
                }
                Row::Sub { label, icon: ic, .. } => row_base(id, &t)
                    .child(icon(ic, t.text_muted, 16.0))
                    .child(div().flex_1().truncate().child(label.clone()))
                    .child(icon("chevron-right", t.text_muted, 14.0))
                    .on_click(cx.listener(move |v, _, window, cx| {
                        let mut p = v.path.clone();
                        p.push(i);
                        v.go(p, window, cx);
                    }))
                    .into_any_element(),
            });
        }
        window_root(&t)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|v, ev: &gpui::KeyDownEvent, window, cx| match ev.keystroke.key.as_str() {
                "escape" if !v.path.is_empty() => {
                    let mut p = v.path.clone();
                    p.pop();
                    v.go(p, window, cx);
                }
                "escape" => TrayMenu::close(window),
                _ => {}
            }))
            .border_1()
            .border_color(t.border)
            .text_sm()
            .on_mouse_down(MouseButton::Right, |_, w, _| TrayMenu::close(w))
            .when(self.path.is_empty(), |d| d.child(header(&t, cx)))
            .child(crate::ui::scroll::scrolls("tray-menu-list", list))
    }
}

/// The app's name and the most used actions as big buttons, like the main window's home.
fn header(t: &Theme, cx: &App) -> gpui::Div {
    use captare_core::CaptureKind as C;
    let recording = crate::ui::recording::is_recording(cx);
    let record = if recording { HotkeyAction::StopRecording } else { HotkeyAction::ScreenRecord };
    let tiles = [HotkeyAction::Capture(C::Region), HotkeyAction::Capture(C::Fullscreen), record, HotkeyAction::OpenHistory];
    let mut row = div().flex().gap_1p5();
    for (i, a) in tiles.into_iter().enumerate() {
        let hover = t.surface_hover;
        let label: SharedString = match &a {
            HotkeyAction::Capture(C::Region) => tr("Region").into(),
            HotkeyAction::Capture(C::Fullscreen) => tr("Screen").into(),
            HotkeyAction::StopRecording => tr("Stop").into(),
            HotkeyAction::ScreenRecord => tr("Record").into(),
            _ => tr("History").into(),
        };
        let color = if matches!(a, HotkeyAction::StopRecording) { t.danger } else { t.accent };
        let cmd = Command::run(a.clone());
        row = row.child(
            div()
                .id(ElementId::Name(format!("tray-tile-{i}").into()))
                .flex_1()
                .h(px(54.0))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_1()
                .rounded(px(t.radius + 2.0))
                .bg(t.surface)
                .border_1()
                .border_color(with_alpha(t.border, 0.6))
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .child(icon(crate::ui::main_window::action_icon(&a), color, 18.0))
                .child(div().text_xs().text_color(t.text_muted).child(label))
                .on_click(move |_, window, cx| {
                    AppState::get(cx).commands.from("the tray menu").send(cmd.clone());
                    TrayMenu::close(window);
                }),
        );
    }
    div()
        .flex_none()
        .flex()
        .flex_col()
        .gap_2()
        .px(px(10.0))
        .pt(px(10.0))
        .pb(px(8.0))
        .border_b_1()
        .border_color(t.border)
        .bg(t.bg_alt)
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(crate::ui::csd::app_icon(18.0))
                .child(div().flex_1().font_weight(gpui::FontWeight::SEMIBOLD).child("Captare"))
                .when(recording, |d| d.child(div().text_xs().text_color(t.danger).child(tr("Recording")))),
        )
        .child(row)
}

/// A small read-only switch for toggle rows (the row itself toggles).
fn mini_switch(on: bool, t: &Theme) -> gpui::Div {
    div()
        .w(px(26.0))
        .h(px(14.0))
        .flex_none()
        .rounded_full()
        .p(px(2.0))
        .flex()
        .when(on, |d| d.justify_end())
        .bg(if on { t.accent } else { with_alpha(t.text_muted, 0.35) })
        .child(div().size(px(10.0)).rounded_full().bg(gpui::rgba(0xffffffff)))
}

fn row_base(id: ElementId, t: &Theme) -> gpui::Stateful<gpui::Div> {
    let hover = with_alpha(t.accent, 0.14);
    div().id(id).h(px(ROW)).flex_none().flex().items_center().gap_2p5().px_2p5().rounded(px(t.radius)).cursor_pointer().hover(move |s| s.bg(hover))
}

struct OpenMenu(Option<WindowHandle<TrayMenu>>);
impl gpui::Global for OpenMenu {}

/// Close the popup if it is open; returns whether it was.
pub fn close(cx: &mut App) -> bool {
    let Some(h) = cx.try_global::<OpenMenu>().and_then(|m| m.0) else { return false };
    cx.set_global(OpenMenu(None));
    h.update(cx, |_, w, _| w.remove_window()).is_ok()
}

/// Open the menu near `(x, y)` (screen coordinates of the click on the icon), flipped
/// to stay on the screen (panels at the bottom open it upwards).
pub fn open(x: i32, y: i32, cx: &mut App) {
    if close(cx) {
        return;
    }
    let all = rows(crate::tray::menu_model(), cx);
    #[cfg(windows)]
    let h = level_height(&all, &[]).min(MAX_H);
    #[cfg(not(windows))]
    let h = (max_height(&all, 0) + HEADER).min(MAX_H);
    let (x, y) = (x as f32, y as f32);
    let displays = cx.displays();
    let holds = |d: &&std::rc::Rc<dyn gpui::PlatformDisplay>| {
        let b = d.bounds();
        let (l, t) = (f32::from(b.origin.x), f32::from(b.origin.y));
        x >= l && y >= t && x < l + f32::from(b.size.width) && y < t + f32::from(b.size.height)
    };
    // The clicked monitor first: with different scaling the position can be on two.
    #[cfg(windows)]
    let clicked = captare_capture::work_areas().iter().find(|a| a.pointer).and_then(|a| crate::ui::overlay::match_display(&displays, &a.monitor));
    #[cfg(not(windows))]
    let clicked = None;
    let display = displays.iter().filter(|d| Some(d.id()) == clicked).find(holds).or_else(|| displays.iter().find(holds)).cloned();
    let (dl, dt, dr, db) = display
        .as_ref()
        .map(|d| {
            let b = d.bounds();
            let (l, t) = (f32::from(b.origin.x), f32::from(b.origin.y));
            (l, t, l + f32::from(b.size.width), t + f32::from(b.size.height))
        })
        .unwrap_or((0.0, 0.0, 1920.0, 1080.0));
    let left = if x + WIDTH > dr { x - WIDTH } else { x }.clamp(dl, (dr - WIDTH).max(dl));
    let upward = y + h > db;
    let top = if upward { y - h } else { y }.clamp(dt, (db - h).max(dt));
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(left), px(top)), size(px(WIDTH), px(h))))),
        titlebar: None,
        kind: WindowKind::PopUp,
        is_resizable: false,
        is_minimizable: false,
        is_movable: false,
        focus: true,
        show: true,
        display_id: display.map(|d| d.id()),
        app_id: Some(format!("{}.TrayMenu", captare_core::APP_ID)),
        ..Default::default()
    };
    let res = cx.open_window(opts, |window, cx| {
        cx.new(|cx| {
            let focus = cx.focus_handle();
            focus.focus(window, cx);
            TrayMenu { path: Vec::new(), opened: Instant::now(), last_hover: None, was_active: false, focus, upward }
        })
    });
    match res {
        Ok(handle) => {
            cx.set_global(OpenMenu(Some(handle)));
            // Close once the pointer has been away for a moment (never entered: longer).
            cx.spawn(async move |cx| {
                loop {
                    cx.background_executor().timer(Duration::from_millis(250)).await;
                    let keep = handle.update(cx, |v, w, _| {
                        if w.is_window_hovered() {
                            v.last_hover = Some(Instant::now());
                        }
                        // Clicking anywhere else takes the focus away: close, like a menu.
                        if w.is_window_active() {
                            v.was_active = true;
                        } else if v.was_active {
                            return false;
                        }
                        match v.last_hover {
                            Some(t) => t.elapsed() < Duration::from_millis(1200),
                            None => v.opened.elapsed() < Duration::from_secs(5),
                        }
                    });
                    match keep {
                        Ok(true) => {}
                        Ok(false) => {
                            let _ = handle.update(cx, |_, w, _| w.remove_window());
                            break;
                        }
                        Err(_) => break,
                    }
                }
            })
            .detach();
        }
        Err(e) => log::error!("cannot open the tray menu: {e:#}"),
    }
}
