//! The Debug menu's windows: the live Debug Log and Display Diagnostics, the test uploads,
//! the debug report, and the note after a crash. Nothing here sends anything by itself.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use captare_core::search::Search;
use captare_core::logs::{self, Entry};
use captare_upload::{DataKind, UploadData};
use gpui::{App, AppContext as _, Context, ElementId, Entity, FocusHandle, Focusable as _, Global, KeyDownEvent, Subscription, Window, WindowHandle, div, prelude::*, px};
use gpui_ce_elements::editable_text::{EditableTextState, StringStorage, TextChanged};
use log::Level;

use crate::command::Command;
use crate::i18n::tr;
use crate::state::AppState;
use crate::theme::{Theme, with_alpha};
use crate::ui::scroll::{bar as scroll_bar, scrolls};
use crate::ui::widgets::*;

/// Where problems are reported.
pub const ISSUES_URL: &str = "https://github.com/LaizUnicorn/captare/issues";
/// What the test uploads of links use.
const TEST_LINK: &str = "https://github.com/LaizUnicorn/captare";

// ---------------------------------------------------------------------------------------
// Debug Log

struct LogWindow {
    shown: Vec<Arc<Entry>>,
    total: usize,
    revision: u64,
    /// Show messages at least this serious.
    level: Level,
    search: Entity<EditableTextState>,
    selected: Option<Arc<Entry>>,
    notice: Option<String>,
    scroll: gpui::UniformListScrollHandle,
    focus: FocusHandle,
    _subs: Vec<Subscription>,
}

struct LogHandle(WindowHandle<LogWindow>);
impl Global for LogHandle {}

pub fn open_log(cx: &mut App) {
    if let Some(h) = cx.try_global::<LogHandle>().map(|g| g.0)
        && h.update(cx, |w, window, cx| {
            w.refresh(true, cx);
            crate::ui::window::raise(window);
        })
        .is_ok()
    {
        return;
    }
    let opts = crate::ui::window::tool_window_options(tr("Debug Log"), 1080.0, 680.0, (640.0, 400.0), cx);
    let res = crate::ui::window::open(cx, opts, |window, cx| {
        cx.new(|cx| {
            let search = cx.new(|cx| EditableTextState::new(StringStorage::default(), cx));
            let subs = vec![cx.subscribe(&search, |w: &mut LogWindow, _, _: &TextChanged, cx| w.refresh(true, cx))];
            let focus = cx.focus_handle();
            focus.focus(window, cx);
            let mut w = LogWindow { shown: vec![], total: 0, revision: 0, level: Level::Trace, search, selected: None, notice: None, scroll: gpui::UniformListScrollHandle::new(), focus, _subs: subs };
            w.refresh(true, cx);
            // New messages, while the window is open.
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_millis(300)).await;
                    let alive = this.update(cx, |w: &mut LogWindow, cx| {
                        if logs::revision() != w.revision {
                            w.refresh(false, cx);
                        }
                    });
                    if alive.is_err() {
                        break;
                    }
                }
            })
            .detach();
            w
        })
    });
    match res {
        Ok(h) => cx.set_global(LogHandle(h)),
        Err(e) => log::error!("cannot open the debug log: {e:#}"),
    }
}

/// Whether `e` is serious enough and fits `search`.
fn matches(e: &Entry, level: Level, search: &Search) -> bool {
    if e.level > level {
        return false;
    }
    if search.is_empty() {
        return true;
    }
    // A line each: "^" in a regular expression is the start of any of them.
    search.text(&format!("{}\n{}\n{}", e.level, e.area, e.text), true)
}

impl LogWindow {
    /// Read the messages again. The list stays at its end when it was there (`to_end`:
    /// go there anyway).
    fn refresh(&mut self, to_end: bool, cx: &mut Context<Self>) {
        let at_end = {
            let h = &self.scroll.0.borrow().base_handle;
            -h.offset().y >= h.max_offset().y - px(30.0)
        };
        self.revision = logs::revision();
        let all = logs::entries();
        self.total = all.len();
        let search = Search::new(self.search.read(cx).as_str());
        self.shown = all.into_iter().filter(|e| matches(e, self.level, &search)).collect();
        if (to_end || at_end) && !self.shown.is_empty() {
            self.scroll.scroll_to_item(self.shown.len() - 1, gpui::ScrollStrategy::Top);
        }
        cx.notify();
    }

