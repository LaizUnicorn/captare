//! The History window (ShareX's History and Image history windows in one).
//!
//! List and grid views with search, kind/host/date/favorite filters, a preview panel,
//! per-entry actions (also on right click), statistics, and paged loading.

use crate::archiving::ArchiveStats;
use std::collections::HashMap;
use std::path::PathBuf;

use captare_core::history::{EntryKind, HistoryEntry, HistoryQuery, HistorySort, HistoryStats};
use chrono::{Datelike, Local, TimeZone};
use gpui::AppContext as _;
use gpui::Focusable as _;
use gpui::{
    App, Context, ElementId, Entity, FocusHandle, Global, KeyDownEvent, MouseButton, MouseDownEvent, Pixels, Point, Subscription, Window, WindowHandle, div, img, prelude::*, px,
};
use gpui_ce_elements::editable_text::{EditableTextState, StringStorage, TextChanged, text_input};

use crate::command::Command;
use crate::i18n::{n_, tr};
use crate::state::AppState;
use crate::theme::{Theme, with_alpha};
use crate::ui::menu::{self, Anchor, MenuItem, MenuState};
use crate::ui::scroll::{bar, scrolls};
use crate::ui::widgets::*;

mod links;
mod picture;
mod preview;
mod views;

const PAGE: u32 = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum View {
    List,
    Grid,
    Stats,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Range {
    Any,
    Today,
    Week,
    Month,
    Year,
    /// From and to the dates typed in the toolbar (either may be empty).
    Custom,
}

/// A date typed in the toolbar: `YYYY-MM-DD` (also `YYYY/MM/DD` or `YYYY.MM.DD`).
fn parse_date(s: &str) -> Option<chrono::NaiveDate> {
    let s = s.trim().replace(['/', '.'], "-");
    chrono::NaiveDate::parse_from_str(&s, "%Y-%m-%d").ok()
}

fn local_midnight(d: chrono::NaiveDate) -> Option<chrono::DateTime<Local>> {
    Local.from_local_datetime(&d.and_hms_opt(0, 0, 0)?).earliest()
}

/// The time span of a custom range: from the start of `from` to the end of `to`.
fn custom_bounds(from: &str, to: &str) -> (Option<chrono::DateTime<Local>>, Option<chrono::DateTime<Local>>) {
    (parse_date(from).and_then(local_midnight), parse_date(to).and_then(|d| d.succ_opt()).and_then(local_midnight))
}

impl Range {
    fn since(self) -> Option<chrono::DateTime<Local>> {
        let now = Local::now();
        let midnight = |d: chrono::NaiveDate| Local.from_local_datetime(&d.and_hms_opt(0, 0, 0)?).earliest();
        match self {
            Range::Any => None,
            Range::Today => midnight(now.date_naive()),
            Range::Week => Some(now - chrono::Duration::days(7)),
            Range::Month => Some(now - chrono::Duration::days(30)),
            Range::Year => midnight(chrono::NaiveDate::from_ymd_opt(now.year(), 1, 1)?),
            Range::Custom => None,
        }
    }
}

/// The toolbar's drop-down menus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dropdown {
    Host,
    Program,
    Sort,
    Columns,
}

/// The list's optional columns: config name and header label.
const COLUMNS: [(&str, &str); 5] = [("program", n_("Program")), ("window", n_("Window Title")), ("host", n_("Host")), ("size", n_("Size")), ("url", n_("URL"))];

/// The optional columns shown now: switched on, and there is room for them.
#[derive(Clone, Copy)]
struct Shown {
    program: bool,
    window: bool,
    host: bool,
    size: bool,
    url: bool,
}

fn sort_label(s: HistorySort) -> &'static str {
    match s {
        HistorySort::Newest => tr("Newest First"),
        HistorySort::Oldest => tr("Oldest First"),
        HistorySort::Name => tr("Name"),
        HistorySort::Size => tr("Largest First"),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Copy {
    Url,
    ShortUrl,
    ThumbnailUrl,
    DeletionUrl,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    OpenFile,
    OpenUrl,
    Copy(Copy),
    Reveal,
    Edit,
    Pin,
    Reupload,
    ToggleFavorite,
    EditTags,
    EditLinks,
    Rename,
    Remove,
    DeleteFile,
}

/// An action on every selected entry (when more than one is selected).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Bulk {
    CopyLinks,
    CopyPaths,
    Reupload,
    Favorite(bool),
    Remove,
    DeleteFiles,
}

impl HistoryWindow {
    /// The exclamation mark beside an entry whose file is gone, damaged or never saved, or
    /// the mark of one whose file is only in an archive or backup.
    pub(super) fn file_alert(&self, id: i64, size: f32, t: &crate::theme::Theme) -> Option<gpui::Stateful<gpui::Div>> {
        let Some(&state) = self.file_states.get(&id) else {
            return self.stored_marks.get(&id).map(|m| crate::ui::main_window::stored_icon(format!("hw-stored-{id}"), m, size, t));
        };
        Some(
            div()
                .id(ElementId::Name(format!("hw-alert-{id}").into()))
                .flex_none()
                .flex()
                .items_center()
                .child(icon("alert", t.warning, size))
                .tooltip(crate::ui::widgets::tooltip_text(state.tip())),
        )
    }
}

pub struct HistoryWindow {
    entries: Vec<HistoryEntry>,
    /// Image shown for an entry in the grid (thumbnail, or a small original), resolved
    /// when the entries load rather than on every frame.
    grid_images: HashMap<i64, PathBuf>,
    /// Entries whose file is gone, damaged or was never saved (looked up with the images).
    file_states: HashMap<i64, crate::ui::main_window::FileState>,
    /// Entries whose file is only in an archive or backup.
    stored_marks: HashMap<i64, crate::history_sources::StoredMark>,
    /// What is on disk for the previewed entry (not looked up on every frame).
    on_disk: OnDisk,
    /// The selection and how many of its entries have their file on disk (looked up when
    /// the selection changes, not on every frame of the panel).
    marked_files: std::cell::RefCell<Option<(Vec<i64>, usize)>>,
    /// The pictures this window shows from files: bounded, freed when it closes.
    images: gpui::Entity<crate::ui::bounded_images::BoundedImageCache>,
    has_more: bool,
    loading: bool,
    /// The last query failed (shown instead of the empty state).
    error: Option<String>,
    /// An action failed (shown under the toolbar until dismissed).
    notice: Option<String>,
    sort: HistorySort,
    /// Plays the selected entry's file in the side panel.
    player: Option<Entity<crate::ui::player::Player>>,
    /// Plays an animated thumbnail (GIF, WebP, APNG, PNG, AVIF, JXL) while the pointer hovers it.
    hover_anim: Option<(i64, Entity<crate::ui::player::Player>, gpui::Subscription)>,
    /// Tells a quick double click (open) from a slow one (side panel).
    clicks: crate::ui::clicks::Clicks,
    /// The side panel was put away with a slow double click.
    panel_hidden: bool,
    /// Scroll state of the (virtualized) list view.
    list_scroll: gpui::UniformListScrollHandle,
    /// Scroll state of the grid view.
    grid_scroll: gpui::ScrollHandle,
    generation: u64,
    kind: Option<EntryKind>,
    host: Option<String>,
    hosts: Vec<String>,
    program: Option<String>,
    programs: Vec<String>,
    /// Leave out entries whose file is gone.
    hide_missing: bool,
    /// How many entries were read for `entries` (more than are listed with `hide_missing`).
    read: u32,
    /// The search as it is remembered: a moment after the last key.
    kept_search: String,
    range: Range,
    favorites_only: bool,
    view: View,
    thumb: u32,
    /// The entry last clicked or moved to; always in `marked` when set.
    selected: Option<i64>,
    /// Where Shift ranges start (the last entry clicked without Shift).
    anchor: Option<i64>,
    /// Every selected entry, in the order they were picked.
    marked: Vec<i64>,
    menu: MenuState<i64>,
    /// Open toolbar drop-down and where it was clicked.
    dropdown: Option<(Dropdown, Point<Pixels>)>,
    confirm_delete: bool,
    /// When Shift+Delete was last pressed (see [`answers_delete`]).
    delete_pressed: Option<std::time::Instant>,
    editing_tags: bool,
    /// The tags field is renaming the selected entry's file instead.
    renaming: bool,
    /// The links of the selected entry are being edited.
    links: Option<links::LinksForm>,
    from_date: Entity<EditableTextState>,
    to_date: Entity<EditableTextState>,
    /// What the date fields hold (kept for the saved view options).
    custom_dates: (String, String),
    /// List columns switched off (see [`COLUMNS`]).
    hidden_columns: Vec<String>,
    search: Entity<EditableTextState>,
    tags: Entity<EditableTextState>,
    stats: Option<Result<HistoryStats, String>>,
    /// The archives, for the statistics (none when nothing was archived).
    archive_stats: Option<ArchiveStats>,
    /// The view options last written to the config (saved again only when they change).
    saved_prefs: captare_core::config::HistoryViewPrefs,
    /// Metadata for entries backed by an archive or backup (loaded when selected).
    source_info: HashMap<i64, crate::history_sources::StoredSource>,
    /// Extracted/decrypted local paths ready to use for archived/backup entries.
    resolved_paths: HashMap<i64, PathBuf>,
    /// Thumbnails generated/found for archived/backup entries.
    source_thumbs: HashMap<i64, PathBuf>,
    /// Entries currently being looked up or extracted.
    source_loading: std::collections::HashSet<i64>,
    /// Per-entry error when loading from an archive or backup failed.
    source_errors: HashMap<i64, String>,
    /// Session passwords typed for locked archives/backups.
    passwords: HashMap<PathBuf, captare_tools::archive::SecretString>,
    /// Session private key files chosen for locked archives/backups (doesn't overwrite Settings).
    key_files: HashMap<PathBuf, PathBuf>,
    /// Actions queued while an entry's archive/backup copy is still extracting.
    pending_actions: HashMap<i64, Action>,
    /// Locked archive/backup waiting for a password or key: (container, lock, entry id, pending action).
    asking_unlock: Option<(PathBuf, captare_tools::archive::Locked, i64, Option<Action>)>,
    /// Password input for the inline unlock banner.
    unlock_password: Entity<EditableTextState>,
    focus: FocusHandle,
    _subs: Vec<Subscription>,
}

