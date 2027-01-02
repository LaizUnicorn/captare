//! Main window: navigation sidebar + pages (ShareX's main window, task settings,
//! destination settings, hotkey settings and application settings in one place).
//!
//! This module holds the window state and shared helpers; the sidebar, its flyout
//! menus, the history grid and the individual pages live in submodules.

use gpui::AppContext as _;
use std::path::PathBuf;
use std::time::Duration;

use captare_core::config::{CaptureBackend, HotkeyBackend, ImportMetadata, Theme as ThemePref};
use captare_core::history::{EntryKind, HistoryEntry, HistoryQuery};
use captare_core::{CaptureKind, Config, HotkeyAction, Workflow};
use captare_upload::{DataKind, FieldKind};
use gpui::{AnyWindowHandle, App, Context, ElementId, Global, MouseButton, ScrollHandle, SharedString, Window, div, img, prelude::*, px};

use crate::command::{Command, Page};
use crate::i18n::tr;
use crate::state::AppState;
use crate::theme::{Theme, with_alpha};
use crate::ui::menu::{self, Anchor, MenuItem, MenuState};
use crate::ui::widgets::*;

mod fullscreen;
mod history;
mod listing;
mod menus;
mod pages;
pub use pages::custom_uploaders::import_paths as import_uploaders;
pub(crate) use pages::setting_rows;
pub(crate) use pages::workflows::{action_icon, action_menu, preset_in_use, same_group, set_row_task, shortcuts_changed};
#[cfg(test)]
pub(crate) use pages::workflows::is_tool;
mod sidebar;
pub(crate) use history::{FileState, alert_corner, alert_disc, stored_icon};

/// When the backups were looked at, which folder, those that need a look (name and what's
/// wrong), and how many there are.
type BackupHealth = (std::time::Instant, std::path::PathBuf, Vec<(String, FileState)>, usize);
mod zoom;

pub struct MainWindow {
    page: Page,
    /// What Home lists.
    history: listing::Listing,
    /// The picture each entry's card shows (its thumbnail, else a small enough image).
    /// Looked up for the rows on screen only, once each (again after the history changes).
    thumbs: std::collections::HashMap<i64, std::path::PathBuf>,
    /// Entries whose picture is looked up already (or being looked up).
    thumbs_checked: std::collections::HashSet<i64>,
    /// Entries whose file is gone, damaged or was never saved (looked up with the pictures).
    file_states: std::collections::HashMap<i64, history::FileState>,
    /// Entries whose file is only in an archive or backup.
    stored_marks: std::collections::HashMap<i64, crate::history_sources::StoredMark>,
    /// The backups in the backup folder that are missing, changed or damaged (by their
    /// hashes), and when that was looked at: the Backups page shows it.
    backup_health: Option<BackupHealth>,
    /// What is on disk for the previewed entry (not looked up on every frame).
    on_disk: crate::ui::history_window::OnDisk,
    /// The pictures this window (and its full-screen preview) shows from files: bounded,
    /// freed when the window closes.
    pub(super) images: gpui::Entity<crate::ui::bounded_images::BoundedImageCache>,
    history_kind: Option<EntryKind>,
    /// Home shows only the favorites.
    history_favorites: bool,
    history_dirty: bool,
    /// The search the shown entries match (for the empty-state message).
    history_search: String,
    /// The first load hasn't finished yet (no empty-state message until it has).
    history_loading: bool,
    /// Counts loads, so that a slow one can't replace a later one's results.
    history_load: u64,
    /// The last history query failed.
    history_error: Option<String>,
    /// Scroll state of the virtualized card grid.
    history_scroll: gpui::UniformListScrollHandle,
    /// The Home view and layout drawn last (another one keeps the top entry in sight).
    home_shown: Option<(captare_core::config::HomeView, history::Layout)>,
    /// Index into `history` shown in the full-size preview.
    preview: Option<usize>,
    /// Zoom and pan of the preview.
    view: zoom::PreviewView,
    /// Plays the previewed file when it moves.
    player: Option<gpui::Entity<crate::ui::player::Player>>,
    /// Plays an animated thumbnail (GIF, WebP, APNG, PNG, AVIF, JXL) while the pointer hovers it.
    hover_anim: Option<(i64, gpui::Entity<crate::ui::player::Player>, gpui::Subscription)>,
    /// Files that are only on a destination, loaded from their link for the preview.
    linked: std::collections::HashMap<i64, history::Linked>,
    /// Files backed by an archive or backup, loaded inline for the preview.
    stored: std::collections::HashMap<i64, history::StoredPreview>,
    /// Session passwords typed for locked archives/backups in the lightbox.
    stored_passwords: std::collections::HashMap<std::path::PathBuf, captare_tools::archive::SecretString>,
    /// Session private key files chosen for locked archives/backups in the lightbox.
    stored_key_files: std::collections::HashMap<std::path::PathBuf, std::path::PathBuf>,
    /// Secret keys currently revealed in Settings (masked by default).
    revealed_secrets: std::collections::HashSet<String>,
    /// Password input for unlocking an archive/backup inside the lightbox.
    stored_pw_input: gpui::Entity<gpui_ce_elements::editable_text::EditableTextState>,
    /// The full-screen preview surface: `Some(None)` while it opens.
    fullscreen: Option<Option<AnyWindowHandle>>,
    focus: gpui::FocusHandle,
    dest_kind: DataKind,
    configuring: Option<String>,
    /// Hotkey Settings: selected row, open task editor, hotkey being recorded.
    hk: pages::workflows::HotkeyUi,
    /// The open sidebar flyout or history context menu.
    menu: MenuState<MenuKey>,
    /// Scroll state (and child bounds) of the sidebar list; flyouts align with its rows.
    nav_scroll: ScrollHandle,
    /// "Delete file" was clicked once in the history context menu.
    delete_confirm: bool,
    /// Home: the cards selected with Ctrl or Shift and a click, the last one last.
    marked: Vec<i64>,
    /// Image Effects page: the preset being renamed, and the last rename error.
    effects_rename: Option<(String, Option<String>)>,
    /// A result or error of a background action, shown at the top of its page
    /// (notifications may be turned off): page, text, is an error.
    notice: Option<(Page, String, bool)>,
    /// Failures shown by [`page_failure`] so far.
    failures: usize,
    /// The custom uploader settings page.
    custom: pages::custom_uploaders::CustomState,
    /// Settings → Archive: a public key being pasted, and why it was refused.
    archive_key_draft: String,
    /// Whether the user selected Custom for Debug Log retention days.
    custom_log_days: bool,
    log_days_draft: String,
    archive_key_error: Option<String>,
    /// Settings: what the search box starts with, and how often it was set from outside.
    settings_search: (u32, String),
    /// The Settings section shown on its own (`None`: all of them).
    settings_section: Option<String>,
    /// Debug builds: open this submenu index once the test menu is shown.
    #[cfg(debug_assertions)]
    test_menu: Option<(String, Option<usize>)>,
}

