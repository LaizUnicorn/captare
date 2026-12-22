//! The tray menu as a small popup window in Captare's own look: on Windows (instead of the
//! plain system menu) and for the XEmbed tray icon (X11 trays have no menu protocol).
//! Same entries as the other tray menus and the sidebar's ([`crate::menu_model`]), a header
//! with the buttons chosen in Settings, and submenus that open in place with a back row,
//! so the window never needs room beside it. The actions toolbar's menu looks the same.
//!
//! It closes after an item ran, on Esc, when the icon is clicked again, when another
//! window is clicked (Windows), or when the pointer has left it for a moment.

use std::time::{Duration, Instant};

use gpui::{App, Bounds, Context, ElementId, MouseButton, Window, WindowBounds, WindowHandle, WindowKind, WindowOptions, div, point, prelude::*, px, size};

use captare_core::HotkeyAction;

use crate::command::Command;
use crate::i18n::tr;
use crate::menu_model::{self, Entry, Item};
use crate::state::AppState;
use crate::theme::{Theme, with_alpha};
use crate::ui::menu::{detail_el, lead_icon, lead_slot};
use crate::ui::widgets::*;

/// Wide enough for the longest name with its shortcut.
const WIDTH: f32 = 368.0;
const TOOLBAR_MENU_WIDTH: f32 = 220.0;
/// The recording bar's frame rates (with monitor names).
const FRAME_RATE_MENU_WIDTH: f32 = 280.0;
const ROW: f32 = 28.0;
const SEP: f32 = 9.0;
/// The buttons at the top: how many are in a row, their height and the space between.
const PER_ROW: usize = 4;
const TILE: f32 = 54.0;
const TILE_GAP: f32 = 6.0;

/// Which menu the pop-up shows.
#[derive(Clone, Copy, PartialEq)]
enum Menu {
    Tray,
    Toolbar,
    /// The recording bar's frame rates, of [`FrameRateFor`]'s workflow.
    FrameRate { gif: bool, recording: bool },
}

/// The workflow whose recording the frame-rate menu is for.
#[derive(Default)]
struct FrameRateFor(Option<String>);

impl gpui::Global for FrameRateFor {}

impl Menu {
    fn width(self) -> f32 {
        match self {
            Menu::Tray => WIDTH,
            Menu::Toolbar => TOOLBAR_MENU_WIDTH,
            Menu::FrameRate { .. } => FRAME_RATE_MENU_WIDTH,
        }
    }
}

fn entries(menu: Menu, cx: &App) -> Vec<Entry> {
    match menu {
        Menu::Tray => menu_model::tray(cx),
        Menu::Toolbar => menu_model::toolbar(cx),
        Menu::FrameRate { gif, recording } => menu_model::frame_rates(gif, cx.try_global::<FrameRateFor>().and_then(|f| f.0.clone()), recording, cx),
    }
}

/// Height of the header: the title row and the buttons.
fn header_height(menu: Menu, cx: &App) -> f32 {
    if menu != Menu::Tray {
        return 0.0;
    }
    let rows = AppState::config(cx).general.tray_buttons.len().div_ceil(PER_ROW) as f32;
    42.0 + if rows > 0.0 { 2.0 + rows * (TILE + TILE_GAP) } else { 0.0 }
}

fn height(items: &[Entry]) -> f32 {
    items.iter().map(|r| if matches!(r, Entry::Separator) { SEP } else { ROW }).sum::<f32>() + 16.0
}

/// The entries at `path` (indices of the open submenus) and the submenu's name.
fn level(mut items: Vec<Entry>, path: &[usize]) -> (Vec<Entry>, Option<String>) {
    let mut title = None;
    for &i in path {
        match items.get(i) {
            Some(Entry::Item(it)) if it.items.is_some() => {
                title = Some(it.label.clone());
                items = it.submenu().unwrap_or_default();
            }
            _ => break,
        }
    }
    (items, title)
}