    fn text(&self) -> String {
        self.shown.iter().map(|e| e.line()).collect::<Vec<_>>().join("\n")
    }

    fn upload(&mut self, cx: &mut Context<Self>) {
        let text = self.text();
        if text.is_empty() || crate::pipeline::uploader_off(&AppState::config(cx).task, captare_upload::DataKind::Text, cx) {
            return;
        }
        let dest = {
            let st = AppState::get(cx);
            let id = &st.config.task.text_destination;
            st.registry.get(id).map(|u| u.name()).unwrap_or_else(|| id.clone())
        };
        cx.spawn(async move |_, cx| {
            let spec = crate::ui::confirm::Confirm {
                title: tr("Debug Log").into(),
                heading: tr("Upload the Log?").into(),
                warning: Vec::new(),
                message: trf!("The messages shown go to {destination}, where anyone with the link may be able to read them. Passwords, keys and tokens are hidden, but file and window names are in there.", destination = dest),
                details: Vec::new(),
                changes: Vec::new(),
                confirm: tr("Upload").into(),
                cancel: tr("Cancel").into(),
                danger: false,
                checkbox: None,
                type_to_confirm: None,
            };
            if crate::ui::confirm::ask(spec, cx).await.confirmed {
                cx.update(|cx| crate::pipeline::upload_text(text, None, cx));
            }
        })
        .detach();
    }