struct MainHandle(Option<gpui::WindowHandle<MainWindow>>);
impl Global for MainHandle {}

/// The next main window to open does not take the focus (see [`open_next_behind`]).
static OPEN_BEHIND: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Open the next main window without taking the focus from the app the user is in.
pub fn open_next_behind() {
    OPEN_BEHIND.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// Bring the main window to the front once it is open, even though no click opened it
/// (the start after installing or updating, launched by the installer): Windows would
/// otherwise only flash its taskbar button. `restarted`: by its own update, so on Wayland
/// without the token a launcher gives; on KDE Plasma, KWin is then asked for it.
pub fn bring_to_front_when_open(restarted: bool, cx: &mut App) {
    #[cfg(target_os = "linux")]
    let executor = cx.background_executor().clone();
    when_open(cx, move |hwnd| {
        #[cfg(windows)]
        {
            let _ = restarted;
            captare_capture::force_foreground(hwnd);
        }
        #[cfg(not(windows))]
        let _ = (hwnd, restarted);
        #[cfg(target_os = "linux")]
        if restarted {
            executor.spawn(async { crate::ui::tools_more::activate_own_window() }).detach();
        }
    });
}

/// Once the main window is open, give the focus back to `previous` (the window the user
/// was working in) if the new window took it.
#[cfg(windows)]
pub fn keep_behind(previous: isize, cx: &mut App) {
    if previous == 0 {
        return;
    }
    when_open(cx, move |hwnd| {
        if captare_capture::foreground_window() == hwnd {
            captare_capture::force_foreground(previous);
        }
    });
}

/// Run `f` with the main window's handle (Windows; 0 elsewhere) once it has opened.
fn when_open(cx: &mut App, f: impl FnOnce(isize) + 'static) {
    let mut f = Some(f);
    cx.spawn(async move |cx| {
        for _ in 0..20 {
            cx.background_executor().timer(std::time::Duration::from_millis(150)).await;
            let hwnd = cx.update(|cx| {
                let h = cx.try_global::<MainHandle>().and_then(|m| m.0)?;
                #[cfg(windows)]
                let hwnd = h.update(cx, |_, window, _| crate::ui::overlay::win32_handle(window)).ok().flatten();
                #[cfg(not(windows))]
                let hwnd = h.update(cx, |_, window, _| crate::ui::window::raise(window)).ok().map(|_| 0);
                hwnd
            });
            // Outside the update: bringing a window forward makes Windows send it activation
            // messages right away, which gpui can't take while the app is borrowed (the
            // activation was lost and "already borrowed" logged).
            if let Some(hwnd) = hwnd
                && let Some(f) = f.take()
            {
                f(hwnd);
                break;
            }
        }
    })
    .detach();
}

/// Keep the main window above the others, or not, as the setting says.
#[cfg(windows)]
pub fn apply_on_top(cx: &mut App) {
    let on = AppState::config(cx).general.main_window_on_top;
    let Some(h) = cx.try_global::<MainHandle>().and_then(|m| m.0) else { return };
    let hwnd = h.update(cx, |_, window, _| crate::ui::overlay::win32_handle(window)).ok().flatten();
    if let Some(hwnd) = hwnd {
        // Later: Windows tells the window about it at once, which is still in use here.
        cx.spawn(async move |_| captare_capture::set_topmost(hwnd, on)).detach();
    }
}

pub fn show(page: Option<Page>, cx: &mut App) {
    if let Some(h) = cx.try_global::<MainHandle>().and_then(|m| m.0) {
        let ok = h
            .update(cx, |mw, window, cx| {
                if let Some(p) = page {
                    mw.cancel_recording(cx);
                    mw.page = p;
                    mw.configuring = None;
                    mw.custom.invalidate();
                }
                // (Debug builds keep a test menu opened via CAPTARE_TEST_MENU.)
                if !crate::debug_hooks::flag(crate::debug_hooks::MENU) {
                    mw.menu.close();
                }
                mw.history_dirty = true;
                crate::ui::window::raise(window);
                cx.notify();
            })
            .is_ok();
        if ok {
            return;
        }
    }
    // Debug builds: CAPTARE_TEST_WINDOW=760x480 opens the window at that size.
    let test_size = crate::debug_hooks::window_size();
    let bounds = match test_size {
        Some((w, h)) => crate::ui::window::centered_bounds(w, h, (100.0, 100.0), cx),
        None => first_bounds(sidebar::height(&nav_items(cx), AppState::config(cx).general.sidebar_logo), cx),
    };
    let mut opts = crate::ui::window::app_window_options("Captare", bounds, (760.0, 480.0));
    if OPEN_BEHIND.swap(false, std::sync::atomic::Ordering::SeqCst) {
        opts.focus = false;
    }
    // Opening Captare is a good moment to say a new version is out.
    crate::updater::check_on_open(cx);
    match crate::ui::window::open_bare(cx, opts, |window, cx, restored| {
        crate::ui::window::trace_first_frame("Main window", window);
        cx.new(|cx| {
            #[cfg_attr(not(debug_assertions), allow(unused_mut))]
            let mut mw = MainWindow {
                page: page.unwrap_or(Page::History),
                history: Default::default(),
                thumbs: Default::default(),
                thumbs_checked: Default::default(),
                file_states: Default::default(),
                stored_marks: Default::default(),
                backup_health: None,
                on_disk: Default::default(),
                images: crate::ui::bounded_images::BoundedImageCache::new(crate::ui::bounded_images::WINDOW_BUDGET, cx),
                history_kind: None,
                history_favorites: false,
                history_dirty: true,
                history_search: String::new(),
                history_loading: true,
                history_load: 0,
                history_error: None,
                history_scroll: gpui::UniformListScrollHandle::new(),
                home_shown: None,
                dest_kind: DataKind::Image,
                configuring: None,
                hk: Default::default(),
                menu: MenuState::new(),
                nav_scroll: ScrollHandle::new(),
                delete_confirm: false,
                marked: vec![],
                effects_rename: None,
                notice: None,
                failures: 0,
                custom: Default::default(),
                archive_key_draft: String::new(),
                custom_log_days: false,
                log_days_draft: String::new(),
                archive_key_error: None,
                settings_search: (0, String::new()),
                settings_section: crate::debug_hooks::value(crate::debug_hooks::SETTINGS_SECTION),
                #[cfg(debug_assertions)]
                test_menu: crate::debug_hooks::value(crate::debug_hooks::MENU).map(|v| match v.split_once(':') {
                    Some((n, i)) => (n.to_string(), i.parse().ok()),
                    None => (v, None),
                }),
                // Debug builds only: open the history preview for visual checks.
                preview: crate::debug_hooks::parse(crate::debug_hooks::HISTORY_PREVIEW),
                fullscreen: None,
                player: None,
                hover_anim: None,
                linked: Default::default(),
                stored: Default::default(),
                stored_passwords: Default::default(),
                stored_key_files: Default::default(),
                revealed_secrets: Default::default(),
                stored_pw_input: cx.new(|cx| gpui_ce_elements::editable_text::EditableTextState::new(gpui_ce_elements::editable_text::StringStorage::default(), cx)),
                view: Default::default(),
                focus: cx.focus_handle(),
            };
            mw.focus.focus(window, cx);
            if !restored && test_size.is_none() {
                // After the second frame: an earlier resize is overridden by the first
                // configure on Wayland.
                let this = cx.weak_entity();
                window.on_next_frame(move |window, _| {
                    window.on_next_frame(move |window, cx| {
                        let _ = this.update(cx, |mw: &mut MainWindow, cx| mw.fit_menu(window, cx));
                    });
                });
            }
            // Keys pressed in another program are not meant for a hotkey being recorded.
            cx.observe_window_activation(window, |mw: &mut MainWindow, window, cx| {
                if !window.is_window_active() {
                    mw.cancel_recording(cx);
                } else {
                    // Pick up what `captare history` and others changed meanwhile.
                    mw.history_dirty = true;
                    crate::found_files::look(Duration::ZERO, cx);
                    cx.notify();
                }
            })
            .detach();
            // "Close to Tray" off: closing the main window quits Captare.
            let this = cx.weak_entity();
            crate::ui::csd::on_close(window, cx, move |_, cx| {
                let _ = this.update(cx, |mw, cx| mw.cancel_recording(cx));
                flush_edits(cx);
                // Only with a tray icon to bring it back: without one the hidden window
                // would leave Captare running with no way to reach it.
                if AppState::config(cx).general.close_to_tray && crate::app::tray_shown(cx) {
                    return true;
                }
                cx.defer(crate::app::ask_then_quit);
                // Stays open while Captare asks about unsaved edits: they may be kept.
                crate::ui::csd::unsaved(cx).is_none()
            });
            #[cfg(debug_assertions)]
            mw.open_test_menu();
            // Debug hook: open the preview the way a click does (full screen per settings).
            #[cfg(debug_assertions)]
            if let Some(i) = mw.preview {
                cx.defer_in(window, move |mw: &mut MainWindow, window, cx| mw.open_preview(i, window, cx));
            }
            mw
        })
    }) {
        Ok(h) => {
            AppState::get_mut(cx).main_window = Some(AnyWindowHandle::from(h));
            cx.set_global(MainHandle(Some(h)));
            #[cfg(windows)]
            if AppState::config(cx).general.main_window_on_top {
                apply_on_top(cx);
            }
            // Windows only lets the foreground app put a new window in front: started by
            // the installer, at login or from the tray, the window opened behind the
            // others and Captare seemed not to start. gpui's activate gets around that.
            #[cfg(windows)]
            let _ = h.update(cx, |_, window, _| crate::ui::window::raise(window));
        }
        Err(e) => log::error!("cannot open main window: {e:#}"),
    }
}

/// Where the main window opens the first time: as tall as the whole menu on its left needs, in
/// the middle of the part of the primary screen it can use.
fn first_bounds(menu: f32, cx: &App) -> gpui::Bounds<gpui::Pixels> {
    let Some(area) = usable_area(cx) else { return crate::ui::window::centered_bounds(FIRST_SIZE.0, menu.max(FIRST_SIZE.1), (100.0, 100.0), cx) };
    let size = gpui::size(px(FIRST_SIZE.0).min(area.size.width * 0.94), px(menu.max(FIRST_SIZE.1)).min(area.size.height));
    gpui::Bounds::centered_at(area.center(), size)
}

/// The main window's first size (it gets taller when the menu needs more).
const FIRST_SIZE: (f32, f32) = (1020.0, 700.0);

/// The primary screen without its taskbar (where that isn't known, without room for one).
fn usable_area(cx: &App) -> Option<gpui::Bounds<gpui::Pixels>> {
    let screen = crate::ui::window::primary_area(cx)?;
    #[cfg(windows)]
    {
        let free = captare_capture::work_areas().into_iter().find(|a| a.monitor.primary).map(|a| crate::ui::window::window_area(&a.monitor, a.area));
        if let Some(free) = free {
            return Some(free);
        }
    }
    Some(gpui::Bounds::new(screen.origin, gpui::size(screen.size.width, (screen.size.height - px(56.0)).max(px(480.0)))))
}

/// Open Settings with `search` in its search box, so only what it finds is shown.
pub fn show_setting(search: String, cx: &mut App) {
    show(Some(Page::Settings), cx);
    if let Some(h) = cx.try_global::<MainHandle>().and_then(|m| m.0) {
        let _ = h.update(cx, |mw, _, cx| {
            mw.settings_search = (mw.settings_search.0 + 1, search);
            cx.notify();
        });
    }
}

/// The history changed (capture, upload, deletion): reload the Home page and the
/// History window.
pub fn refresh_history(cx: &mut App) {
    refresh_home(cx);
    crate::ui::history_window::refresh(cx);
}

/// Text typed into a settings field is not saved yet.
static SAVE_PENDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Save what was typed into settings fields, at most every 600 ms.
pub(crate) fn save_soon(cx: &mut App) {
    if SAVE_PENDING.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    // Not tied to a window: it may be closed before the time is up.
    cx.spawn(async move |cx| {
        cx.background_executor().timer(Duration::from_millis(600)).await;
        cx.update(flush_edits);
    })
    .detach();
}

/// Save what was typed into settings fields, if anything waits to be saved.
pub fn flush_edits(cx: &mut App) {
    if !SAVE_PENDING.swap(false, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    crate::app::report_save(&AppState::config(cx).save(), cx);
    let saved = AppState::get(cx).secrets.save();
    crate::app::report_save_secrets(&saved, cx);
    crate::app::sync_tray(cx);
    // Keep other open windows synced with debounced text edits.
    cx.defer(|cx| cx.refresh_windows());
}

/// Draw the main window again, if it is open.
pub fn redraw(cx: &mut App) {
    if let Some(h) = cx.try_global::<MainHandle>().and_then(|m| m.0) {
        let _ = h.update(cx, |_, _, cx| cx.notify());
    }
}

/// Show a result or error at the top of `page` in the main window, if the window is open.
pub(super) fn page_notice(page: Page, text: String, error: bool, cx: &mut App) {
    // Deferred, so it is safe to call while the main window is being updated.
    cx.defer(move |cx| {
        set_page_notice(page, text, error, false, cx);
    });
}

/// Put the line at the top of `page`. True when the user sees it: the window has the focus
/// and is on that page. `to_top`: scroll the page back to where the line is.
fn set_page_notice(page: Page, text: String, error: bool, to_top: bool, cx: &mut App) -> bool {
    let Some(h) = cx.try_global::<MainHandle>().and_then(|m| m.0) else { return false };
    h.update(cx, |mw, window, cx| {
        mw.notice = Some((page, text, error));
        mw.failures += usize::from(to_top);
        cx.notify();
        window.is_window_active() && mw.page == page
    })
    .unwrap_or(false)
}

/// [`page_notice`] for a failure: where its line can't be seen (the window is closed or in
/// the background, or on another page), a notification says it too.
pub(super) fn page_failure(page: Page, text: String, cx: &mut App) {
    // Deferred, like `page_notice`.
    cx.defer(move |cx| {
        if !set_page_notice(page, text.clone(), true, true, cx) {
            crate::pipeline::show_unseen(text, cx);
        }
    });
}

/// Show an error on the main window's current page, if the window is open.
pub fn show_notice(text: String, cx: &mut App) {
    // Deferred, so it is safe to call while the main window is being updated.
    cx.defer(move |cx| {
        if let Some(h) = cx.try_global::<MainHandle>().and_then(|m| m.0) {
            let _ = h.update(cx, |mw, _, cx| {
                mw.notice = Some((mw.page, text, true));
                cx.notify();
            });
        }
    });
}

/// Mark the Home page's history stale (the History window reloads itself).
pub fn refresh_home(cx: &mut App) {
    crate::menu_model::refresh(cx);
    // Deferred: callers may be inside an update of the main window itself (Clear History
    // refreshes from its own handler), and updating an entity twice at once panics.
    cx.defer(|cx| {
        if let Some(h) = cx.try_global::<MainHandle>().and_then(|m| m.0) {
            let _ = h.update(cx, |mw, _, cx| {
                mw.history_dirty = true;
                cx.notify();
            });
        }
    });
}

const SIDEBAR_W: f32 = 232.0;

/// Space between the title bar's row and the first line of every page, when Captare draws
/// the title bar itself (its empty row is already a gap).
const PAGE_TOP: f32 = 4.0;

/// Sidebar entries that open a flyout menu.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Flyout {
    Capture,
    Upload,
    AfterCapture,
    AfterUpload,
    Destinations,
    Tools,
    Workflows,
    Debug,
}

#[derive(Clone, PartialEq)]
enum MenuKey {
    Flyout(Flyout),
    /// Context menu of a history entry.
    History(i64),
    /// Settings → Language.
    Language,
    /// Settings → File Manager.
    FileManager,
    /// Hotkey Settings: the task menu of a row, or of a new row (`None`).
    HotkeyTask(Option<usize>),
    /// A drop-down choice in Settings.
    Choice(ChoiceMenu),
    /// Home: the View menu.
    HomeView,
}

/// Settings drop-downs that pick one value from a list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChoiceMenu {
    /// The format of new archives.
    ArchiveFormat,
    /// Where backups go.
    BackupPlace,
    /// What clicking the tray icon does: 0 left, 1 double, 2 triple, 3 middle.
    TrayClick(u8),
    /// Add a button to one of the rows of buttons.
    AddAction(ActionList),
}