/// Entries read for the list, with what the disk says about them.
#[derive(Default)]
struct Page {
    entries: Vec<HistoryEntry>,
    /// Entries looked at, listed or not.
    read: u32,
    more: bool,
    hosts: Vec<String>,
    programs: Vec<String>,
    images: Vec<(i64, PathBuf)>,
    states: Vec<(i64, crate::ui::main_window::FileState)>,
    stored: Vec<(i64, crate::history_sources::StoredMark)>,
}

struct HistoryHandle(Option<WindowHandle<HistoryWindow>>);
impl Global for HistoryHandle {}

fn window_title() -> String {
    crate::ui::window::title(tr("History"))
}

/// The history changed elsewhere (capture, upload, deletion from Home): reload the
/// open window, keeping as many entries loaded as before.
pub fn refresh(cx: &mut App) {
    // Deferred, like `main_window::refresh_home`: the caller may be updating this window.
    cx.defer(|cx| {
        if let Some(h) = cx.try_global::<HistoryHandle>().and_then(|g| g.0) {
            let _ = h.update(cx, |hw, _, cx| hw.refresh(cx));
        }
    });
}

/// Show a failure's line in the History window. Where it can't be seen (the window is
/// closed or in the background), a notification says it too.
fn show_failure(line: String, cx: &mut App) {
    // Through the window, not the view: a running scan keeps the view after the window closed.
    let seen = cx.try_global::<HistoryHandle>().and_then(|g| g.0).and_then(|h| {
        h.update(cx, |hw, window, cx| {
            hw.notice = Some(line.clone());
            cx.notify();
            window.is_window_active()
        })
        .ok()
    });
    if seen != Some(true) {
        crate::pipeline::show_unseen(line, cx);
    }
}

pub fn open(cx: &mut App) {
    open_view(false, cx);
}

/// Open the history window on its statistics view (sidebar "Stats…").
pub fn open_stats(cx: &mut App) {
    open_view(true, cx);
}

fn open_view(stats: bool, cx: &mut App) {
    let default_view = if stats { View::Stats } else { View::List };
    if let Some(h) = cx.try_global::<HistoryHandle>().and_then(|g| g.0) {
        let ok = h
            .update(cx, |hw, window, cx| {
                if stats {
                    hw.view = View::Stats;
                    hw.load_stats(cx);
                } else if hw.view == View::Stats {
                    // "History…" after "Stats…": back to the list or grid last used.
                    hw.view = if hw.saved_prefs.view == "grid" { View::Grid } else { View::List };
                }
                crate::ui::csd::set_title(window, &window_title());
                // Keep the scroll position and selection.
                hw.refresh(cx);
                crate::ui::window::raise(window);
            })
            .is_ok();
        if ok {
            return;
        }
    }
    let bounds = crate::ui::window::centered_bounds(1100.0, 720.0, (100.0, 100.0), cx);
    let opts = crate::ui::window::app_window_options(window_title(), bounds, (760.0, 460.0));
    match crate::ui::window::open(cx, opts, move |window, cx| {
        crate::ui::window::trace_first_frame("History", window);
        cx.new(|cx| {
            let search = cx.new(|cx| EditableTextState::new(StringStorage::default(), cx));
            let tags = cx.new(|cx| EditableTextState::new(StringStorage::default(), cx));
            let from_date = cx.new(|cx| EditableTextState::new(StringStorage::default(), cx));
            let to_date = cx.new(|cx| EditableTextState::new(StringStorage::default(), cx));
            let unlock_password = cx.new(|cx| EditableTextState::new(StringStorage::default(), cx));
            let subs = vec![
                cx.subscribe(&search, |hw: &mut HistoryWindow, _, _: &TextChanged, cx| {
                    hw.reload(cx);
                    hw.keep_search(cx);
                }),
                cx.subscribe(&from_date, |hw: &mut HistoryWindow, _, _: &TextChanged, cx| hw.dates_changed(cx)),
                cx.subscribe(&to_date, |hw: &mut HistoryWindow, _, _: &TextChanged, cx| hw.dates_changed(cx)),
                cx.observe_window_activation(window, |hw: &mut HistoryWindow, window, cx| {
                    // Pick up changes made elsewhere without losing the place.
                    if window.is_window_active() {
                        hw.refresh(cx);
                    }
                }),
            ];
            let focus = cx.focus_handle();
            focus.focus(window, cx);
            let mut hw = HistoryWindow {
                entries: vec![],
                grid_images: HashMap::new(),
                file_states: HashMap::new(),
                stored_marks: HashMap::new(),
                on_disk: OnDisk::default(),
                marked_files: Default::default(),
                images: crate::ui::bounded_images::BoundedImageCache::new(crate::ui::bounded_images::WINDOW_BUDGET, cx),
                has_more: false,
                loading: false,
                error: None,
                notice: None,
                player: None,
                hover_anim: None,
                clicks: Default::default(),
                panel_hidden: false,
                sort: HistorySort::Newest,
                list_scroll: gpui::UniformListScrollHandle::new(),
                grid_scroll: gpui::ScrollHandle::new(),
                generation: 0,
                kind: None,
                host: None,
                hosts: vec![],
                program: None,
                programs: vec![],
                hide_missing: false,
                read: 0,
                kept_search: String::new(),
                range: Range::Any,
                favorites_only: false,
                view: default_view,
                thumb: 200,
                selected: None,
                anchor: None,
                marked: Vec::new(),
                menu: MenuState::new(),
                dropdown: None,
                confirm_delete: false,
                delete_pressed: None,
                editing_tags: false,
                renaming: false,
                links: None,
                from_date,
                to_date,
                custom_dates: Default::default(),
                hidden_columns: Vec::new(),
                search,
                tags,
                stats: None,
                archive_stats: None,
                saved_prefs: Default::default(),
                source_info: HashMap::new(),
                resolved_paths: HashMap::new(),
                source_thumbs: HashMap::new(),
                source_loading: std::collections::HashSet::new(),
                source_errors: HashMap::new(),
                passwords: HashMap::new(),
                key_files: HashMap::new(),
                pending_actions: HashMap::new(),
                asking_unlock: None,
                unlock_password,
                focus,
                _subs: subs,
            };
            hw.load_prefs(stats, cx);
            let (from, to) = hw.custom_dates.clone();
            hw.from_date.update(cx, |s, cx| s.emplace(&from, cx));
            hw.to_date.update(cx, |s, cx| s.emplace(&to, cx));
            let last = hw.kept_search.clone();
            hw.search.update(cx, |s, cx| s.emplace(&last, cx));
            hw.reload(cx);
            hw
        })
    }) {
        Ok(h) => cx.set_global(HistoryHandle(Some(h))),
        Err(e) => log::error!("cannot open history window: {e:#}"),
    }
}

impl HistoryWindow {
    fn query(&self, cx: &App, offset: u32, limit: u32) -> HistoryQuery {
        let s = self.search.read(cx).as_str().trim().to_string();
        HistoryQuery {
            search: (!s.is_empty()).then_some(s),
            kind: self.kind,
            host: self.host.clone(),
            program: self.program.clone(),
            favorites_only: self.favorites_only,
            since: if self.range == Range::Custom { custom_bounds(&self.custom_dates.0, &self.custom_dates.1).0 } else { self.range.since() },
            until: if self.range == Range::Custom { custom_bounds(&self.custom_dates.0, &self.custom_dates.1).1 } else { None },
            limit,
            offset,
            sort: self.sort,
        }
    }

    /// Reload from the first page (filters changed).
    /// A date field changed: filter again once both fields hold a date or nothing.
    fn dates_changed(&mut self, cx: &mut Context<Self>) {
        let from = self.from_date.read(cx).as_str().trim().to_string();
        let to = self.to_date.read(cx).as_str().trim().to_string();
        let ok = |s: &str| s.is_empty() || parse_date(s).is_some();
        if (from.clone(), to.clone()) == self.custom_dates || !ok(&from) || !ok(&to) {
            cx.notify();
            return;
        }
        self.custom_dates = (from, to);
        if self.range == Range::Custom {
            self.reload(cx);
        }
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        self.list_scroll.scroll_to_item(0, gpui::ScrollStrategy::Top);
        self.grid_scroll.set_offset(gpui::point(px(0.0), px(0.0)));
        self.fetch(0, PAGE, PAGE / 2, cx);
        if self.view == View::Stats {
            self.load_stats(cx);
        }
    }