/// Height of the level at `path` (the top level has the header, others a back row).
fn level_height(menu: Menu, path: &[usize], cx: &App) -> f32 {
    let (items, title) = level(entries(menu, cx), path);
    height(&items) + if title.is_none() { header_height(menu, cx) } else { ROW }
}

pub struct TrayMenu {
    menu: Menu,
    /// Room on the screen: a longer level scrolls.
    #[cfg_attr(not(windows), allow(dead_code))]
    max_h: f32,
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
    /// top level; longer ones scroll).
    #[cfg(windows)]
    fn fit(&self, window: &mut Window, cx: &App) {
        use windows::Win32::Foundation::{HWND, RECT};
        use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, GetWindowRect, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos};
        let h = level_height(self.menu, &self.path, cx).min(self.max_h);
        let Some(hwnd) = crate::ui::overlay::win32_handle(window) else { return };
        let s = window.scale_factor();
        let hwnd = HWND(hwnd as *mut _);
        let (mut r, mut inner) = (RECT::default(), RECT::default());
        // SAFETY: the handle is this live window's; the rectangles are valid out pointers.
        if unsafe { GetWindowRect(hwnd, &mut r).and_then(|_| GetClientRect(hwnd, &mut inner)) }.is_err() {
            return;
        }
        let new_h = (h * s).round() as i32;
        let taller = new_h - inner.bottom;
        if taller.abs() <= 1 {
            return;
        }
        // gpui resizes (keeping the top left corner) so it draws at the new size; a menu
        // above the taskbar then moves up to keep its bottom edge.
        window.resize(gpui::size(px(self.menu.width()), px(h)));
        if self.upward {
            let hwnd = hwnd.0 as isize;
            // Later, like gpui's own resizing: Windows tells the window at once, while the
            // app is busy here.
            cx.spawn(async move |_| {
                // SAFETY: moves a window of this process; a closed one only fails.
                unsafe {
                    let _ = SetWindowPos(HWND(hwnd as *mut _), None, r.left, r.top - taller, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
                }
            })
            .detach();
        }
    }

    #[cfg(not(windows))]
    fn fit(&self, _: &mut Window, _: &App) {}
}