/// The rows of action buttons that Settings edits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActionList {
    /// At the top of the tray menu.
    Tray,
    /// The actions toolbar.
    Toolbar,
}

#[derive(Clone)]
enum Nav {
    Page(Page),
    Flyout(Flyout),
    Run(HotkeyAction),
    /// Open something that has no hotkey action of its own.
    Call(fn(&mut App)),
    Sep,
}

/// The sidebar menu (ShareX's main window menu strip) as shown now. The first two
/// sections (see `sidebar::MAIN_SECTIONS`) are drawn larger than the ones after them. Rows that are hidden are left out here, not when
/// drawing, so a row's place in this list is its place in the sidebar (the flyouts are
/// placed beside their row by it).
fn nav_items(cx: &App) -> Vec<(Nav, &'static str, &'static str)> {
    let mut items = all_nav_items();
    if !crate::ui::archive_window::available(cx) {
        items.retain(|(n, ic, _)| !(matches!(n, Nav::Call(_)) && *ic == "archive"));
    }
    items
}

fn all_nav_items() -> Vec<(Nav, &'static str, &'static str)> {
    use HotkeyAction as A;
    vec![
        (Nav::Page(Page::History), "home", tr("Home")),
        (Nav::Flyout(Flyout::Capture), "region", tr("Capture")),
        (Nav::Flyout(Flyout::Upload), "upload", tr("Upload")),
        (Nav::Flyout(Flyout::Workflows), "workflow", tr("Workflows")),
        (Nav::Flyout(Flyout::Tools), "tools", tr("Tools")),
        (Nav::Sep, "", ""),
        (Nav::Flyout(Flyout::AfterCapture), "tasks", tr("After Capture Tasks")),
        (Nav::Flyout(Flyout::AfterUpload), "share", tr("After Upload Tasks")),
        (Nav::Flyout(Flyout::Destinations), "cloud", tr("Destinations")),
        (Nav::Sep, "", ""),
        (Nav::Page(Page::Effects), "effects", tr("Image Effects…")),
        (Nav::Page(Page::Settings), "settings", tr("Application Settings…")),
        (Nav::Call(|cx| crate::ui::task_settings::open(None, cx)), "toolbar", tr("Task Settings…")),
        (Nav::Page(Page::Workflows), "keyboard", tr("Hotkey Settings…")),
        (Nav::Page(Page::Destinations), "edit", tr("Destination Settings…")),
        (Nav::Page(Page::CustomUploaders), "file", tr("Custom Uploaders…")),
        (Nav::Sep, "", ""),
        (Nav::Run(A::OpenScreenshotsFolder), "folder", tr("Screenshots Folder…")),
        (Nav::Run(A::OpenHistory), "history", tr("History…")),
        (Nav::Call(crate::ui::history_window::open_stats), "grid", tr("Stats…")),
        // Shown only while archiving is on or something was archived.
        (Nav::Call(crate::ui::archive_window::open), "archive", tr("Archive…")),
        (Nav::Flyout(Flyout::Debug), "bug", tr("Debug")),
        (Nav::Page(Page::About), "info", tr("About…")),
    ]
}