    fn toolbar(&self, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let this = cx.entity().downgrade();
        let search = search_input("debug-log-search", &self.search, tr("Search the log"), cx);
        let levels = [(Level::Error, tr("Errors")), (Level::Warn, tr("Warnings")), (Level::Info, tr("Information")), (Level::Trace, tr("Everything"))];
        let b = |id: &'static str, ic: &'static str, label: &'static str| icon_text_button(id, ic, label, ButtonKind::Normal, t);
        let filter = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(div().flex_1().min_w(px(180.0)).child(search))
            .child(search_help("debug-log-search-help", self.search.read(cx).as_str(), t))
            .child(segmented(
                "debug-log-level",
                &levels,
                &self.level,
                move |l, cx| {
                    let _ = this.update(cx, |w, cx| {
                        w.level = l;
                        w.refresh(true, cx);
                    });
                },
                t,
            ));
        let buttons = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(b("debug-log-copy", "copy", tr("Copy All")).on_click(cx.listener(|w, _, _, cx| {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(w.text()));
                w.notice = Some(tr("Copied").into());
                cx.notify();
            })))
            .child(b("debug-log-file", "file", tr("Open Log File")).on_click(cx.listener(|w, _, _, cx| {
                log::logger().flush();
                match logs::current_file() {
                    Some(path) => AppState::get(cx).commands.send(Command::OpenPath { path }),
                    None => w.notice = Some(tr("There is no log file: Write Log Files is off in Settings.").into()),
                }
                cx.notify();
            })))
            .child(b("debug-log-folder", "folder", tr("Open Log Folder")).on_click(|_, _, cx| {
                log::logger().flush();
                AppState::get(cx).commands.send(Command::OpenPath { path: logs::dir() });
            }))
            .child(b("debug-log-report", "save", tr("Save Report…")).on_click(|_, _, cx| save_report(cx)))
            .child(b("debug-log-upload", "upload", tr("Upload…")).on_click(cx.listener(|w, _, _, cx| w.upload(cx))))
            .child(div().flex_1())
            .child(b("debug-log-clear", "trash", tr("Clear This List")).on_click(cx.listener(|w, _, _, cx| {
                logs::clear();
                w.selected = None;
                w.refresh(true, cx);
            })));
        div().flex().flex_none().flex_col().gap_2().p_3().border_b_1().border_color(t.border).child(filter).child(buttons)
    }

    fn list(&self, t: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        if self.shown.is_empty() {
            return div().size_full().flex().items_center().justify_center().child(muted(search_problem(self.search.read(cx).as_str()).unwrap_or_else(|| tr("No messages match").into()), t)).into_any_element();
        }
        let rows = gpui::uniform_list(
            "debug-log-list",
            self.shown.len(),
            cx.processor(|w: &mut LogWindow, range: std::ops::Range<usize>, _, cx| {
                let t = Theme::get(cx).clone();
                range
                    .filter_map(|i| Some((i, w.shown.get(i)?.clone())))
                    .map(|(i, e)| {
                        let sel = w.selected.as_ref().is_some_and(|s| s.at == e.at && s.text == e.text);
                        let color = level_color(e.level, &t);
                        let first = e.text.lines().next().unwrap_or_default().to_string();
                        let more = e.text.lines().count() > 1;
                        div()
                            .id(ElementId::Name(format!("debug-log-{i}").into()))
                            .w_full()
                            .flex()
                            .items_center()
                            .gap_3()
                            .px_3()
                            .h(px(24.0))
                            .text_xs()
                            .cursor_pointer()
                            .when(sel, |d| d.bg(with_alpha(t.accent, 0.18)))
                            .when(!sel && e.level <= Level::Warn, |d| d.bg(with_alpha(color, 0.07)))
                            .hover(|d| d.bg(with_alpha(t.text, 0.06)))
                            .child(div().w(px(84.0)).flex_none().text_color(t.text_muted).child(e.at.format("%H:%M:%S%.3f").to_string()))
                            .child(div().w(px(70.0)).flex_none().font_weight(gpui::FontWeight::MEDIUM).text_color(color).child(level_name(e.level)))
                            .child(div().w(px(120.0)).flex_none().truncate().text_color(t.text_muted).child(e.area.clone()))
                            .child(div().flex_1().min_w_0().truncate().child(if more { format!("{first} …") } else { first }))
                            .when(e.times > 1, |d| d.child(div().flex_none().text_color(t.text_muted).child(format!("×{}", e.times))))
                            .on_click(cx.listener(move |w, _, _, cx| {
                                w.selected = if sel { None } else { Some(e.clone()) };
                                cx.notify();
                            }))
                            .into_any_element()
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.scroll)
        .size_full();
        div().relative().size_full().child(rows).child(scroll_bar("debug-log-list", &self.scroll.0.borrow().base_handle)).into_any_element()
    }
}

fn level_name(l: Level) -> &'static str {
    match l {
        Level::Error => tr("Error"),
        Level::Warn => tr("Warning"),
        Level::Info => tr("Info"),
        Level::Debug => tr("Detail"),
        Level::Trace => tr("Trace"),
    }
}

/// Warnings in yellow, apart from errors' red (the desktop's "neutral" colour, which
/// Captare's warning colour follows, is orange on Breeze: too close to red here).
fn warning_yellow(t: &Theme) -> gpui::Rgba {
    // Darker on light backgrounds, to stay readable.
    if t.dark { gpui::rgb(0xf5c211) } else { gpui::rgb(0x9a7400) }
}

fn level_color(l: Level, t: &Theme) -> gpui::Rgba {
    match l {
        Level::Error => t.danger,
        Level::Warn => warning_yellow(t),
        Level::Info => t.accent,
        _ => t.text_muted,
    }
}

impl Render for LogWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx).clone();
        let details = self.selected.as_ref().map(|e| {
            let body = div().id("debug-log-details").h(px(170.0)).flex_none().p_3().border_t_1().border_color(t.border).bg(t.bg_alt).child(crate::ui::dialogs::code_block("debug-log-details", e.line(), &t));
            scrolls("debug-log-details", body)
        });
        let count = trf!("{shown} of {total} messages", shown = self.shown.len(), total = self.total);
        let folder = logs::dir();
        let footer = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_3()
            .px_3()
            .py_2()
            .border_t_1()
            .border_color(t.border)
            .text_xs()
            .text_color(t.text_muted)
            .child(count)
            .children(self.notice.clone().map(|n| div().text_color(t.accent).child(n)))
            .child(div().flex_1())
            .child(
                div()
                    .id("debug-log-folder-link")
                    .min_w_0()
                    .truncate()
                    .cursor_pointer()
                    .text_color(t.accent)
                    .child(folder.display().to_string())
                    .on_click(move |_, _, cx| AppState::get(cx).commands.send(Command::OpenPath { path: folder.clone() })),
            );
        let root = window_root(&t)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|w, ev: &KeyDownEvent, window, cx| {
                if ev.keystroke.key == "escape" {
                    if w.search.read(cx).focus_handle(cx).is_focused(window) && !w.search.read(cx).as_str().is_empty() {
                        w.search.update(cx, |s, cx| s.emplace("", cx));
                        w.refresh(true, cx);
                    } else {
                        window.remove_window();
                    }
                }
            }))
            .child(self.toolbar(&t, cx))
            .child(div().flex_1().min_h_0().child(self.list(&t, cx)))
            .children(details)
            .child(footer);
        crate::ui::csd::frame(root, window, cx)
    }
}