impl Render for TrayMenu {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx).clone();
        let (items, title) = level(entries(self.menu, cx), &self.path);
        let top = title.is_none();
        if window.is_window_hovered() {
            self.last_hover = Some(Instant::now());
        }
        let mut list = div().id("tray-menu-list").flex().flex_col().p(px(6.0)).flex_1().min_h_0();
        if let Some(title) = title {
            list = list.child(
                row_base("tray-back".into(), &t)
                    .child(lead_slot(icon("chevron-left", t.text_muted, 16.0).into_any_element()))
                    .child(div().flex_1().truncate().font_weight(gpui::FontWeight::SEMIBOLD).child(title))
                    .on_click(cx.listener(|v, _, window, cx| {
                        let mut p = v.path.clone();
                        p.pop();
                        v.go(p, window, cx);
                    })),
            );
        }
        for (i, e) in items.into_iter().enumerate() {
            let id = ElementId::Name(format!("tray-{}-{i}", self.path.iter().map(|p| p.to_string()).collect::<Vec<_>>().join(".")).into());
            list = list.child(match e {
                Entry::Separator => div().h(px(SEP)).flex_none().flex().items_center().px_2().child(div().h(px(1.0)).w_full().bg(with_alpha(t.border, 0.8))).into_any_element(),
                Entry::Header(h) => div()
                    .h(px(ROW))
                    .flex_none()
                    .flex()
                    .items_end()
                    .px_2p5()
                    .pb_1()
                    .text_xs()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(t.text_muted)
                    .child(h.to_uppercase())
                    .into_any_element(),
                Entry::Item(it) => self.row(id, i, it, &t, cx),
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
            .when(top && self.menu == Menu::Tray, |d| d.child(header(&t, cx)))
            // An id per level: each one opens at its top.
            .child(crate::ui::scroll::scrolls(ElementId::Name(format!("tray-list-{:?}", self.path).into()), list))
    }
}

impl TrayMenu {
    /// One entry: icon (highlighted while it is on), name, then what is chosen, the
    /// shortcut or the arrow of a submenu.
    fn row(&self, id: ElementId, i: usize, it: Item, t: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        let keep = it.keeps_open();
        let sub = it.items.is_some();
        let d = row_base(id, t)
            .child(lead_slot(lead_icon(it.checked, Some(it.icon), t.text_muted, t)))
            .child(div().flex_1().min_w(px(90.0)).truncate().child(it.label))
            .children(it.detail.map(|(text, tone)| detail_el(text.into(), tone, t).flex_shrink(1.0).min_w_0()))
            .children(it.shortcut.filter(|_| !sub).map(|s| div().flex_none().pl_2().text_xs().text_color(t.text_muted).child(s)))
            .when(sub, |d| d.child(icon("chevron-right", t.text_muted, 14.0)));
        if !it.enabled {
            return d.opacity(0.45).cursor_default().into_any_element();
        }
        if sub {
            return d
                .on_click(cx.listener(move |v, _, window, cx| {
                    let mut p = v.path.clone();
                    p.push(i);
                    v.go(p, window, cx);
                }))
                .into_any_element();
        }
        let Some(cmd) = it.cmd else { return d.into_any_element() };
        // A choice among several goes back to where it shows what was chosen.
        let choice = !keep && matches!(&cmd, Command::Set { setting } if !setting.is_switch());
        d.on_click(cx.listener(move |v, _, window, cx| {
            let from = match v.menu {
                Menu::Tray => "the tray menu",
                Menu::Toolbar => "the actions toolbar",
                Menu::FrameRate { .. } => "the recording bar",
            };
            AppState::get(cx).commands.from(from).send(cmd.clone());
            if choice && matches!(v.menu, Menu::FrameRate { .. }) {
                TrayMenu::close(window);
            } else if choice {
                let mut p = v.path.clone();
                p.pop();
                v.go(p, window, cx);
            } else if !keep {
                TrayMenu::close(window);
            }
        }))
        .into_any_element()
    }
}

/// The app's name, and the buttons chosen in Settings.
fn header(t: &Theme, cx: &App) -> gpui::Div {
    let recording = crate::ui::recording::is_recording(cx);
    let actions = menu_model::buttons(&AppState::config(cx).general.tray_buttons, cx);
    let any = !actions.is_empty();
    let width = (WIDTH - 2.0 - 20.0 - (PER_ROW - 1) as f32 * TILE_GAP) / PER_ROW as f32;
    let mut tiles = div().flex().flex_wrap().gap(px(TILE_GAP));
    for (i, a) in actions.into_iter().enumerate() {
        let hover = t.surface_hover;
        let color = if a == HotkeyAction::StopRecording { t.danger } else { t.accent };
        let cmd = Command::run(a.clone());
        tiles = tiles.child(
            div()
                .id(ElementId::Name(format!("tray-tile-{i}").into()))
                .w(px(width))
                .h(px(TILE))
                .px_1()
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
                .child(div().max_w_full().truncate().text_xs().text_color(t.text_muted).child(menu_model::short_label(&a)))
                .tooltip(text_tooltip(crate::i18n::action_label(&a)))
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
                .when(recording, |d| d.child(div().text_xs().text_color(t.danger).child(tr("Recording"))))
                .child(bare_icon_button("edit", "tray-customize".into(), t).size(px(20.0)).tooltip(tooltip_text(tr("Customize Buttons…"))).on_click(|_, window, cx| {
                    AppState::get(cx).commands.from("the tray menu").send(Command::ShowSetting { search: tr("Tray Menu Buttons").into() });
                    TrayMenu::close(window);
                })),
        )
        .when(any, |d| d.child(tiles))
}

fn row_base(id: ElementId, t: &Theme) -> gpui::Stateful<gpui::Div> {
    let hover = with_alpha(t.accent, 0.14);
    div().id(id).h(px(ROW)).flex_none().flex().items_center().gap_2p5().px_2p5().rounded(px(t.radius)).cursor_pointer().hover(move |s| s.bg(hover))
}

/// Debug builds: the submenu a test opens the menu in.
fn start_path() -> Vec<usize> {
    crate::debug_hooks::value(crate::debug_hooks::TRAY_MENU_PATH).map(|v| v.split('.').filter_map(|i| i.parse().ok()).collect()).unwrap_or_default()
}

struct OpenMenu(Option<WindowHandle<TrayMenu>>);
impl gpui::Global for OpenMenu {}

/// Close the popup if it is open; returns whether it was.
pub fn close(cx: &mut App) -> bool {
    let Some(h) = cx.try_global::<OpenMenu>().and_then(|m| m.0) else { return false };
    cx.set_global(OpenMenu(None));
    h.update(cx, |_, w, _| w.remove_window()).is_ok()
}

/// What the menu shows changed: draw the open one again, at its new height.
pub fn redraw(cx: &mut App) {
    if let Some(h) = cx.try_global::<OpenMenu>().and_then(|m| m.0) {
        let _ = h.update(cx, |v, window, cx| {
            v.fit(window, cx);
            cx.notify();
        });
    }
}

/// Open the tray menu near `(x, y)` (screen coordinates of the click on the icon).
pub fn open(x: i32, y: i32, cx: &mut App) {
    open_menu(Menu::Tray, x, y, cx);
    // The recent items and the open windows as they are now.
    menu_model::refresh(cx);
}

/// Open the recording bar's frame rates at `(x, y)`: for videos, or animations (`gif`), of
/// `workflow`. `recording`: the recording has started, so they are for the next ones.
pub fn open_frame_rate_menu(x: i32, y: i32, gif: bool, recording: bool, workflow: Option<String>, cx: &mut App) {
    cx.set_global(FrameRateFor(workflow));
    open_menu(Menu::FrameRate { gif, recording }, x, y, cx);
}

/// Open the actions toolbar's own menu at `(x, y)`.
pub fn open_toolbar_menu(x: i32, y: i32, cx: &mut App) {
    open_menu(Menu::Toolbar, x, y, cx);
}

/// Flipped to stay on the screen (panels at the bottom open it upwards).
fn open_menu(menu: Menu, x: i32, y: i32, cx: &mut App) {
    if close(cx) {
        return;
    }
    let (x, y, width) = (x as f32, y as f32, menu.width());
    // The recording bar's frame rates open during a recording: kept out of the video, as
    // the bar itself is.
    #[cfg(windows)]
    let hidden_from_capture = matches!(menu, Menu::FrameRate { .. });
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
    let left = if x + width > dr { x - width } else { x }.clamp(dl, (dr - width).max(dl));
    let max_h = ((y - dt).max(db - y) - 4.0).max(200.0);
    let h = level_height(menu, &[], cx).min(max_h);
    let upward = y + h > db;
    let top = if upward { y - h } else { y }.clamp(dt, (db - h).max(dt));
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(left), px(top)), size(px(width), px(h))))),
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
            TrayMenu { menu, max_h, path: start_path(), opened: Instant::now(), last_hover: None, was_active: false, focus, upward }
        })
    });
    match res {
        Ok(handle) => {
            #[cfg(windows)]
            if hidden_from_capture
                && !crate::debug_hooks::flash_visible_to_capture()
                && let Some(hwnd) = handle.update(cx, |_, window, _| crate::ui::overlay::win32_handle(window)).ok().flatten()
            {
                captare_capture::exclude_from_capture(hwnd);
            }
            cx.set_global(OpenMenu(Some(handle)));
            // Close once the pointer has been away for a moment (never entered: longer).
            cx.spawn(async move |cx| {
                loop {
                    cx.background_executor().timer(Duration::from_millis(250)).await;
                    let keep = handle.update(cx, |v, w, _| {
                        // (Debug builds keep a menu that a test opened.)
                        if crate::debug_hooks::flag(crate::debug_hooks::TRAY_MENU) {
                            return true;
                        }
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