fn nav_index(f: Flyout, cx: &App) -> usize {
    nav_items(cx).iter().position(|(n, _, _)| matches!(n, Nav::Flyout(x) if *x == f)).unwrap_or(0)
}

/// ShareX's Debug menu, with the folder, the report and the way to report a problem.
fn debug_menu() -> Vec<MenuItem> {
    use crate::ui::debug::{self, Test};
    let test = |label: &'static str, ic: &'static str, t: Test| MenuItem::action(label, move |_, cx| debug::test_upload(t, cx)).icon(ic);
    vec![
        MenuItem::action(tr("Debug Log…"), |_, cx| debug::open_log(cx)).icon("bug"),
        MenuItem::action(tr("Display Diagnostics…"), |_, cx| debug::open_displays(cx)).icon("monitor"),
        MenuItem::Separator,
        test(tr("Test Image Upload"), "image", Test::Image),
        test(tr("Test Text Upload"), "text", Test::Text),
        test(tr("Test File Upload"), "file", Test::File),
        test(tr("Test URL Shortener"), "link", Test::Shorten),
        test(tr("Test URL Sharing"), "share", Test::Share),
        MenuItem::Separator,
        MenuItem::action(tr("Save Debug Report…"), |_, cx| debug::save_report(cx)).icon("save"),
        MenuItem::action(tr("Open Log Folder"), |_, cx| AppState::get(cx).commands.send(Command::OpenPath { path: captare_core::logs::dir() })).icon("folder"),
        MenuItem::action(tr("Report a Problem…"), |_, cx| AppState::get(cx).commands.send(Command::OpenUrl { url: debug::ISSUES_URL.into() })).icon("open"),
    ]
}