    /// Reload the same filters in place (the data changed), keeping what was loaded.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        let n = self.read.div_ceil(PAGE).max(1) * PAGE;
        self.fetch(0, n, 0, cx);
        if self.view == View::Stats {
            self.load_stats(cx);
        }
    }

    /// Read `limit` entries from `offset`; while entries are left out ([`Self::hide_missing`]),
    /// more of them until `goal` can be listed.
    fn fetch(&mut self, offset: u32, limit: u32, goal: u32, cx: &mut Context<Self>) {
        /// Pages looked through for `goal`: then the user decides whether to go on.
        const PAGES: u32 = 25;
        self.generation += 1;
        let generation = self.generation;
        self.loading = true;
        let mut q = self.query(cx, offset, limit);
        let hide = self.hide_missing;
        let hist = AppState::get(cx).history.clone();
        let keep = AppState::config(cx).history.keep_thumbnails;
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_spawn(async move {
                    let mut page = Page::default();
                    for _ in 0..PAGES {
                        let h = hist.lock().map_err(|_| anyhow::anyhow!("the history database is unavailable"))?;
                        let mut entries = h.query(&q)?;
                        // Recorded hashes, for the marks (one quick lookup each, while it's open).
                        let records: std::collections::HashMap<i64, captare_core::integrity::Record> =
                            entries.iter().filter_map(|e| Some((e.id, h.hash_record(e.file_path.as_deref()?).ok().flatten()?))).collect();
                        if page.read == 0 {
                            page.hosts = h.hosts()?;
                            page.programs = h.programs()?;
                        }
                        drop(h);
                        let got = entries.len() as u32;
                        page.read += got;
                        page.more = got == q.limit;
                        q.offset += got;
                        let mut states: HashMap<i64, crate::ui::main_window::FileState> = entries
                            .iter()
                            .filter_map(|e| {
                                crate::ui::main_window::FileState::of(e.kind, e.file_path.as_deref(), e.best_url().is_some(), records.get(&e.id)).map(|s| (e.id, s))
                            })
                            .collect();
                        let h = hist.lock().map_err(|_| anyhow::anyhow!("the history database is unavailable"))?;
                        // Files kept in an archive or backup are not missing.
                        let archived_ids = h.all_archived_history_ids().unwrap_or_default();
                        let backup_ids = h.all_backup_history_ids().unwrap_or_default();
                        let stored = |id: &i64| archived_ids.contains(id) || backup_ids.contains(id);
                        drop(h);
                        states.retain(|id, st| {
                            if !matches!(st, crate::ui::main_window::FileState::Missing | crate::ui::main_window::FileState::NotSaved) || !stored(id) {
                                return true;
                            }
                            page.stored.extend(crate::history_sources::lookup_blocking(&hist, *id).map(|s| (*id, crate::history_sources::StoredMark::of(&s))));
                            false
                        });
                        if hide {
                            let gone = |id: &i64| states.get(id) == Some(&crate::ui::main_window::FileState::Missing);
                            entries.retain(|e| !gone(&e.id) || stored(&e.id));
                            states.retain(|id, _| entries.iter().any(|e| e.id == *id));
                        }
                        page.images.extend(entries.iter().filter_map(|e| grid_image(e, keep).map(|p| (e.id, p))));
                        page.states.extend(states);
                        page.entries.extend(entries);
                        if !hide || !page.more || page.entries.len() as u32 >= goal {
                            break;
                        }
                    }
                    anyhow::Ok(page)
                })
                .await;
            let _ = this.update(cx, |hw, cx| {
                if hw.generation != generation {
                    return;
                }
                hw.loading = false;
                let page = match res {
                    Ok(p) => {
                        hw.error = None;
                        p
                    }
                    Err(e) => {
                        log::error!("history: {e:#}");
                        hw.error = Some(format!("{e:#}"));
                        Page { hosts: hw.hosts.clone(), programs: hw.programs.clone(), ..Default::default() }
                    }
                };
                hw.has_more = page.more;
                if offset == 0 {
                    hw.entries = page.entries;
                    hw.read = page.read;
                    hw.grid_images.clear();
                    hw.file_states.clear();
                    hw.stored_marks.clear();
                    hw.on_disk.forget();
                    hw.marked_files.take();
                    hw.hosts = page.hosts;
                    hw.programs = page.programs;
                } else {
                    hw.entries.extend(page.entries);
                    hw.read += page.read;
                }
                hw.grid_images.extend(page.images);
                hw.file_states.extend(page.states);
                hw.stored_marks.extend(page.stored);
                hw.drop_missing();
                #[cfg(debug_assertions)]
                hw.apply_test_hook(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn load_stats(&mut self, cx: &mut Context<Self>) {
        let hist = AppState::get(cx).history.clone();
        cx.spawn(async move |this, cx| {
            let st = cx
                .background_spawn(async move {
                    match hist.lock() {
                        Ok(h) => {
                            let archives = h.archive_summaries().inspect_err(|e| log::warn!("cannot read the archive records for the statistics: {e:#}")).unwrap_or_default();
                            drop(h);
                            h_stats(&hist).map(|st| (st, ArchiveStats::of(&archives)))
                        }
                        Err(_) => Err(tr("The history database is unavailable.").to_string()),
                    }
                })
                .await;
            let (st, archives) = match st {
                Ok((st, a)) => (Ok(st), a),
                Err(e) => (Err(e), None),
            };
            if let Err(e) = &st {
                crate::trail::error("cannot read the history statistics", e);
            }
            let _ = this.update(cx, |hw, cx| {
                hw.stats = Some(st);
                hw.archive_stats = archives;
                cx.notify();
            });
        })
        .detach();
    }

    fn selected_entry(&self) -> Option<&HistoryEntry> {
        self.selected.and_then(|id| self.entries.iter().find(|e| e.id == id))
    }

    /// Select only `id`.
    fn select(&mut self, id: i64, cx: &mut Context<Self>) {
        if self.selected != Some(id) || self.marked.len() > 1 {
            self.confirm_delete = false;
            self.stop_editing();
            self.unlock_password.update(cx, |s, cx| s.emplace("", cx));
        }
        self.selected = Some(id);
        self.anchor = Some(id);
        self.marked = vec![id];
        self.ensure_source(id, false, None, cx);
        cx.notify();
    }

    /// Best local file path for an entry: its live file on disk, or an already-extracted
    /// archived/backup copy.
    pub(super) fn effective_file(&self, e: &HistoryEntry) -> Option<PathBuf> {
        e.file_path
            .clone()
            .filter(|p| p.exists())
            .or_else(|| self.resolved_paths.get(&e.id).cloned().filter(|p| p.exists()))
    }

    /// Look up and (for local, unlocked sources) extract an entry's archive/backup copy in the
    /// background. Remote sources only load when `allow_remote` is true.
    fn ensure_source(&mut self, id: i64, allow_remote: bool, then: Option<Action>, cx: &mut Context<Self>) {
        let Some(e) = self.entries.iter().find(|e| e.id == id).cloned() else { return };
        if e.file_path.as_ref().is_some_and(|p| p.exists()) {
            return;
        }
        if let Some(p) = self.resolved_paths.get(&id).filter(|p| p.exists()).cloned() {
            if let Some(action) = then {
                self.run_with_path(id, p, action, cx);
            }
            return;
        }
        if self.source_loading.contains(&id) {
            if let Some(action) = then {
                self.pending_actions.insert(id, action);
            }
            return;
        }
        let known_src = self.source_info.get(&id).cloned();
        if !allow_remote
            && then.is_none()
            && known_src.as_ref().is_some_and(|s| s.is_remote())
        {
            return;
        }
        let hist = AppState::get(cx).history.clone();
        let st = AppState::get(cx);
        let env = crate::archiving_remote::Env { registry: st.registry.clone(), config: st.config.clone(), secrets: st.secrets.clone() };
        let pw_map = self.passwords.clone();
        let key_map = self.key_files.clone();
        let cfg_key = AppState::config(cx).archive.key_file.clone();
        let saved_pw = AppState::get(cx).secrets.get(crate::archiving::PASSWORD_KEY).filter(|p| !p.is_empty()).map(|p| captare_tools::archive::SecretString::from(p.to_string()));
        if let Some(action) = then {
            self.pending_actions.insert(id, action);
        }
        self.source_loading.insert(id);
        self.source_errors.remove(&id);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let candidates = crate::history_sources::candidates_blocking(&hist, id);
                    if candidates.is_empty() {
                        return Ok(None);
                    }
                    let mut first_locked = None;
                    let mut last_err = None;
                    for src in candidates {
                        if !src.reachable() {
                            if last_err.is_none() {
                                last_err = Some((Some(src.clone()), anyhow::anyhow!("{} is missing or unreachable", src.label())));
                            }
                            continue;
                        }
                        if src.is_remote() {
                            if first_locked.is_some() {
                                continue;
                            }
                            if !allow_remote {
                                let thumb = crate::history_sources::cached_thumb(&src);
                                return Ok(Some((src, None, thumb)));
                            }
                        }
                        let pw = pw_map.get(src.container_path()).cloned().or_else(|| saved_pw.clone());
                        let key_file = key_map.get(src.container_path()).cloned().or_else(|| cfg_key.clone());
                        let unlock = captare_tools::archive::Unlock { password: pw, key_file };
                        match crate::history_sources::extract_blocking(&src, &env, &unlock) {
                            Ok(path) => {
                                let thumb = crate::history_sources::cached_thumb(&src).or_else(|| crate::history_sources::make_thumb_blocking(&src, &path));
                                return Ok(Some((src, Some(path), thumb)));
                            }
                            Err(err) => {
                                if captare_tools::archive::locked_out(&err).is_some() {
                                    if first_locked.is_none() {
                                        first_locked = Some((Some(src), err));
                                    }
                                    continue;
                                }
                                last_err = Some((Some(src), err));
                            }
                        }
                    }
                    match first_locked.or(last_err) {
                        Some(e) => Err(e),
                        None => Ok(None),
                    }
                })
                .await;
            let _ = this.update(cx, |hw, cx| {
                hw.source_loading.remove(&id);
                let queued = hw.pending_actions.remove(&id);
                match result {
                    Ok(None) => {}
                    Ok(Some((src, maybe_path, maybe_thumb))) => {
                        hw.source_info.insert(id, src);
                        if let Some(t) = maybe_thumb {
                            hw.source_thumbs.insert(id, t.clone());
                            hw.grid_images.entry(id).or_insert(t);
                        }
                        if let Some(p) = maybe_path {
                            hw.resolved_paths.insert(id, p.clone());
                            hw.source_errors.remove(&id);
                            if hw.asking_unlock.as_ref().is_some_and(|(_, _, aid, _)| *aid == id) {
                                hw.asking_unlock = None;
                            }
                            if let Some(action) = queued {
                                hw.run_with_path(id, p, action, cx);
                            }
                        } else if let Some(action) = queued
                            && !allow_remote
                        {
                            hw.ensure_source(id, true, Some(action), cx);
                        }
                    }
                    Err((maybe_src, err)) => {
                        let msg = format!("{err:#}");
                        if let Some(src) = maybe_src {
                            let container = src.container_path().to_path_buf();
                            hw.source_info.insert(id, src);
                            if let Some(locked) = captare_tools::archive::locked_out(&err) {
                                hw.passwords.remove(&container);
                                hw.asking_unlock = Some((container, locked, id, queued));
                                hw.source_errors.insert(id, msg);
                                cx.notify();
                                return;
                            }
                        }
                        hw.source_errors.insert(id, msg);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Execute an action directly on a stored file copy (never mutating a backup or saving
    /// edits into Captare's temporary scratch directory).
    fn run_with_path(&mut self, id: i64, p: PathBuf, action: Action, cx: &mut Context<Self>) {
        let commands = AppState::get(cx).commands.clone();
        let src = self.source_info.get(&id).cloned();
        match action {
            Action::OpenFile => {
                if !crate::history_sources::is_safe_to_open(&p) {
                    self.notice = Some(tr("This file type cannot be opened directly from an archive or backup.").to_string());
                    return;
                }
                if let Some(s) = src
                    && let Some(direct) = s.direct_local_path()
                {
                    cx.spawn(async move |this, cx| {
                        let r = cx.background_spawn(async move { crate::history_sources::copy_for_open_blocking(&s, &direct) }).await;
                        let _ = this.update(cx, |hw, cx| match r {
                            Ok(copy) => AppState::get(cx).commands.send(Command::OpenPath { path: copy }),
                            Err(e) => {
                                log::warn!("cannot copy stored file for opening: {e:#}");
                                hw.notice = Some(trf!("Cannot open file: {error}", error = format!("{e:#}")));
                                cx.notify();
                            }
                        });
                    })
                    .detach();
                    return;
                }
                commands.send(Command::OpenPath { path: p });
            }
            Action::Edit => crate::ui::editor::open_copy(p, cx),
            Action::Pin => crate::ui::pin::open_copy(p, cx),
            Action::Reupload => crate::pipeline::upload_files_as_copy(vec![p], None, cx),
            Action::Reveal => {
                if let Some(s) = src.filter(|s| !s.is_remote() && s.container_path().exists()) {
                    commands.send(Command::RevealPath { path: s.container_path().to_path_buf() });
                } else {
                    commands.send(Command::RevealPath { path: p });
                }
            }
            _ => {}
        }
    }

    pub(super) fn submit_unlock_password(&mut self, cx: &mut Context<Self>) {
        let pw = self.unlock_password.read(cx).as_str().to_string();
        if pw.is_empty() {
            return;
        }
        self.unlock_password.update(cx, |s, cx| s.emplace("", cx));
        if let Some((container, _, id, then)) = self.asking_unlock.take() {
            self.passwords.insert(container, captare_tools::archive::SecretString::from(pw));
            self.source_errors.remove(&id);
            self.ensure_source(id, true, then, cx);
        }
    }

    pub(super) fn choose_unlock_key(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async move { crate::ui::dialogs::open_file_dialog(tr("Choose Your Private Key File"), false, false, &[]) }).await;
            let _ = this.update(cx, |hw, cx| {
                if let Ok(Some(file)) = r.map(|f| f.into_iter().next())
                    && let Some((container, _, id, then)) = hw.asking_unlock.take()
                {
                    hw.key_files.insert(container, file);
                    hw.source_errors.remove(&id);
                    hw.ensure_source(id, true, then, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn scan_all_sources(&mut self, cx: &mut Context<Self>) {
        if crate::history_sources::is_scanning() {
            return;
        }
        let scanning = tr("Scanning Captare folders, archives, and backups…");
        self.notice = Some(scanning.to_string());
        cx.notify();
        let ent = cx.entity();
        crate::history_sources::scan_all(cx, move |report, cx| {
            ent.update(cx, |hw, cx| {
                // A failure that came in during the scan stays.
                if hw.notice.as_ref().is_none_or(|n| n == scanning) {
                    hw.notice = Some(report.summary_line());
                }
                hw.reload(cx);
                cx.notify();
            });
        });
    }

    /// Put the fields of the side panel away.
    fn stop_editing(&mut self) {
        self.editing_tags = false;
        self.renaming = false;
        self.links = None;
    }

    /// Remember the search once typing paused.
    fn keep_search(&mut self, cx: &mut Context<Self>) {
        if !AppState::config(cx).history.remember_search {
            return;
        }
        let generation = self.generation;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_secs(1)).await;
            let _ = this.update(cx, |hw, cx| {
                let now = hw.search.read(cx).as_str().trim().to_string();
                if hw.generation == generation && now != hw.kept_search {
                    hw.kept_search = now;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn is_marked(&self, id: i64) -> bool {
        self.marked.contains(&id)
    }

    fn clear_selection(&mut self, cx: &mut Context<Self>) {
        self.selected = None;
        self.anchor = None;
        self.marked.clear();
        self.confirm_delete = false;
        self.stop_editing();
        cx.notify();
    }

    /// Forget selected entries that are no longer listed.
    fn drop_missing(&mut self) {
        let entries = &self.entries;
        self.marked.retain(|id| entries.iter().any(|e| e.id == *id));
        if self.selected.is_some_and(|id| !self.marked.contains(&id)) {
            self.selected = self.marked.last().copied();
        }
        if self.anchor.is_some_and(|id| !entries.iter().any(|e| e.id == id)) {
            self.anchor = self.selected;
        }
        if self.marked.is_empty() {
            self.confirm_delete = false;
            self.stop_editing();
        }
    }

    /// A click on an entry: plain selects it alone (or clears the selection when it is
    /// the only one selected), Ctrl adds or removes it, Shift selects the range from
    /// the last clicked entry.
    fn click_entry(&mut self, id: i64, m: &gpui::Modifiers, cx: &mut Context<Self>) {
        let ctrl = m.control || m.platform;
        if m.shift
            && let Some(anchor) = self.anchor.or(self.selected)
        {
            self.select_range(anchor, id, ctrl);
        } else if ctrl {
            if let Some(i) = self.marked.iter().position(|x| *x == id) {
                self.marked.remove(i);
                self.selected = self.marked.last().copied();
            } else {
                self.marked.push(id);
                self.selected = Some(id);
            }
            self.anchor = self.selected;
            self.confirm_delete = false;
            self.stop_editing();
        } else if self.marked == [id] {
            self.clear_selection(cx);
            return;
        } else {
            self.select(id, cx);
        }
        cx.notify();
    }

    /// Select the entries from `anchor` to `to` (keeping the rest when `add`); the
    /// anchor stays so further Shift clicks change the same range, and `to` becomes
    /// the current entry.
    fn select_range(&mut self, anchor: i64, to: i64, add: bool) {
        let pos = |id: i64| self.entries.iter().position(|e| e.id == id);
        let (Some(a), Some(b)) = (pos(anchor), pos(to)) else { return };
        let range: Vec<i64> = self.entries[a.min(b)..=a.max(b)].iter().map(|e| e.id).collect();
        if !add {
            self.marked.clear();
        }
        for id in range {
            if !self.marked.contains(&id) {
                self.marked.push(id);
            }
        }
        self.anchor = Some(anchor);
        self.selected = Some(to);
        self.confirm_delete = false;
        self.stop_editing();
    }

    fn open_menu(&mut self, id: i64, at: Point<Pixels>) {
        self.menu.show(id, Anchor::Point(at));
    }

    /// Close the context menu and the drop-downs; false when none was open.
    fn close_menus(&mut self) -> bool {
        let open = self.menu.is_open();
        self.menu.close();
        self.dropdown.take().is_some() || open
    }

    /// The selected entries, in list order.
    /// Let an entry's file, or those of the whole selection, be dragged into another program.
    fn draggable(&self, el: gpui::Stateful<gpui::Div>, id: i64, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let view = cx.weak_entity();
        crate::ui::drag_out::drag_out(el, move |cx| {
            view.update(cx, |hw, _| {
                let all = hw.is_marked(id);
                let entries: Vec<HistoryEntry> = hw.entries.iter().filter(|e| e.id == id || (all && hw.is_marked(e.id))).cloned().collect();
                crate::ui::entry_menu::files(&entries)
            })
            .unwrap_or_default()
        })
    }

    fn marked_entries(&self) -> Vec<HistoryEntry> {
        self.entries.iter().filter(|e| self.marked.contains(&e.id)).cloned().collect()
    }

    /// How many selected entries have their file on disk.
    fn marked_files(&self) -> usize {
        let mut cached = self.marked_files.borrow_mut();
        match &*cached {
            Some((ids, n)) if *ids == self.marked => *n,
            _ => {
                let n = self.entries.iter().filter(|e| self.marked.contains(&e.id) && e.file_path.as_ref().is_some_and(|p| p.exists())).count();
                *cached = Some((self.marked.clone(), n));
                n
            }
        }
    }

    fn run_bulk(&mut self, action: Bulk, cx: &mut Context<Self>) {
        self.menu.close();
        let entries = self.marked_entries();
        let commands = AppState::get(cx).commands.clone();
        let files = || entries.iter().filter_map(|e| e.file_path.clone()).filter(|p| p.exists()).collect::<Vec<_>>();
        match action {
            Bulk::CopyLinks => {
                let text = entries.iter().filter_map(|e| e.best_url()).collect::<Vec<_>>().join("\n");
                if !text.is_empty() {
                    commands.send(Command::CopyText { text });
                }
            }
            Bulk::CopyPaths => {
                let text = entries.iter().filter_map(|e| e.file_path.as_ref()).map(|p| p.display().to_string()).collect::<Vec<_>>().join("\n");
                if !text.is_empty() {
                    commands.send(Command::CopyText { text });
                }
            }
            Bulk::Reupload => {
                let f = files();
                if !f.is_empty() {
                    crate::pipeline::upload_files(f, None, cx);
                }
            }
            Bulk::Favorite(fav) => {
                let ids: Vec<i64> = entries.iter().map(|e| e.id).collect();
                let ids2 = ids.clone();
                self.with_history(cx, move |h| ids2.iter().try_for_each(|id| h.set_favorite(*id, fav)).map_err(Into::into));
                for x in self.entries.iter_mut().filter(|x| ids.contains(&x.id)) {
                    x.favorite = fav;
                }
                if self.favorites_only && !fav {
                    self.entries.retain(|x| !ids.contains(&x.id));
                    self.drop_missing();
                }
            }
            Bulk::Remove => {
                let ids: Vec<i64> = entries.iter().map(|e| e.id).collect();
                self.forget(ids, cx);
            }
            Bulk::DeleteFiles => {
                if !self.confirm_delete {
                    // The question is asked in the side panel: show it.
                    self.panel_hidden = false;
                    self.confirm_delete = true;
                } else {
                    self.confirm_delete = false;
                    self.close_player(cx);
                    self.delete_files(entries.iter().filter_map(|e| Some((e.id, e.file_path.clone()?))).collect(), false, cx);
                }
            }
        }
        cx.notify();
    }

    /// Delete these entries' files off the UI thread; the entries whose file is deleted then
    /// leave History, and with `gone_too` also those whose file was gone already.
    fn delete_files(&mut self, files: Vec<(i64, PathBuf)>, gone_too: bool, cx: &mut Context<Self>) {
        let to_trash = AppState::config(cx).general.delete_to_trash;
        cx.spawn(async move |hw, cx| {
            let total = files.len();
            let (gone, failed) = cx
                .background_spawn(async move {
                    let (mut gone, mut failed) = (Vec::new(), Vec::new());
                    for (id, p) in files {
                        match crate::deleting::delete(&p, to_trash) {
                            Ok(deleted) if deleted || gone_too => gone.push(id),
                            Ok(_) => {}
                            Err(e) => failed.push(format!("{e:#}")),
                        }
                    }
                    (gone, failed)
                })
                .await;
            log::info!("history: deleted the files of {} of {total} entries, {} failed", gone.len(), failed.len());
            if !failed.is_empty() {
                let e = failed.join("; ");
                crate::trail::error("cannot delete file", &e);
                cx.update(|cx| show_failure(trf!("Cannot delete the file: {error}", error = e), cx));
            }
            // Closed meanwhile: what is deleted still leaves History.
            let Some(hw) = hw.upgrade() else { return cx.update(|cx| crate::ui::main_window::forget_entries(gone, cx)) };
            hw.update(cx, |hw, cx| {
                hw.forget(gone, cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Stop playing before a file is changed: on Windows it can't be deleted or renamed
    /// while the media helper reads it.
    fn close_player(&mut self, cx: &mut Context<Self>) {
        if let Some(p) = self.player.take() {
            p.update(cx, |p, _| p.close());
        }
    }

    /// Remove entries from the history (and their thumbnails).
    fn forget(&mut self, ids: Vec<i64>, cx: &mut Context<Self>) {
        if ids.is_empty() {
            return;
        }
        log::info!("history: removing {} entries", ids.len());
        for id in &ids {
            crate::pipeline::remove_thumbnail(*id);
        }
        self.entries.retain(|x| !ids.contains(&x.id));
        self.with_history(cx, move |h| ids.iter().try_for_each(|id| h.delete(*id)).map_err(Into::into));
        self.drop_missing();
    }

    /// Select the entry at `i` (clamped) and scroll it into view.
    fn select_index(&mut self, i: usize, cx: &mut Context<Self>) {
        let Some(last) = self.entries.len().checked_sub(1) else { return };
        let i = i.min(last);
        let id = self.entries[i].id;
        self.select(id, cx);
        match self.view {
            View::List => self.list_scroll.scroll_to_item(i, gpui::ScrollStrategy::Nearest),
            View::Grid => self.grid_scroll.scroll_to_item(i),
            View::Stats => {}
        }
    }

    /// Open the entry's file, else its archive/backup copy, else its link (double click, Enter).
    fn open_entry(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        let has_live = self.entries.iter().find(|e| e.id == id).and_then(|e| e.file_path.as_ref()).is_some_and(|p| p.exists());
        if has_live || self.resolved_paths.get(&id).is_some_and(|p| p.exists()) {
            self.run(id, Action::OpenFile, window, cx);
            return;
        }
        if crate::history_sources::stored_kind(id, cx).is_some() {
            self.ensure_source(id, true, Some(Action::OpenFile), cx);
            return;
        }
        self.run(id, Action::OpenUrl, window, cx);
    }

    fn run(&mut self, id: i64, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        self.menu.close();
        let Some(e) = self.entries.iter().find(|e| e.id == id).cloned() else {
            return;
        };
        let commands = AppState::get(cx).commands.clone();
        let file = self.effective_file(&e);
        let url = e.best_url().map(str::to_string);
        let stored_src = self.source_info.get(&id).cloned();
        let has_stored = stored_src.is_some() || crate::history_sources::stored_kind(id, cx).is_some();
        match action {
            Action::OpenFile => {
                if let Some(p) = live_file_opt(&e) {
                    commands.send(Command::OpenPath { path: p });
                } else if let Some(p) = file {
                    self.run_with_path(id, p, Action::OpenFile, cx);
                } else if has_stored {
                    self.ensure_source(id, true, Some(Action::OpenFile), cx);
                }
            }
            Action::OpenUrl => {
                if let Some(u) = url {
                    commands.send(Command::OpenUrl { url: u });
                }
            }
            Action::Copy(what) => {
                let text = match what {
                    Copy::Url => e.url.clone().or(e.short_url.clone()),
                    Copy::ShortUrl => e.short_url.clone(),
                    Copy::ThumbnailUrl => e.thumbnail_url.clone(),
                    Copy::DeletionUrl => e.deletion_url.clone(),
                };
                if let Some(t) = text {
                    commands.send(Command::CopyText { text: t });
                }
            }
            Action::Reveal => {
                if let Some(p) = e.file_path.clone().filter(|p| p.exists()) {
                    commands.send(Command::RevealPath { path: p });
                } else if let Some(src) = stored_src.filter(|s| !s.is_remote() && s.container_path().exists()) {
                    commands.send(Command::RevealPath { path: src.container_path().to_path_buf() });
                } else if let Some(p) = file {
                    commands.send(Command::RevealPath { path: p });
                }
            }
            Action::Edit => {
                if let Some(p) = live_file_opt(&e) {
                    commands.send(Command::EditImage { path: p });
                } else if let Some(p) = file {
                    crate::ui::editor::open_copy(p, cx);
                } else if has_stored {
                    self.ensure_source(id, true, Some(Action::Edit), cx);
                }
            }
            Action::Pin => {
                if let Some(p) = live_file_opt(&e) {
                    commands.send(Command::PinImage { path: p });
                } else if let Some(p) = file {
                    crate::ui::pin::open_copy(p, cx);
                } else if has_stored {
                    self.ensure_source(id, true, Some(Action::Pin), cx);
                }
            }
            Action::Reupload => {
                if let Some(p) = live_file_opt(&e) {
                    crate::pipeline::upload_files(vec![p], None, cx);
                } else if let Some(p) = file {
                    crate::pipeline::upload_files_as_copy(vec![p], None, cx);
                } else if has_stored {
                    self.ensure_source(id, true, Some(Action::Reupload), cx);
                }
            }
            Action::ToggleFavorite => {
                let fav = !e.favorite;
                self.with_history(cx, move |h| h.set_favorite(id, fav).map_err(Into::into));
                if let Some(x) = self.entries.iter_mut().find(|x| x.id == id) {
                    x.favorite = fav;
                }
                if self.favorites_only && !fav {
                    self.entries.retain(|x| x.id != id);
                    self.drop_missing();
                }
            }
            Action::Rename => {
                self.select(id, cx);
                self.stop_editing();
                self.renaming = true;
                self.panel_hidden = false;
                let name = e.file_path.as_deref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| e.file_name.clone());
                self.tags.update(cx, |s, cx| s.emplace(&name, cx));
                let fh = self.tags.read(cx).focus_handle(cx);
                fh.focus(window, cx);
            }
            Action::EditLinks => {
                self.select(id, cx);
                self.stop_editing();
                self.panel_hidden = false;
                let form = links::LinksForm::new(&e, cx);
                form.focus(window, cx);
                self.links = Some(form);
            }
            Action::EditTags => {
                self.select(id, cx);
                self.stop_editing();
                self.editing_tags = true;
                self.panel_hidden = false;
                let t = e.tags.clone().unwrap_or_default();
                self.tags.update(cx, |s, cx| s.emplace(&t, cx));
                let fh = self.tags.read(cx).focus_handle(cx);
                fh.focus(window, cx);
            }
            Action::Remove => {
                log::info!("history: entry {id} removed, its file stays");
                self.with_history(cx, move |h| h.delete(id).map_err(Into::into));
                crate::pipeline::remove_thumbnail(id);
                self.entries.retain(|x| x.id != id);
                self.drop_missing();
            }
            Action::DeleteFile => {
                if !self.confirm_delete {
                    self.select(id, cx);
                    self.panel_hidden = false;
                    self.confirm_delete = true;
                } else {
                    self.confirm_delete = false;
                    self.close_player(cx);
                    match e.file_path.clone() {
                        Some(p) => self.delete_files(vec![(id, p)], true, cx),
                        None => self.forget(vec![id], cx),
                    }
                }
            }
        }
        cx.notify();
    }

    /// Rename the selected entry's file in its folder. A name without an extension keeps
    /// the old one; an existing file is never replaced.
    fn save_rename(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.selected else { return };
        let Some(old) = self.entries.iter().find(|x| x.id == id).and_then(|x| x.file_path.clone()) else { return };
        let typed = self.tags.read(cx).as_str().trim().to_string();
        self.renaming = false;
        let Some(name) = new_name(&old, &captare_core::fsutil::sanitize_file_name(&typed)) else {
            cx.notify();
            return;
        };
        self.close_player(cx);
        let old2 = old.clone();
        let name2 = name.clone();
        cx.spawn(async move |this, cx| {
            let res = cx.background_spawn(async move { rename(&old2, &name2) }).await;
            if let Err(e) = &res {
                crate::trail::error("cannot rename the file", e);
                cx.update(|cx| show_failure(trf!("Cannot rename the file: {error}", error = e), cx));
            }
            let _ = this.update(cx, |hw, cx| {
                if let Ok(new) = res {
                    log::info!("history: renamed {} to {}", old.display(), new.display());
                    let p = new.clone();
                    hw.with_history(cx, move |h| h.set_file_path(id, &p).map_err(Into::into));
                    if let Some(x) = hw.entries.iter_mut().find(|x| x.id == id) {
                        x.file_name = name;
                        x.file_path = Some(new.clone());
                    }
                    // A grid card showing the file itself (no thumbnail) follows the new name.
                    if let Some(img) = hw.grid_images.get_mut(&id).filter(|p| **p == old) {
                        *img = new;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn save_tags(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.selected else { return };
        let t = self.tags.read(cx).as_str().trim().to_string();
        let tags = (!t.is_empty()).then_some(t);
        let t2 = tags.clone();
        self.with_history(cx, move |h| h.set_tags(id, t2).map_err(Into::into));
        if let Some(x) = self.entries.iter_mut().find(|x| x.id == id) {
            x.tags = tags;
        }
        self.stop_editing();
        cx.notify();
    }

    /// Change the history in the background; Home then shows the change too.
    fn with_history(&self, cx: &mut Context<Self>, f: impl FnOnce(&captare_core::history::History) -> anyhow::Result<()> + Send + 'static) {
        let hist = AppState::get(cx).history.clone();
        let change = cx.background_spawn(async move {
            match hist.lock() {
                Ok(h) => {
                    if let Err(e) = f(&h) {
                        log::error!("history: {e:#}");
                    }
                }
                Err(_) => log::error!("history: not changed, the database is unavailable"),
            }
        });
        cx.spawn(async move |_, cx| {
            change.await;
            cx.update(crate::ui::main_window::refresh_home);
        })
        .detach();
    }

    fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = ev.keystroke.key.as_str();
        let m = &ev.keystroke.modifiers;
        let ctrl = m.control || m.platform;
        let in_search = self.search.read(cx).focus_handle(cx).is_focused(window);
        let in_tags = self.tags.read(cx).focus_handle(cx).is_focused(window);
        if ctrl && k == "f" {
            let fh = self.search.read(cx).focus_handle(cx);
            fh.focus(window, cx);
            return;
        }
        if in_search && crate::ui::widgets::clear_on_escape(&self.search, ev, cx) {
            return;
        }
        if k == "escape" {
            let closed = self.close_menus();
            if self.editing_tags || self.renaming || self.links.is_some() {
                self.stop_editing();
                self.focus.focus(window, cx);
            } else if self.confirm_delete {
                self.confirm_delete = false;
            } else if !closed && !self.marked.is_empty() && !in_search {
                self.clear_selection(cx);
            } else if !closed {
                self.focus.focus(window, cx);
            }
            cx.notify();
            return;
        }
        if in_tags {
            if k == "enter" {
                if self.renaming {
                    self.save_rename(cx);
                } else {
                    self.save_tags(cx);
                }
                self.focus.focus(window, cx);
            }
            return;
        }
        if self.links.as_ref().is_some_and(|l| l.is_focused(window, cx)) {
            if k == "enter" {
                self.save_links(cx);
                self.focus.focus(window, cx);
            }
            return;
        }
        // Keys typed into the From and To dates are not commands.
        if [&self.from_date, &self.to_date].into_iter().any(|d| d.read(cx).focus_handle(cx).is_focused(window)) {
            return;
        }
        // From the search field, ↓ / Enter move into the results.
        if in_search && !matches!(k, "down" | "enter") {
            return;
        }
        if self.view == View::Stats {
            return;
        }
        if ctrl && k == "a" && !in_search {
            self.marked = self.entries.iter().map(|e| e.id).collect();
            if self.selected.is_none() {
                self.selected = self.marked.first().copied();
            }
            self.confirm_delete = false;
            self.stop_editing();
            cx.notify();
            return;
        }
        let cur = self.selected.and_then(|id| self.entries.iter().position(|e| e.id == id));
        // Grid rows hold several cards: ←/→ step, ↑/↓ jump a row.
        let per_row = if self.view == View::Grid { self.grid_columns(window) } else { 1 };
        let page = if self.view == View::List { 12 } else { per_row * 3 };
        let next = match (k, cur) {
            // Enter in the search field moves into the results, like ↓.
            ("enter", _) if in_search => Some(cur.unwrap_or(0)),
            ("down" | "up" | "left" | "right" | "home" | "pagedown" | "pageup", None) => Some(0),
            ("end", _) => Some(usize::MAX),
            ("home", _) => Some(0),
            ("down", Some(i)) => Some(i + per_row),
            ("up", Some(i)) => Some(i.saturating_sub(per_row)),
            ("right", Some(i)) if per_row > 1 => Some(i + 1),
            ("left", Some(i)) if per_row > 1 => Some(i.saturating_sub(1)),
            ("pagedown", Some(i)) => Some(i + page),
            ("pageup", Some(i)) => Some(i.saturating_sub(page)),
            _ => None,
        };
        if let Some(n) = next {
            if in_search {
                self.focus.focus(window, cx);
            }
            // Shift extends the selection from the anchor.
            let anchor = self.anchor.or(self.selected).filter(|_| m.shift);
            self.select_index(n, cx);
            if let (Some(a), Some(to)) = (anchor, self.selected) {
                self.select_range(a, to, false);
            }
            return;
        }
        if k == "delete" {
            let before = self.delete_pressed.replace(std::time::Instant::now());
            if ev.is_held || m.shift && self.confirm_delete && !answers_delete(before.map(|t| t.elapsed())) {
                return;
            }
        }
        if self.marked.len() > 1 {
            match k {
                "delete" => self.run_bulk(if m.shift { Bulk::DeleteFiles } else { Bulk::Remove }, cx),
                _ => self.run_key(ev, cx),
            }
            return;
        }
        let Some(id) = self.selected else { return };
        match k {
            "delete" => self.run(id, if m.shift { Action::DeleteFile } else { Action::Remove }, window, cx),
            "enter" if !m.shift => self.open_entry(id, window, cx),
            _ => self.run_key(ev, cx),
        }
    }

    /// The keys shown in the right-click menu, on the selected entries.
    fn run_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        if let Some(key) = crate::ui::entry_menu::Key::of(&ev.keystroke)
            && crate::ui::entry_menu::run(key, &self.marked_entries(), cx)
        {
            self.menu.close();
            cx.notify();
        }
    }

    /// Cards per row in the grid view (matches the wrapping layout).
    fn grid_columns(&self, window: &Window) -> usize {
        // The same test as the side panel's in `render_root`.
        let preview = if self.selected.is_some() && !self.panel_hidden && self.view != View::Stats { 300.0 } else { 0.0 };
        let avail = f32::from(window.viewport_size().width) - preview - 32.0;
        let gap = 12.0;
        (((avail + gap) / (self.thumb as f32 + gap)).floor() as usize).max(1)
    }
}

/// Whether a Shift+Delete pressed this long after the last one answers the question that
/// one asked. X11 doesn't tell a key that is held down from one pressed again and again,
/// except that it repeats quickly.
fn answers_delete(since_last: Option<std::time::Duration>) -> bool {
    !cfg!(target_os = "linux") || since_last.is_none_or(|d| d > std::time::Duration::from_secs(1))
}

/// The file name for what was typed to rename `old`; `None` when nothing changes. The
/// extension stays unless another file type's was typed ("Report v1.2" has none).
fn new_name(old: &std::path::Path, typed: &str) -> Option<String> {
    if typed.is_empty() || old.file_name().is_some_and(|n| n.to_string_lossy() == typed) {
        return None;
    }
    let typed_path = std::path::Path::new(typed);
    let Some(ext) = old.extension() else { return Some(typed.to_string()) };
    let keeps = typed_path.extension().is_some_and(|e| e.eq_ignore_ascii_case(ext)) || captare_upload::mime_for_path(typed_path) != "application/octet-stream";
    Some(if keeps { typed.to_string() } else { format!("{typed}.{}", ext.to_string_lossy()) })
}

/// Rename `old` in its folder; a different file that has the name already is never replaced.
fn rename(old: &std::path::Path, name: &str) -> anyhow::Result<std::path::PathBuf> {
    let new = old.with_file_name(name);
    // Where capitals don't count, `Shot.png` "exists" when `shot.png` gets that name.
    let same = || matches!((std::fs::canonicalize(old), std::fs::canonicalize(&new)), (Ok(a), Ok(b)) if a == b);
    anyhow::ensure!(!new.exists() || same(), "{}", trf!("{path} already exists", path = new.display()));
    std::fs::rename(old, &new).map_err(|e| anyhow::anyhow!("{}: {e}", old.display()))?;
    Ok(new)
}

#[cfg(debug_assertions)]
impl HistoryWindow {
    /// See [`crate::debug_hooks::HISTORY_WINDOW`]; applied once.
    fn apply_test_hook(&mut self, cx: &mut Context<Self>) {
        static DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        let Some(v) = crate::debug_hooks::value(crate::debug_hooks::HISTORY_WINDOW) else { return };
        if self.entries.is_empty() || DONE.swap(true, std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        let mut parts = v.split(':');
        match parts.next() {
            Some("grid") => self.view = View::Grid,
            Some("stats") => {
                self.view = View::Stats;
                self.load_stats(cx);
            }
            _ => self.view = View::List,
        }
        let first = parts.next();
        // "a-b": select entries a to b (a multi-selection).
        if let Some((a, b)) = first.and_then(|r| r.split_once('-')).and_then(|(a, b)| Some((a.parse::<usize>().ok()?, b.parse::<usize>().ok()?))) {
            if let (Some(x), Some(y)) = (self.entries.get(a).map(|e| e.id), self.entries.get(b).map(|e| e.id)) {
                self.select_range(x, y, false);
            }
            if parts.next() == Some("menu")
                && let Some(id) = self.selected
            {
                self.open_menu(id, gpui::point(px(420.0), px(260.0)));
            }
        } else if let Some(i) = first.and_then(|i| i.parse::<usize>().ok()) {
            self.select_index(i, cx);
            let at = gpui::point(px(420.0), px(260.0));
            match parts.next() {
                Some("menu") => {
                    if let Some(id) = self.selected {
                        self.open_menu(id, at);
                        self.menu.path = parts.next().and_then(|p| p.parse().ok()).into_iter().collect();
                    }
                }
                Some("host") => self.dropdown = Some((Dropdown::Host, gpui::point(px(560.0), px(80.0)))),
                Some("sort") => self.dropdown = Some((Dropdown::Sort, gpui::point(px(700.0), px(80.0)))),
                Some("tags") => {
                    self.editing_tags = true;
                    let t = self.selected_entry().and_then(|e| e.tags.clone()).unwrap_or_default();
                    self.tags.update(cx, |s, cx| s.emplace(&t, cx));
                }
                Some("delete") => self.confirm_delete = true,
                _ => {}
            }
        }
        cx.notify();
    }
}

impl Render for HistoryWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.save_prefs(cx);
        let root = self.render_root(window, cx);
        crate::ui::csd::frame(root, window, cx)
    }
}

impl HistoryWindow {
    fn render_root(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + gpui::Styled + use<> {
        let t = Theme::get(cx).clone();
        let width = f32::from(window.viewport_size().width);
        let narrow = width < 900.0;
        let toolbar = self.toolbar(&t, narrow, cx);
        let selected = self.selected_entry().cloned();
        let bulk = self.marked.len() > 1;
        let show_preview = selected.is_some() && self.view != View::Stats && !self.panel_hidden;
        let list_width = if show_preview { width - 300.0 } else { width };
        let body = match self.view {
            View::List => self.list(&t, list_width, cx),
            View::Grid => self.grid(&t, cx),
            View::Stats => self.stats_view(&t, cx),
        };
        if bulk || !show_preview {
            self.player = None;
        }
        let preview = selected.filter(|_| show_preview).map(|e| if bulk { self.bulk_panel(&t, cx) } else { self.preview(&e, &t, window, cx) });
        let items = self.menu.open.and_then(|id| self.context_menu(id, cx));
        if items.is_none() {
            self.menu.close();
        }
        let ent = cx.entity();
        let menu = items.map(|items| menu::render(&items, &self.menu, 0.0, window, &ent, |hw: &mut Self| &mut hw.menu, &t)).unwrap_or_default();
        let dropdown = self.dropdown.map(|(d, at)| self.dropdown_el(d, at, &t, window, cx));
        div()
            .image_cache(self.images.clone())
            .id("history-window")
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(t.bg)
            .text_color(t.text)
            .theme_font(&t)
            .text_size(px(t.font_size))
            .on_key_down(cx.listener(|hw, ev: &KeyDownEvent, w, cx| hw.on_key(ev, w, cx)))
            // ↓ in the search field moves into the results. The field takes ↓ as its own
            // (a line down), before any key handler here sees it, so catch it first.
            .capture_action(cx.listener(|hw, _: &gpui_ce_elements::editable_text::actions::NavDown, w, cx| {
                if hw.search.read(cx).focus_handle(cx).is_focused(w) {
                    cx.stop_propagation();
                    let down = KeyDownEvent { keystroke: gpui::Keystroke::parse("down").expect("a key"), is_held: false, prefer_character_input: false };
                    hw.on_key(&down, w, cx);
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|hw, _, _, cx| {
                    if hw.close_menus() {
                        cx.notify();
                    }
                }),
            )
            .child(toolbar)
            .children(self.notice.clone().map(|n| {
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_4()
                    .py_1()
                    .bg(with_alpha(t.danger, 0.12))
                    .border_b_1()
                    .border_color(with_alpha(t.danger, 0.5))
                    .child(div().flex_1().min_w_0().text_sm().child(soft_wrap(&n)))
                    .child(icon_button("close", tr("Dismiss"), &t).size(px(22.0)).on_click(cx.listener(|hw, _, _, cx| {
                        hw.notice = None;
                        cx.notify();
                    })))
            }))
            .child(div().flex().flex_1().min_h_0().child(div().flex_1().min_w_0().h_full().child(body)).children(preview))
            .children(dropdown)
            // Drawn last, above everything else.
            .children(menu)
    }
}

pub(crate) fn live_file_opt(e: &HistoryEntry) -> Option<PathBuf> {
    e.file_path.clone().filter(|p| p.exists())
}

pub(crate) fn kind_icon(k: EntryKind) -> &'static str {
    match k {
        EntryKind::Image => "image",
        EntryKind::Video => "video",
        EntryKind::Text => "text",
        EntryKind::Url => "link",
        EntryKind::File => "file",
    }
}

/// A tab in text that is shown, not edited: the fonts have no picture for one.
pub(crate) const TAB: &str = "    ";

/// The thumbnail of saved text or of a link: the beginning of what it says. None for other
/// entries, and where there is no room to read it.
pub(crate) fn text_thumb(e: &HistoryEntry, height: f32, t: &Theme) -> Option<gpui::AnyElement> {
    if height < 56.0 {
        return None;
    }
    let (font, line) = if height < 110.0 { (9.0, 12.0) } else { (11.0, 15.0) };
    let page = div().size_full().overflow_hidden().text_size(px(font)).line_height(px(line)).text_color(t.text_muted);
    match e.kind {
        EntryKind::Text => {
            // No more than fits: long text costs time to lay out at every draw.
            let start: String = e.text.as_deref()?.trim_start().chars().take(600).collect::<String>().replace('\t', TAB);
            let lines = ((height - 12.0) / line).max(1.0) as usize;
            let lines: Vec<&str> = start.lines().take(lines).collect();
            Some(page.px_2().py(px(6.0)).text_left().children(lines.into_iter().map(|l| div().min_h(px(line)).child(soft_wrap(l)))).into_any_element())
        }
        EntryKind::Url => {
            let url: String = e.best_url()?.chars().take(120).collect();
            let shown = url.trim_start_matches("https://").trim_start_matches("http://").to_string();
            Some(
                page.flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_1()
                    .px_2()
                    .child(icon("link", t.text_muted, if height < 110.0 { 18.0 } else { 26.0 }))
                    .child(div().max_w_full().max_h(px(line * 2.0)).overflow_hidden().text_center().child(soft_wrap(&shown)))
                    .into_any_element(),
            )
        }
        _ => None,
    }
}

pub(crate) fn kind_label(k: EntryKind) -> &'static str {
    match k {
        EntryKind::Image => tr("Image"),
        EntryKind::Video => tr("Video"),
        EntryKind::Text => tr("Text"),
        EntryKind::Url => tr("URL"),
        EntryKind::File => tr("File"),
    }
}

/// The image a grid card shows (see [`crate::headless::entry_picture`]).
fn grid_image(e: &HistoryEntry, keep_thumbnails: bool) -> Option<PathBuf> {
    crate::headless::entry_picture(e.id, e.kind, e.file_path.as_deref(), keep_thumbnails)
}

/// What is on disk for the entry being previewed: looked up when another entry (or file)
/// is shown and when the history reloads, not on every frame the preview is drawn.
#[derive(Default)]
pub(crate) struct OnDisk(Option<(i64, Option<PathBuf>, OnDiskFacts)>);

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct OnDiskFacts {
    /// The entry's file, when it is there.
    pub file: Option<PathBuf>,
    /// Its saved thumbnail, when there is one.
    pub thumb: Option<PathBuf>,
    /// The file is small enough to decode for a preview.
    pub small: bool,
}

impl OnDisk {
    pub(crate) fn get(&mut self, e: &HistoryEntry) -> &OnDiskFacts {
        if !matches!(&self.0, Some((id, path, _)) if *id == e.id && *path == e.file_path) {
            let file = e.file_path.clone().filter(|p| p.exists());
            let small = file.as_ref().is_some_and(|p| crate::headless::small_file(p));
            let thumb = Some(crate::pipeline::thumbnail_path(e.id)).filter(|t| t.exists());
            self.0 = Some((e.id, e.file_path.clone(), OnDiskFacts { file, thumb, small }));
        }
        &self.0.as_ref().expect("just set").2
    }

    /// Look again next time (the history changed).
    pub(crate) fn forget(&mut self) {
        self.0 = None;
    }
}

impl HistoryWindow {
    /// The current view options in their remembered form.
    fn prefs(&self) -> captare_core::config::HistoryViewPrefs {
        captare_core::config::HistoryViewPrefs {
            view: match self.view {
                View::List => "list",
                View::Grid => "grid",
                // The statistics view is opened on purpose; don't make it the default.
                View::Stats => self.saved_prefs.view.as_str(),
            }
            .to_string(),
            sort: match self.sort {
                HistorySort::Newest => "newest",
                HistorySort::Oldest => "oldest",
                HistorySort::Name => "name",
                HistorySort::Size => "size",
            }
            .into(),
            kind: self.kind.map(|k| k.as_str().to_string()).unwrap_or_default(),
            host: self.host.clone(),
            range: match self.range {
                Range::Any => "any".into(),
                Range::Today => "today".into(),
                Range::Week => "week".into(),
                Range::Month => "month".into(),
                Range::Year => "year".into(),
                Range::Custom => format!("custom:{}..{}", self.custom_dates.0, self.custom_dates.1),
            },
            favorites_only: self.favorites_only,
            thumb: self.thumb,
            hidden_columns: self.hidden_columns.clone(),
            program: self.program.clone(),
            hide_missing: self.hide_missing,
            search: self.kept_search.clone(),
        }
    }

    /// Restore this window's remembered options (unknown values keep the defaults).
    fn load_prefs(&mut self, stats: bool, cx: &App) {
        let h = &AppState::config(cx).history;
        let p = h.window.clone();
        if !stats {
            match p.view.as_str() {
                "list" => self.view = View::List,
                "grid" => self.view = View::Grid,
                _ => {}
            }
        }
        self.sort = match p.sort.as_str() {
            "oldest" => HistorySort::Oldest,
            "name" => HistorySort::Name,
            "size" => HistorySort::Size,
            _ => HistorySort::Newest,
        };
        self.kind = (!p.kind.is_empty()).then(|| EntryKind::parse(&p.kind));
        self.host = p.host.clone();
        self.range = match p.range.as_str() {
            "today" => Range::Today,
            "week" => Range::Week,
            "month" => Range::Month,
            "year" => Range::Year,
            r if r.starts_with("custom:") => {
                let (from, to) = r["custom:".len()..].split_once("..").unwrap_or_default();
                self.custom_dates = (from.to_string(), to.to_string());
                Range::Custom
            }
            _ => Range::Any,
        };
        self.favorites_only = p.favorites_only;
        self.hidden_columns = p.hidden_columns.clone();
        self.program = p.program.clone();
        self.hide_missing = p.hide_missing;
        if h.remember_search {
            self.kept_search = p.search.clone();
        }
        if p.thumb > 0 {
            self.thumb = p.thumb;
        }
        self.saved_prefs = p;
    }

    /// Write the view options to the config when they changed.
    fn save_prefs(&mut self, cx: &mut App) {
        let now = self.prefs();
        if now == self.saved_prefs {
            return;
        }
        let p = now.clone();
        AppState::update_config(cx, move |c| c.history.window = p);
        self.saved_prefs = now;
    }
}

fn h_stats(hist: &std::sync::Mutex<captare_core::history::History>) -> Result<HistoryStats, String> {
    match hist.lock() {
        Ok(h) => h.stats().map_err(|e| format!("{e:#}")),
        Err(_) => Err(tr("The history database is unavailable.").to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_previewed_file_is_looked_up_once_per_entry() {
        let d = tempfile::tempdir().unwrap();
        let shot = d.path().join("shot.png");
        std::fs::write(&shot, b"png").unwrap();
        let mut e = HistoryEntry::new(EntryKind::Image, "shot.png");
        e.id = -42;
        e.file_path = Some(shot.clone());
        let mut on_disk = OnDisk::default();
        assert_eq!(on_disk.get(&e), &OnDiskFacts { file: Some(shot.clone()), thumb: None, small: true });
        // Drawn again: not looked up again.
        std::fs::remove_file(&shot).unwrap();
        assert!(on_disk.get(&e).file.is_some());
        // Another file (a rename) or a reload looks again.
        let mut renamed = e.clone();
        renamed.file_path = Some(d.path().join("renamed.png"));
        assert_eq!(on_disk.get(&renamed).file, None);
        assert!(on_disk.get(&e).file.is_none());
        on_disk.forget();
        assert_eq!(on_disk.get(&e), &OnDiskFacts::default());
    }

    #[test]
    fn ranges_start_in_the_past() {
        let now = Local::now();
        assert!(Range::Any.since().is_none());
        for r in [Range::Today, Range::Week, Range::Month, Range::Year] {
            assert!(r.since().unwrap() <= now, "{r:?}");
        }
    }

    #[test]
    fn a_held_key_does_not_answer_its_own_question() {
        use std::time::Duration;
        assert_eq!(answers_delete(Some(Duration::from_millis(500))), !cfg!(target_os = "linux"));
        assert!(answers_delete(Some(Duration::from_secs(2))) && answers_delete(None));
    }

    #[test]
    fn renaming_keeps_the_file_type() {
        let name = |old: &str, typed: &str| new_name(std::path::Path::new(old), typed);
        assert_eq!(name("a.png", "b").as_deref(), Some("b.png"));
        assert_eq!(name("a.png", "Report v1.2").as_deref(), Some("Report v1.2.png"));
        assert_eq!(name("a.png", "b.jpg").as_deref(), Some("b.jpg"));
        assert_eq!(name("a.xyz", "b.XYZ").as_deref(), Some("b.XYZ"));
        assert_eq!(name("a", "b.c").as_deref(), Some("b.c"));
        assert_eq!(name("a.png", "a.png"), None);
        assert_eq!(name("a.png", ""), None);
    }

    #[test]
    fn renaming_changes_capitals_but_replaces_nothing() {
        let t = tempfile::tempdir().unwrap();
        let (shot, other) = (t.path().join("shot.png"), t.path().join("other.png"));
        std::fs::write(&shot, b"shot").unwrap();
        std::fs::write(&other, b"other").unwrap();
        let shot = rename(&shot, "Shot.png").unwrap();
        assert!(std::fs::read_dir(t.path()).unwrap().any(|e| e.unwrap().file_name() == "Shot.png"));
        assert!(rename(&shot, "other.png").unwrap_err().to_string().contains("already exists"));
        assert_eq!(std::fs::read(&other).unwrap(), b"other");
    }

    #[test]
    fn custom_range_covers_whole_days() {
        assert_eq!(parse_date("2026/11/05"), chrono::NaiveDate::from_ymd_opt(2026, 11, 5));
        assert!(parse_date("11/05/2026").is_none());
        let (from, to) = custom_bounds("2026-11-01", "2026-11-30");
        assert_eq!(from.unwrap().date_naive(), chrono::NaiveDate::from_ymd_opt(2026, 11, 1).unwrap());
        assert_eq!(to.unwrap().date_naive(), chrono::NaiveDate::from_ymd_opt(2026, 12, 1).unwrap());
        assert_eq!(custom_bounds("", "x"), (None, None));
    }
}