// ---------------------------------------------------------------------------------------
// Report

/// Everything that helps to look into a problem, as one text: versions, settings, folders,
/// monitors, the last crash and the log. Goes through [`logs::hide`].
fn report(running: String, config: captare_core::Config, layout: Option<captare_core::geometry::Layout>) -> String {
    let mut s = format!("{}\n\n{running}\n{}\n{}\n", crate::diagnostics::about(), crate::diagnostics::settings(&config), crate::diagnostics::surroundings(&config));
    if let Some(l) = layout {
        s.push_str(&crate::diagnostics::monitors(&l));
        s.push('\n');
    }
    if let Some(c) = logs::newest_crash().and_then(|p| std::fs::read_to_string(p).ok()) {
        s.push_str(&format!("\n===== The latest crash =====\n{c}\n"));
    }
    s = logs::hide(&s);
    s.push_str("\n===== Log =====\n");
    for e in logs::entries() {
        s.push_str(&e.line());
        s.push('\n');
    }
    s
}

pub fn save_report(cx: &mut App) {
    let running = crate::diagnostics::running(cx);
    let config = AppState::config(cx).clone();
    let layout = crate::ui::window::known_layout();
    let name = format!("captare-report-{}.txt", chrono::Local::now().format("%Y-%m-%d-%H%M%S"));
    save_text(tr("Save Report"), name, move || report(running, config, layout), cx);
}

/// Ask where to save what `make` returns, then show the file.
fn save_text(title: &'static str, name: String, make: impl FnOnce() -> String + Send + 'static, cx: &mut App) {
    cx.spawn(async move |cx| {
        let saved = cx
            .background_spawn(async move {
                let Some(path) = crate::ui::dialogs::save_file_dialog(title, &name, &[])? else { return Ok(None) };
                std::fs::write(&path, make()).map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
                log::info!("saved {}", path.display());
                anyhow::Ok(Some(path))
            })
            .await;
        cx.update(|cx| match saved {
            Ok(Some(path)) => AppState::get(cx).commands.send(Command::RevealPath { path }),
            Ok(None) => {}
            Err(e) => crate::pipeline::error(title, &e, cx),
        });
    })
    .detach();
}