fn menu_state(mw: &mut MainWindow) -> &mut MenuState<MenuKey> {
    &mut mw.menu
}

pub(crate) fn shortcut_for(a: &HotkeyAction, cx: &App) -> Option<String> {
    AppState::config(cx).workflows.iter().find(|w| &w.action == a && w.enabled).and_then(|w| w.shortcut.as_deref()).map(shortcut_text)
}

/// A stored shortcut ("Meta+Shift+T") as it is shown everywhere ("Shift + Win + T").
pub(crate) fn shortcut_text(s: &str) -> String {
    captare_capture::hotkeys::Accelerator::parse(s).map(|a| a.display()).unwrap_or_else(|_| s.to_string())
}

pub(crate) fn category(c: captare_upload::Category) -> (u8, &'static str) {
    use captare_upload::Category as C;
    match c {
        C::Popular => (0, tr("Popular")),
        C::Cloud => (1, tr("Cloud Accounts")),
        C::Storage => (2, tr("Storage & Servers")),
        C::SelfHosted => (3, tr("Self-hosted")),
        C::Paste => (4, tr("Paste Sites")),
        C::Shortener => (5, tr("URL Shorteners")),
        C::Other => (6, tr("Other")),
    }
}

/// Drop entries whose files were deleted from History.
pub(crate) fn forget_entries(ids: Vec<i64>, cx: &mut App) {
    delete_entries(ids.into_iter().map(|id| (id, None)).collect(), cx);
}

/// Ask, then delete `file` and its entries in History.
pub(crate) fn ask_delete_file(file: PathBuf, cx: &mut App) {
    let hist = AppState::get(cx).history.clone();
    let consequence = crate::deleting::consequence(AppState::config(cx).general.delete_to_trash);
    cx.spawn(async move |cx| {
        let question = crate::ui::confirm::Confirm {
            title: tr("Delete File").into(),
            heading: trn!("Delete {n} file from disk?", "Delete {n} files from disk?", 1),
            warning: Vec::new(),
            message: consequence.into(),
            details: vec![file.display().to_string()],
            changes: Vec::new(),
            confirm: tr("Delete").into(),
            cancel: tr("Cancel").into(),
            danger: true,
            checkbox: None,
            type_to_confirm: None,
        };
        if !crate::ui::confirm::ask(question, cx).await.confirmed {
            return;
        }
        let f = file.clone();
        let ids = cx
            .background_spawn(async move {
                let h = hist.lock().map_err(|_| anyhow::anyhow!("the history database is unavailable"))?;
                h.ids_for_file(&f).map_err(|e| anyhow::anyhow!(e))
            })
            .await;
        let ids = match ids {
            Ok(ids) if !ids.is_empty() => ids,
            Ok(_) => vec![0],
            Err(e) => {
                cx.update(|cx| {
                    crate::pipeline::error(tr("Cannot delete file"), &e, cx);
                    page_notice(Page::History, trf!("Cannot delete the file: {error}", error = format!("{e:#}")), true, cx);
                });
                return;
            }
        };
        // Without an entry only the file goes (no entry has the number 0).
        cx.update(|cx| delete_entries(ids.into_iter().enumerate().map(|(i, id)| (id, (i == 0).then(|| file.clone()))).collect(), cx));
    })
    .detach();
}

/// Delete history entries (and their files, where given) off the UI thread. An entry whose
/// file can't be deleted stays.
fn delete_entries(entries: Vec<(i64, Option<PathBuf>)>, cx: &mut App) {
    let hist = AppState::get(cx).history.clone();
    let to_trash = AppState::config(cx).general.delete_to_trash;
    let total = entries.len();
    cx.spawn(async move |cx| {
        let failed: Vec<String> = cx
            .background_spawn(async move {
                let delete = |id: i64, file: Option<PathBuf>| {
                    // Fail closed before deleting the file if the history mutex is poisoned,
                    // without holding the lock across potentially slow Recycle Bin / network deletes.
                    drop(hist.lock().map_err(|_| anyhow::anyhow!("the history database is unavailable"))?);
                    if let Some(p) = &file {
                        crate::deleting::delete(p, to_trash)?;
                    }
                    if id != 0 {
                        let h = hist.lock().map_err(|_| anyhow::anyhow!("the history database is unavailable"))?;
                        h.delete(id)?;
                        log::debug!("history: entry {id} removed, {}", file.as_ref().map_or("its file stays".into(), |p| format!("{} deleted", p.display())));
                    }
                    crate::pipeline::remove_thumbnail(id);
                    anyhow::Ok(())
                };
                entries.into_iter().filter_map(|(id, file)| delete(id, file).err()).map(|e| format!("{e:#}")).collect()
            })
            .await;
        log::info!("history: {} of {total} entries removed on the Home page", total - failed.len());
        cx.update(|cx| {
            if !failed.is_empty() {
                let e = anyhow::anyhow!(failed.join("; "));
                crate::pipeline::error(tr("Cannot delete file"), &e, cx);
                page_notice(Page::History, trf!("Cannot delete the file: {error}", error = format!("{e:#}")), true, cx);
            }
            refresh_history(cx);
        });
    })
    .detach();
}

