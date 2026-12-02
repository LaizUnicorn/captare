//! The tray menu as a small popup window, for the XEmbed tray icon (X11 trays have no
//! menu protocol). Same entries as the StatusNotifierItem menu ([`crate::tray::menu_model`]);
//! submenus open in place with a back row, so the window never needs room beside it.
//!
//! The popup is an override-redirect window (no focus), so it closes when the pointer
//! has left it for a moment, after an item ran, or when the icon is clicked again.

use std::time::{Duration, Instant};

use gpui::{App, Bounds, Context, ElementId, MouseButton, SharedString, Window, WindowBounds, WindowHandle, WindowKind, WindowOptions, div, point, prelude::*, px, size};

use captare_core::{AfterCaptureTask, HotkeyAction};

use crate::command::Command;
use crate::i18n::tr;
use crate::state::AppState;
use crate::theme::{Theme, with_alpha};
use crate::tray::Entry;
use crate::ui::widgets::*;

const WIDTH: f32 = 290.0;
const ROW: f32 = 28.0;
const SEP: f32 = 9.0;
const MAX_H: f32 = 560.0;

/// A menu row resolved against the current config.
enum Row {
    Run { label: SharedString, enabled: bool, cmd: Command },
    Toggle { label: SharedString, checked: bool, task: AfterCaptureTask },
    Sub { label: SharedString, items: Vec<Row> },
    Sep,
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
                    let enabled = !matches!(a, HotkeyAction::StopRecording) || recording;
                    Row::Run { label: crate::i18n::action_label(&a).into(), enabled, cmd: Command::run(a) }
                }
                Entry::Cmd(label, cmd) => Row::Run { label: label.into(), enabled: true, cmd },
                Entry::Toggle(task) => Row::Toggle { label: tr(task.label()).into(), checked: cfg.task.after_capture.contains(&task), task },
                Entry::Sub(label, items) => Row::Sub { label: label.into(), items: rows(items, cx) },
                Entry::Workflows => {
                    let items: Vec<Row> = cfg
                        .workflows
                        .iter()
                        .filter(|w| w.enabled)
                        .map(|w| Row::Run { label: w.name.clone().into(), enabled: true, cmd: Command::run(HotkeyAction::RunWorkflow(w.name.clone())) })
                        .collect();
                    if items.is_empty() {
                        return None;
                    }
                    Row::Sub { label: tr("Workflows").into(), items }
                }
            })
        })
        .collect()
}

fn height(items: &[Row]) -> f32 {
    items.iter().map(|r| if matches!(r, Row::Sep) { SEP } else { ROW }).sum::<f32>() + 10.0
}

/// The tallest level, so the window fits every submenu without resizing.
fn max_height(items: &[Row], depth: usize) -> f32 {
    let own = height(items) + if depth > 0 { ROW } else { 0.0 };
    items.iter().filter_map(|r| if let Row::Sub { items, .. } = r { Some(max_height(items, depth + 1)) } else { None }).fold(own, f32::max)
}

pub struct TrayMenu {
    /// Indices of the open submenus.
    path: Vec<usize>,
    opened: Instant,
    last_hover: Option<Instant>,
}

impl TrayMenu {
    fn close(window: &mut Window) {
        window.remove_window();
    }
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
                Some(Row::Sub { label, items }) => {
                    title = Some(label.clone());
                    level = items;
                }
                _ => break,
            }
        }
        if window.is_window_hovered() {
            self.last_hover = Some(Instant::now());
        }
        let mut list = div().id("tray-menu-list").flex().flex_col().p(px(4.0)).overflow_y_scroll().flex_1().min_h_0();
        if let Some(title) = title {
            list = list.child(
                row_base("tray-back".into(), &t)
                    .child(icon("chevron-left", t.text_muted, 14.0))
                    .child(div().flex_1().truncate().font_weight(gpui::FontWeight::SEMIBOLD).child(title))
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.path.pop();
                        cx.notify();
                    })),
            );
        }
        for (i, r) in level.iter().enumerate() {
            let id: ElementId = ElementId::Name(format!("tray-{}-{i}", self.path.iter().map(|p| p.to_string()).collect::<Vec<_>>().join(".")).into());
            list = list.child(match r {
                Row::Sep => div().h(px(SEP)).flex_none().flex().items_center().px_1().child(div().h(px(1.0)).w_full().bg(with_alpha(t.border, 0.8))).into_any_element(),
                Row::Run { label, enabled, cmd } => {
                    let cmd = cmd.clone();
                    let d = row_base(id, &t).child(div().w(px(14.0))).child(div().flex_1().truncate().child(label.clone()));
                    if *enabled {
                        d.on_click(move |_, window, cx| {
                            AppState::get(cx).commands.send(cmd.clone());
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
                        .child(div().w(px(14.0)).when(*checked, |d| d.child(icon("check", t.accent, 14.0))))
                        .child(div().flex_1().truncate().child(label.clone()))
                        .on_click(cx.listener(move |_, _, _, cx| {
                            let mut tasks = AppState::config(cx).task.after_capture.clone();
                            crate::tray::toggle_task(&mut tasks, task);
                            AppState::get(cx).commands.send(Command::SetAfterCapture { tasks });
                            cx.notify();
                        }))
                        .into_any_element()
                }
                Row::Sub { label, .. } => row_base(id, &t)
                    .child(div().w(px(14.0)))
                    .child(div().flex_1().truncate().child(label.clone()))
                    .child(icon("chevron-right", t.text_muted, 14.0))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.path.push(i);
                        cx.notify();
                    }))
                    .into_any_element(),
            });
        }
        window_root(&t).border_1().border_color(t.border).text_sm().on_mouse_down(MouseButton::Right, |_, w, _| TrayMenu::close(w)).child(list)
    }
}

fn row_base(id: ElementId, t: &Theme) -> gpui::Stateful<gpui::Div> {
    let hover = t.surface_hover;
    div().id(id).h(px(ROW)).flex_none().flex().items_center().gap_2().px_2().rounded(px(t.radius)).cursor_pointer().hover(move |s| s.bg(hover))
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
    let h = max_height(&rows(crate::tray::menu_model(), cx), 0).min(MAX_H);
    let (x, y) = (x as f32, y as f32);
    let display = cx.displays().into_iter().find(|d| {
        let b = d.bounds();
        let (l, t) = (f32::from(b.origin.x), f32::from(b.origin.y));
        x >= l && y >= t && x < l + f32::from(b.size.width) && y < t + f32::from(b.size.height)
    });
    let (dl, dt, dr, db) = display
        .as_ref()
        .map(|d| {
            let b = d.bounds();
            let (l, t) = (f32::from(b.origin.x), f32::from(b.origin.y));
            (l, t, l + f32::from(b.size.width), t + f32::from(b.size.height))
        })
        .unwrap_or((0.0, 0.0, 1920.0, 1080.0));
    let left = if x + WIDTH > dr { x - WIDTH } else { x }.clamp(dl, (dr - WIDTH).max(dl));
    let top = if y + h > db { y - h } else { y }.clamp(dt, (db - h).max(dt));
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
    let res = cx.open_window(opts, |_, cx| cx.new(|_| TrayMenu { path: Vec::new(), opened: Instant::now(), last_hover: None }));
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