/// The last run crashed: say so, and offer its report.
pub fn tell_about_crash(report: PathBuf, cx: &mut App) {
    let text = std::fs::read_to_string(&report).unwrap_or_default();
    // What happened: the lines right after the mark.
    let crashed = text.lines().any(|l| l.starts_with(logs::CRASH_MARK));
    let mark = if crashed { logs::CRASH_MARK } else { logs::STALL_MARK };
    let details: Vec<String> = text.lines().skip_while(|l| !l.starts_with(mark)).take(if crashed { 2 } else { 1 }).map(str::to_string).collect();
    cx.spawn(async move |cx| {
        let spec = crate::ui::confirm::Confirm {
            title: tr("Crash Report").into(),
            heading: tr("Captare Closed Unexpectedly").into(),
            warning: Vec::new(),
            message: if crashed {
                tr("The last time it ran, Captare crashed. A report with the details is on this computer; nothing was sent. If it keeps happening, please report it on GitHub and attach the report.").into()
            } else {
                tr("The last time it ran, Captare stopped reacting until it was closed. A report with the details is on this computer; nothing was sent. If it keeps happening, please report it on GitHub and attach the report.").into()
            },
            details,
            changes: Vec::new(),
            confirm: tr("Show Report").into(),
            cancel: tr("Close").into(),
            danger: false,
            checkbox: None,
            type_to_confirm: None,
        };
        if crate::ui::confirm::ask(spec, cx).await.confirmed {
            cx.update(|cx| AppState::get(cx).commands.send(Command::OpenPath { path: report }));
        }
    })
    .detach();
}

// ---------------------------------------------------------------------------------------
// Test uploads

/// What the Debug menu can send to the chosen destinations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Test {
    Image,
    Text,
    File,
    Shorten,
    Share,
}

/// Send something harmless to the chosen destination and show how it went; the Debug Log
/// has every step. Runs no after-upload tasks and leaves no history entry.
pub fn test_upload(test: Test, cx: &mut App) {
    let (task, share) = {
        let c = AppState::config(cx);
        (c.task.clone(), c.share_service.clone())
    };
    let (title, id) = match test {
        Test::Image => (tr("Test Image Upload"), task.image_destination.clone()),
        Test::Text => (tr("Test Text Upload"), task.text_destination.clone()),
        Test::File => (tr("Test File Upload"), task.file_destination.clone()),
        Test::Shorten => (tr("Test URL Shortener"), task.url_shortener.clone()),
        Test::Share => (tr("Test URL Sharing"), share),
    };
    let name = AppState::get(cx).registry.get(&id).map(|u| u.name()).unwrap_or_else(|| id.clone());
    open_log(cx);
    log::info!("{test:?} test: sending to {id}");
    cx.spawn(async move |cx| {
        let started = std::time::Instant::now();
        let picture = || {
            let mut png = std::io::Cursor::new(Vec::new());
            crate::icon::draw(256, false).write_to(&mut png, image::ImageFormat::Png).map(|()| Arc::new(png.into_inner()))
        };
        let result: anyhow::Result<Vec<String>> = async {
            let links = |r: captare_upload::UploadResult| {
                let delete = r.deletion_url.map(|u| trf!("To delete it: {url}", url = u));
                r.url.into_iter().chain(delete).collect::<Vec<_>>()
            };
            Ok(match test {
                Test::Image | Test::File => {
                    let (name, mime, kind) = if test == Test::Image { ("captare-test.png", "image/png", DataKind::Image) } else { ("captare-test.bin", "application/octet-stream", DataKind::File) };
                    links(crate::pipeline::upload(UploadData::Bytes { data: picture()?, name: name.into(), mime: mime.into() }, kind, &task, cx).await?)
                }
                Test::Text => links(crate::pipeline::upload(UploadData::Text { text: "Captare text upload test".into(), name: "captare-test.txt".into() }, DataKind::Text, &task, cx).await?),
                Test::Shorten => vec![crate::pipeline::shorten(TEST_LINK.into(), &task, cx).await?.url],
                Test::Share => {
                    crate::pipeline::share_with(None, TEST_LINK.into(), cx).await?;
                    Vec::new()
                }
            })
        }
        .await;
        let took = started.elapsed();
        cx.update(|cx| match result {
            Ok(links) => {
                log::info!("{test:?} test: {id} worked ({} ms)", took.as_millis());
                let mut text = trf!("{destination} works. It took {seconds} seconds.", destination = name, seconds = format!("{:.1}", took.as_secs_f64()));
                for l in links {
                    text.push_str("\n\n");
                    text.push_str(&l);
                }
                crate::ui::dialogs::show_message(title, &text, cx);
            }
            Err(e) => {
                log::error!("{test:?} test: {id} failed after {} ms: {e:#}", took.as_millis());
                crate::ui::dialogs::show_message(title, &trf!("{destination} did not work: {error}\n\nThe Debug Log shows every step.", destination = name, error = format!("{e:#}")), cx);
            }
        });
    })
    .detach();
}