impl MainWindow {
    fn go(&mut self, page: Page, cx: &mut Context<Self>) {
        self.cancel_recording(cx);
        self.page = page;
        self.configuring = None;
        self.menu.close();
        if page == Page::History {
            self.history_dirty = true;
            crate::found_files::look(Duration::ZERO, cx);
        }
        if page == Page::CustomUploaders {
            self.custom.invalidate();
        }
        cx.notify();
    }

    fn open_flyout(&mut self, f: Flyout, window: &mut Window, cx: &mut Context<Self>) {
        // The anchor is recomputed from the sidebar row on every render.
        self.menu.show(MenuKey::Flyout(f), Anchor::Beside { left: SIDEBAR_W + 4.0, top: 0.0 });
        if f == Flyout::Capture {
            // It lists the open windows.
            cx.defer(crate::menu_model::refresh);
        }
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn open_history_menu(&mut self, id: i64, at: gpui::Point<gpui::Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        self.delete_confirm = false;
        // A card outside the selection: the menu is for that one alone.
        if !self.marked.contains(&id) {
            self.marked.clear();
        }
        self.menu.show(MenuKey::History(id), Anchor::Point(at));
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn flyout_anchor(&self, f: Flyout, window: &Window, cx: &App) -> Anchor {
        let i = nav_index(f, cx);
        let top = match self.nav_scroll.bounds_for_item(i) {
            Some(b) => f32::from(b.origin.y) + f32::from(self.nav_scroll.offset().y),
            None => {
                // First frame: no layout yet. Estimate and re-render once laid out.
                window.request_animation_frame();
                60.0 + i as f32 * 36.0
            }
        };
        Anchor::Beside { left: SIDEBAR_W + 4.0, top }
    }

    #[cfg(debug_assertions)]
    fn open_test_menu(&mut self) {
        let Some((name, sub)) = self.test_menu.clone() else {
            return;
        };
        let (f, sub) = match name.as_str() {
            "capture" => (Flyout::Capture, sub),
            "upload" => (Flyout::Upload, sub),
            "after-capture" => (Flyout::AfterCapture, sub),
            "after-upload" => (Flyout::AfterUpload, sub),
            "destinations" => (Flyout::Destinations, sub),
            "destinations-image" => (Flyout::Destinations, Some(0)),
            "tools" => (Flyout::Tools, sub),
            "workflows" => (Flyout::Workflows, sub),
            "debug" => (Flyout::Debug, sub),
            "language" => {
                self.menu.show(MenuKey::Language, Anchor::Point(gpui::point(px(560.0), px(120.0))));
                self.test_menu = None;
                return;
            }
            "file-manager" => {
                self.menu.show(MenuKey::FileManager, Anchor::Point(gpui::point(px(760.0), px(560.0))));
                self.test_menu = None;
                return;
            }
            // "history-context" opens once the history has loaded.
            _ => return,
        };
        self.menu.show(MenuKey::Flyout(f), Anchor::Beside { left: SIDEBAR_W + 4.0, top: 60.0 });
        self.menu.path = sub.into_iter().collect();
        self.test_menu = None;
    }

    fn flyout_items(&self, f: Flyout, cx: &mut Context<Self>) -> Vec<MenuItem> {
        use crate::menu_model as m;
        let entries = match f {
            Flyout::Capture => m::capture(cx),
            Flyout::Upload => m::upload(cx),
            Flyout::AfterCapture => m::after_capture(cx),
            Flyout::AfterUpload => m::after_upload(cx),
            Flyout::Destinations => m::destinations(cx),
            Flyout::Workflows => m::workflows(cx),
            Flyout::Tools => return self.tools_menu(cx),
            Flyout::Debug => return debug_menu(),
        };
        entries.into_iter().map(m::menu_item).collect()
    }
}

impl MainWindow {
    fn load_history(&mut self, cx: &mut Context<Self>, search: String) {
        // The history changed (not only the search): pictures and files are looked up again.
        let changed = self.history_dirty;
        self.history_dirty = false;
        self.history_load += 1;
        let load = self.history_load;
        let hist = AppState::get(cx).history.clone();
        let kind = self.history_kind;
        let q = HistoryQuery { search: Some(search.clone()), kind, favorites_only: self.history_favorites, ..Default::default() };
        // The rows on screen come with the list, so that nothing flickers.
        let drawn = if search == self.history_search { self.history.drawn() } else { 0..0 };
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_spawn(async move {
                    let h = hist.lock().map_err(|_| anyhow::anyhow!("the history database is unavailable"))?;
                    let ids = h.ids(&q)?;
                    let entries = h.entries(&ids[listing::around(&drawn, ids.len())])?;
                    anyhow::Ok(listing::Listing::new(ids, entries, drawn))
                })
                .await;
            let _ = this.update(cx, |mw, cx| {
                // A later search (or reload) already asked again: its answer counts.
                if mw.history_load != load {
                    return;
                }
                mw.history_loading = false;
                mw.history_search = search;
                let entries = match res {
                    Ok(r) => {
                        mw.history_error = None;
                        r
                    }
                    Err(e) => {
                        log::error!("history: {e:#}");
                        mw.history_error = Some(format!("{e:#}"));
                        Default::default()
                    }
                };
                // Keep the previewed entry when the list reloads under it.
                let shown = mw.preview.and_then(|i| mw.history.ids().get(i)).copied();
                mw.history = entries;
                let listed: std::collections::HashSet<i64> = if mw.marked.is_empty() { Default::default() } else { mw.history.ids().iter().copied().collect() };
                mw.marked.retain(|id| listed.contains(id));
                if changed {
                    // Shown as they were until looked up again: nothing flickers.
                    let ids: std::collections::HashSet<i64> = mw.history.in_range(0..mw.history.len()).map(|e| e.id).collect();
                    mw.thumbs.retain(|id, _| ids.contains(id));
                    mw.file_states.retain(|id, _| ids.contains(id));
                    mw.stored_marks.retain(|id, _| ids.contains(id));
                    mw.thumbs_checked.clear();
                    mw.on_disk.forget();
                }
                if let Some(id) = shown {
                    match mw.history.position(id) {
                        Some(i) => mw.preview = Some(i),
                        None if mw.history.is_empty() => mw.close_preview(),
                        None => mw.preview = mw.preview.map(|i| i.min(mw.history.len() - 1)),
                    }
                }
                #[cfg(debug_assertions)]
                if let Some(row) = crate::debug_hooks::parse::<usize>(crate::debug_hooks::HOME_SCROLL) {
                    static DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                    if !mw.history.is_empty() && !DONE.swap(true, std::sync::atomic::Ordering::Relaxed) {
                        mw.history_scroll.scroll_to_item(row, gpui::ScrollStrategy::Top);
                    }
                }
                #[cfg(debug_assertions)]
                if crate::debug_hooks::flag(crate::debug_hooks::CLEAR_HISTORY) {
                    static ASKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                    if !mw.history.is_empty() && !ASKED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                        history::clear_history(AppState::config(cx).history.type_to_clear, cx);
                    }
                }
                #[cfg(debug_assertions)]
                if let Some((_, sub)) = mw.test_menu.clone().filter(|(n, _)| n == "history-context") {
                    let pick = mw.history.in_range(0..mw.history.len()).find(|e| e.best_url().is_some() && e.file_path.as_ref().is_some_and(|p| p.exists())).or(mw.history.get(0)).map(|e| e.id);
                    if let Some(id) = pick {
                        mw.menu.show(MenuKey::History(id), Anchor::Point(gpui::point(px(240.0), px(60.0))));
                        mw.menu.path = sub.into_iter().collect();
                        mw.test_menu = None;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// A text field bound to a config string. Edits update the in-memory config
    /// immediately and are saved shortly after.
    fn bound_text(
        &mut self,
        key: &str,
        current: String,
        placeholder: &'static str,
        set: impl FnOnce(&mut Config, String),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let (edited, el) = edited_text_field(ElementId::Name(key.to_string().into()), &current, placeholder.into(), window, cx);
        if let Some(now) = edited {
            set(&mut AppState::get_mut(cx).config, now);
            save_soon(cx);
        }
        // Folders and templates can be longer than the field: all of it on hover.
        if current.chars().count() > 24 {
            return div().id(ElementId::Name(format!("{key}-full").into())).w_full().min_w_0().tooltip(text_tooltip(current)).child(el).into_any_element();
        }
        el.into_any_element()
    }

    fn bound_secret(&mut self, key: String, placeholder: &'static str, window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let t = Theme::get(cx).clone();
        let current = AppState::get(cx).secrets.get(&key).unwrap_or("").to_string();
        let revealed = self.revealed_secrets.contains(&key);
        let id = ElementId::Name(format!("secret-{key}").into());
        let state = gpui_ce_elements::editable_text::EditableTextState::use_keyed_init(id.clone(), window, cx, {
            let initial = current.clone();
            move |_, _| gpui_ce_elements::editable_text::StringStorage::from(initial)
        });
        let edited = follow_field(&id, &state, &current, window, cx);
        if let Some(now) = edited {
            AppState::get_mut(cx).secrets.set_typed(key.clone(), now);
            save_soon(cx);
        }
        let dot_count = state.read(cx).as_str().chars().count().min(48);
        let input = gpui_ce_elements::editable_text::text_input(id)
            .state(state.downgrade())
            .placeholder(placeholder)
            .placeholder_color(t.text_muted)
            .caret_color(hsla(t.accent))
            .w_full()
            .whitespace_nowrap()
            .min_w_0()
            .overflow_x_scroll()
            .px_2()
            .py(px(5.0))
            .rounded(px(t.radius))
            .border_1()
            .border_color(t.border)
            .bg(t.surface)
            .text_sm()
            .text_color(if revealed { t.text } else { with_alpha(t.text, 0.0) });
        let field = if revealed {
            div().relative().flex_1().min_w_0().child(input)
        } else {
            div()
                .relative()
                .flex_1()
                .min_w_0()
                .child(input)
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(px(9.0))
                        .right(px(9.0))
                        .overflow_hidden()
                        .flex()
                        .items_center()
                        .text_sm()
                        .text_color(t.text)
                        .child("•".repeat(dot_count)),
                )
        };
        let key_toggle = key.clone();
        div()
            .flex()
            .items_center()
            .gap_1()
            .w_full()
            .min_w_0()
            .child(field)
            .child(
                button(
                    ElementId::Name(format!("secret-toggle-{key}").into()),
                    if revealed { tr("Hide") } else { tr("Show") },
                    ButtonKind::Normal,
                    &t,
                )
                .on_click(cx.listener(move |mw, _, _, cx| {
                    if !mw.revealed_secrets.remove(&key_toggle) {
                        mw.revealed_secrets.insert(key_toggle.clone());
                    }
                    cx.notify();
                })),
            )
            .into_any_element()
    }

    fn toggle(&self, id: &str, on: bool, f: impl Fn(&mut Config) + 'static, t: &Theme) -> gpui::Stateful<gpui::Div> {
        switch(ElementId::Name(id.to_string().into()), on, t).on_click(move |_, _, cx| AppState::update_config(cx, |c| f(c)))
    }
}

impl MainWindow {
    /// The page's notice banner, if any.
    fn notice_el(&self, t: &Theme, cx: &mut Context<Self>) -> Option<gpui::Div> {
        self.notice.clone().filter(|(p, _, _)| *p == self.page).map(|(_, text, error)| {
            div()
                .flex()
                .items_start()
                .gap_2()
                .mb_3()
                .px_3()
                .py_2()
                .rounded(px(t.radius))
                .border_1()
                .border_color(with_alpha(if error { t.danger } else { t.success }, 0.5))
                .bg(with_alpha(if error { t.danger } else { t.success }, 0.1))
                .child(div().flex_1().min_w_0().text_sm().child(soft_wrap(&text)))
                .child(icon_button("close", tr("Dismiss"), t).size(px(22.0)).on_click(cx.listener(|mw, _, _, cx| {
                    mw.notice = None;
                    cx.notify();
                })))
        })
    }
}

fn icon_image() -> impl IntoElement {
    thread_local! {
        static ICON: std::sync::Arc<gpui::RenderImage> = crate::images::into_render(crate::icon::draw(64, false));
    }
    let i = ICON.with(|i| i.clone());
    img(gpui::ImageSource::Render(i)).size(px(28.0))
}

impl Render for MainWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx).clone();
        self.view.free_stale(cx);
        #[cfg(debug_assertions)]
        self.open_test_menu();
        let page = match self.page {
            Page::History => self.page_history(&t, window, cx),
            Page::Workflows => self.page_workflows(&t, window, cx),
            Page::Destinations => self.page_destinations(&t, window, cx),
            Page::CustomUploaders => self.page_custom_uploaders(&t, window, cx),
            Page::Effects => self.page_effects(&t, window, cx),
            Page::Settings => self.page_settings(&t, window, cx),
            Page::About => self.page_about(&t, window, cx),
        };
        // Every page other than the history grid is reached from a menu: offer a way back.
        // The history grid uses the whole width; settings pages stay at a readable width.
        let full_width = self.page == Page::History;
        let notice = self.notice_el(&t, cx);
        let own_bar = crate::ui::csd::client(window).is_some();
        let back = (!full_width).then(|| icon_text_button("back-history", "chevron-left", tr("Home"), ButtonKind::Ghost, &t).on_click(cx.listener(|mw, _, _, cx| mw.go(Page::History, cx))));
        let page = if full_width { page } else { div().flex().flex_col().children(back.map(|b| div().flex().pb_3().ml(px(-10.0)).child(b))).children(notice).child(page) };
        let shown = if self.page == Page::History { self.previewed(cx) } else { None };
        if shown.is_none() {
            // Another page was opened over it.
            self.player = None;
        }
        let sf = window.scale_factor();
        let lightbox = shown.filter(|_| !self.preview_is_fullscreen()).map(|(i, e)| self.lightbox(i, e, sf, &t, cx));
        let menu_items = match self.menu.open.clone() {
            Some(MenuKey::Flyout(f)) => {
                self.menu.anchor = self.flyout_anchor(f, window, cx);
                Some((self.flyout_items(f, cx), SIDEBAR_W))
            }
            Some(MenuKey::History(id)) => match self.history_menu(id, cx) {
                Some(items) => Some((items, 0.0)),
                None => {
                    self.menu.close();
                    None
                }
            },
            Some(MenuKey::Language) => Some((self.language_menu(cx), 0.0)),
            Some(MenuKey::FileManager) => Some((self.file_manager_menu(cx), 0.0)),
            Some(MenuKey::HotkeyTask(i)) => Some((self.hotkey_task_menu(i, cx), 0.0)),
            Some(MenuKey::Choice(which)) => Some((self.choice_menu(which, cx), 0.0)),
            Some(MenuKey::HomeView) => Some((self.home_view_menu(cx), 0.0)),
            None => None,
        };
        let ent = cx.entity();
        let menus = menu_items.map(|(items, left)| menu::render(&items, &self.menu, left, window, &ent, menu_state, &t)).unwrap_or_default();
        // Client-side decorations: a bar over the page holds the window buttons (the
        // sidebar's logo row is the rest of the title bar).
        let csd_bar = own_bar.then(|| {
            let controls = crate::ui::csd::controls(crate::ui::csd::Side::Right, window, cx);
            div().flex().flex_none().h(px(crate::ui::csd::BAR_H)).child(crate::ui::csd::drag_area("main-drag", window).flex_1().h_full()).children(controls)
        });
        // The Home grid scrolls itself (virtualized); other pages scroll as a whole.
        let page = if full_width {
            div().id("page").flex_1().min_w_0().child(page)
        } else {
            // An id per page: each one opens at its top, not where the last was scrolled to.
            // A new one after a failure, too: its line is at the top.
            let id = ElementId::Name(format!("page-{}-{}", self.page as usize, self.failures).into());
            let content = div().w_full().p_6().when(own_bar, |d| d.pt(px(PAGE_TOP))).max_w(px(1100.0)).child(page);
            div().id("page").flex_1().min_w_0().child(crate::ui::scroll::scrolls(id.clone(), div().id(id).size_full().child(content)))
        };
        let page = match csd_bar {
            Some(bar) => div().flex_1().min_w_0().h_full().flex().flex_col().child(bar).child(page.min_h_0()).into_any_element(),
            None => page.h_full().into_any_element(),
        };
        let sidebar = self.sidebar(&t, window, cx);
        let root = div()
            .image_cache(self.images.clone())
            .id("main-root")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|mw, ev: &gpui::KeyDownEvent, window, cx| {
                // Hotkey Settings is recording a hotkey: every key goes to it.
                if mw.record_key(&ev.keystroke, cx) {
                    cx.stop_propagation();
                    return;
                }
                // Escape in a text field leaves it: the window takes the focus back, so its
                // shortcuts work again (a search box clears its text first, see search_field).
                if ev.keystroke.key == "escape" && !mw.focus.is_focused(window) && mw.focus.contains_focused(window, cx) {
                    mw.focus.focus(window, cx);
                }
                // Home: Ctrl+Shift+1 to 8 pick the view, as in File Explorer.
                if mw.page == Page::History
                    && let Some(v) = history::home_view_key(&ev.keystroke)
                {
                    if !ev.is_held {
                        mw.menu.close();
                        history::set_home_view(v, cx);
                    }
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                // Home: Ctrl+V uploads what is on the clipboard.
                let m = &ev.keystroke.modifiers;
                if mw.page == Page::History && mw.preview.is_none() && mw.focus.is_focused(window) && (m.control || m.platform) && !m.shift && !m.alt && ev.keystroke.key == "v" {
                    if !ev.is_held {
                        crate::pipeline::paste_to_upload(cx);
                    }
                    cx.stop_propagation();
                    return;
                }
                if mw.focus.is_focused(window) && mw.history_key(ev, window, cx) {
                    cx.stop_propagation();
                    return;
                }
                if mw.menu.is_open() {
                    if ev.keystroke.key == "escape" {
                        mw.menu.close();
                        cx.stop_propagation();
                        cx.notify();
                    }
                    return;
                }
                if mw.preview.is_none() {
                    if ev.keystroke.key == "escape" && !mw.marked.is_empty() {
                        mw.marked.clear();
                        cx.notify();
                    }
                    return;
                }
                if mw.preview_key(ev.keystroke.key.as_str(), cx) {
                    cx.notify();
                }
            }))
            .drag_over::<gpui::ExternalPaths>({
                let a = t.accent;
                move |s, _, _, _| s.bg(with_alpha(a, 0.18))
            })
            .on_drop(|paths: &gpui::ExternalPaths, _, cx| crate::pipeline::upload_dropped(paths, None, cx))
            .relative()
            .size_full()
            .flex()
            .bg(t.bg)
            .text_color(t.text)
            .theme_font(&t)
            .text_size(px(t.font_size))
            .child(sidebar)
            .child(page)
            // Drawn last so they sit above the sidebar and page.
            .children(lightbox.map(|l| div().absolute().top_0().left_0().size_full().child(l)))
            .children(menus);
        crate::ui::csd::bare(root, window, cx)
    }
}