// ---------------------------------------------------------------------------------------
// Display Diagnostics

struct DisplayWindow {
    layout: Option<captare_core::geometry::Layout>,
    selected: Option<usize>,
    text: String,
    updated_at: String,
    copied: bool,
    focus: FocusHandle,
}

fn layout_matches(layout: &captare_core::geometry::Layout, displays: &[(i32, i32, i32, i32)]) -> bool {
    if layout.monitors.len() != displays.len() {
        return false;
    }
    let mut a: Vec<(i32, i32, i32, i32)> = layout.monitors.iter().map(|m| (m.logical.x, m.logical.y, m.logical.w, m.logical.h)).collect();
    let mut b = displays.to_vec();
    a.sort();
    b.sort();
    a == b
}

struct DisplayHandle(WindowHandle<DisplayWindow>);
impl Global for DisplayHandle {}

pub fn open_displays(cx: &mut App) {
    if let Some(h) = cx.try_global::<DisplayHandle>().map(|g| g.0)
        && h.update(cx, |w, window, cx| {
            w.refresh(cx);
            crate::ui::window::raise(window);
        })
        .is_ok()
    {
        return;
    }
    let opts = crate::ui::window::tool_window_options(tr("Display Diagnostics"), 720.0, 680.0, (480.0, 400.0), cx);
    let res = crate::ui::window::open(cx, opts, |window, cx| {
        cx.new(|cx| {
            let focus = cx.focus_handle();
            focus.focus(window, cx);
            let mut w = DisplayWindow { layout: None, selected: None, text: String::new(), updated_at: String::new(), copied: false, focus };
            w.refresh(cx);
            w
        })
    });
    match res {
        Ok(h) => cx.set_global(DisplayHandle(h)),
        Err(e) => log::error!("cannot open display diagnostics: {e:#}"),
    }
}

impl DisplayWindow {
    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.copied = false;
        let st = AppState::get(cx);
        let (cap, backend) = (st.capturer.clone(), st.config.capture.backend);
        let displays = crate::diagnostics::displays(cx);
        let display_rects: Vec<(i32, i32, i32, i32)> = cx
            .displays()
            .iter()
            .map(|d| {
                let b = d.bounds();
                (f32::from(b.origin.x).round() as i32, f32::from(b.origin.y).round() as i32, f32::from(b.size.width).round() as i32, f32::from(b.size.height).round() as i32)
            })
            .collect();
        cx.spawn(async move |this, cx| {
            // The capture backend answers; it may be busy with a capture.
            let found = cx
                .background_spawn(async move {
                    let facts = captare_capture::diagnostics().into_iter().map(|(k, v)| format!("{k}: {v}\n")).collect::<String>();
                    (AppState::with_capturer(&cap, backend, |c| Ok((c.backend_name().to_string(), c.layout()?))), facts)
                })
                .await;
            let (layout, body) = match found {
                (Ok((name, l)), facts) => {
                    let m = crate::diagnostics::monitors(&l);
                    let verdict = if layout_matches(&l, &display_rects) {
                        "Check: capture backend and window system agree."
                    } else {
                        "Check: MISMATCH — capture backend and window system disagree on monitor layout."
                    };
                    (Some(l), format!("Capture backend: {name}\n{facts}\n{m}\n{verdict}\n"))
                }
                (Err(e), facts) => {
                    log::error!("display diagnostics: {e:#}");
                    (None, format!("The monitors can't be read: {e:#}\n{facts}"))
                }
            };
            let stamp = chrono::Local::now().format("%H:%M:%S").to_string();
            let _ = this.update(cx, |w, cx| {
                w.layout = layout;
                if w.selected.is_some_and(|i| w.layout.as_ref().is_none_or(|l| i >= l.monitors.len())) {
                    w.selected = None;
                }
                w.updated_at = stamp.clone();
                w.text = format!(
                    "Captare {}\nSystem: {}\nUpdated: {stamp}\n{body}\nAs the window system sees them:\n{displays}",
                    crate::updater::current(),
                    crate::diagnostics::system()
                );
                log::debug!("display diagnostics:\n{}", w.text);
                cx.notify();
            });
        })
        .detach();
    }

    /// The monitors drawn to scale. Clicking a monitor selects it to focus its details below.
    fn picture(&self, t: &Theme, cx: &mut Context<Self>) -> Option<gpui::Div> {
        const W: f32 = 640.0;
        const H: f32 = 190.0;
        let l = self.layout.as_ref()?;
        let b = l.bounds();
        if b.w <= 0 || b.h <= 0 {
            return None;
        }
        let k = (W / b.w as f32).min(H / b.h as f32);
        let hover = t.surface_hover;
        let mut area = div().relative().flex_none().w(px(b.w as f32 * k)).h(px(b.h as f32 * k));
        for (i, m) in l.monitors.iter().enumerate() {
            let r = m.logical;
            let sel = self.selected == Some(i);
            let highlight = sel || (self.selected.is_none() && m.primary);
            area = area.child(
                div()
                    .absolute()
                    .left(px((r.x - b.x) as f32 * k))
                    .top(px((r.y - b.y) as f32 * k))
                    .w(px(r.w as f32 * k))
                    .h(px(r.h as f32 * k))
                    .p(px(2.0))
                    .child(
                        div()
                            .id(ElementId::Name(format!("display-mon-{i}").into()))
                            .size_full()
                            .overflow_hidden()
                            .flex()
                            .flex_col()
                            .items_center()
                            .justify_center()
                            .rounded(px(t.radius))
                            .border_2()
                            .border_color(if highlight { t.accent } else { t.border })
                            .bg(if sel { t.selection_bg() } else { t.surface })
                            .cursor_pointer()
                            .when(!sel, |d| d.hover(move |s| s.bg(hover)))
                            .on_click(cx.listener(move |w, _, _, cx| {
                                w.selected = if w.selected == Some(i) { None } else { Some(i) };
                                cx.notify();
                            }))
                            .child(div().text_lg().font_weight(gpui::FontWeight::SEMIBOLD).child((i + 1).to_string()))
                            .child(div().text_xs().text_color(t.text).child(m.name.trim_start_matches(r"\\.\").to_string()))
                            .when(!m.description.is_empty() && m.description != m.name.trim_start_matches(r"\\.\"), |d| {
                                d.child(div().text_xs().text_color(t.text_muted).truncate().child(m.description.clone()))
                            })
                            .child(div().text_xs().text_color(t.text_muted).child(format!("{}×{}", m.physical_width, m.physical_height)))
                            .child(div().text_xs().text_color(t.text_muted).child(format!("{:.0} %", m.scale * 100.0))),
                    ),
            );
        }
        Some(div().flex().flex_none().justify_center().p_4().child(area))
    }

    fn shown_text(&self) -> String {
        let Some(i) = self.selected else { return self.text.clone() };
        let Some(m) = self.layout.as_ref().and_then(|l| l.monitors.get(i)) else { return self.text.clone() };
        let name = m.name.trim_start_matches(r"\\.\");
        let desc = if !m.description.is_empty() && m.description != name { format!(" ({})", m.description) } else { String::new() };
        let role = if m.primary { "primary" } else { "secondary" };
        let mut out = format!(
            "Monitor {}{desc} [{name}, {role}]\nPhysical: {}×{}\nLogical: {}×{} at ({}, {})\nScale: {:.0} %\nUpdated: {}\n",
            i + 1,
            m.physical_width,
            m.physical_height,
            m.logical.w,
            m.logical.h,
            m.logical.x,
            m.logical.y,
            m.scale * 100.0,
            self.updated_at,
        );
        let matching: Vec<&str> = self.text.lines().filter(|l| l.contains(name) || (!m.description.is_empty() && l.contains(&m.description))).collect();
        if !matching.is_empty() {
            out.push('\n');
            for l in matching {
                out.push_str(l);
                out.push('\n');
            }
        }
        out
    }
}

impl Render for DisplayWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx).clone();
        let shown = self.shown_text();
        let lines = shown.lines().map(|l| div().min_h(px(16.0)).child(soft_wrap(l))).collect::<Vec<_>>();
        let body = div().id("display-text").flex_1().min_h_0().mx_4().mb_4().p_3().rounded(px(t.radius)).bg(t.surface).border_1().border_color(t.border).text_xs().font_family(crate::theme::mono_font()).children(lines);
        let root = window_root(&t)
            .track_focus(&self.focus)
            .on_key_down(|ev: &KeyDownEvent, window, _| {
                if ev.keystroke.key == "escape" {
                    window.remove_window();
                }
            })
            .children(self.picture(&t, cx).or_else(|| Some(div().h(px(16.0)))))
            .child(scrolls("display-text", body))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .p_3()
                    .border_t_1()
                    .border_color(t.border)
                    .child(div().flex_1().text_xs().text_color(if self.copied { t.accent } else { t.text_muted }).children(
                        if self.copied {
                            Some(tr("Copied").to_string())
                        } else if !self.updated_at.is_empty() {
                            Some(trf!("Updated {time}", time = self.updated_at.clone()))
                        } else {
                            None
                        }
                    ))
                    .child(button("display-refresh", tr("Refresh"), ButtonKind::Normal, &t).on_click(cx.listener(|w, _, _, cx| w.refresh(cx))))
                    .child(button("display-save", tr("Save…"), ButtonKind::Normal, &t).on_click(cx.listener(|w, _, _, cx| {
                        let text = logs::hide(&w.text);
                        let name = format!("captare-displays-{}.txt", chrono::Local::now().format("%Y-%m-%d-%H%M%S"));
                        save_text(tr("Display Diagnostics"), name, move || text, cx);
                    })))
                    .child(button("display-copy", tr("Copy"), ButtonKind::Primary, &t).on_click(cx.listener(|w, _, _, cx| {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(logs::hide(&w.text)));
                        w.copied = true;
                        cx.notify();
                    }))),
            );
        crate::ui::csd::frame(root, window, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_layout_matches_regardless_of_order() {
        use captare_core::geometry::{Layout, Monitor, Rect};
        let mon = |x, y, w, h| Monitor {
            name: String::new(),
            description: String::new(),
            logical: Rect::new(x, y, w, h),
            physical_width: w as u32,
            physical_height: h as u32,
            scale: 1.0,
            refresh_mhz: 0,
            primary: false,
        };
        let layout = Layout { monitors: vec![mon(0, 0, 1536, 864), mon(-1536, 0, 1536, 864)] };
        assert!(layout_matches(&layout, &[(-1536, 0, 1536, 864), (0, 0, 1536, 864)]));
        assert!(!layout_matches(&layout, &[(0, 0, 1920, 1080), (-1920, 0, 1920, 1080)]));
        assert!(!layout_matches(&layout, &[(0, 0, 1536, 864)]));
    }

    #[test]
    fn the_log_filters_by_level_and_words() {
        let e = Entry { at: chrono::Local::now(), level: Level::Warn, area: "Upload".into(), text: "imgur refused the file".into(), times: 1 };
        let fits = |level, s: &str| matches(&e, level, &Search::new(s));
        assert!(fits(Level::Warn, "") && fits(Level::Trace, "") && !fits(Level::Error, ""));
        assert!(fits(Level::Trace, "refused upload") && !fits(Level::Trace, "upload accepted"));
        assert!(fits(Level::Trace, "img*file") && fits(Level::Trace, "/^upload$/") && !fits(Level::Trace, "/^refused/"));
    }
}
