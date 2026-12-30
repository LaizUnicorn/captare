//! The history page: the entries in the chosen view (icons of four sizes, list, details,
//! tiles, content), their cards and rows, and the full-size preview (lightbox).

use super::*;
use captare_core::config::{HomeClick, HomeNames, HomeView};
use crate::ui::drag_out::Dragged;

/// Smallest history card width in the Large Icons view; cards grow to fill the row.
const CARD_MIN_W: f32 = 188.0;
const CARD_GAP: f32 = 16.0;
/// Horizontal padding of the page (`p_6` on both sides) plus room for the scrollbar.
const HISTORY_PAGE_PAD: f32 = 48.0 + 12.0;
/// Height of a card's name line below the thumbnail (`gap_1` + `text_sm` line).
const CARD_LABEL_H: f32 = 4.0 + 20.0;
/// The same in the Small Icons view (`gap_1` + a 16 px `text_xs` line).
const SMALL_LABEL_H: f32 = 4.0 + 16.0;

/// A file that is only on a destination, being loaded for the preview.
pub(super) enum Linked {
    Loading,
    Ready(std::path::PathBuf),
    Failed(String),
}

/// State of an entry backed by an archive or backup inside the Home lightbox.
pub(super) enum StoredPreview {
    Loading,
    Ready(std::path::PathBuf, crate::history_sources::StoredSource),
    Remote(crate::history_sources::StoredSource),
    Locked(crate::history_sources::StoredSource, captare_tools::archive::Locked),
    Missing,
    Failed(String, crate::history_sources::StoredSource),
}

/// The largest file loaded from a link.
const MAX_LINKED: u64 = 2 << 30;

/// Download `url` into the private folder that is emptied at every start.
fn fetch_link(id: i64, url: &str, name: &str, settings: &captare_core::config::UploadSettings) -> anyhow::Result<std::path::PathBuf> {
    use captare_upload::http::{Http, Monitor, Request};
    let dir = crate::archiving::scratch_dir().join("links").join(id.to_string());
    captare_core::fsutil::ensure_private_dir(&dir)?;
    let path = dir.join(captare_core::fsutil::sanitize_file_name(name));
    if path.is_file() {
        return Ok(path);
    }
    let mon = Monitor { progress: &|_, _| {}, cancel: &Default::default() };
    Http::new(settings)?.download(Request::get(url), &mon, &path, MAX_LINKED)?;
    if is_web_page(&path)? {
        let _ = std::fs::remove_file(&path);
        anyhow::bail!(tr("the link leads to a web page, not to the file itself"));
    }
    Ok(path)
}

fn is_web_page(path: &std::path::Path) -> std::io::Result<bool> {
    use std::io::Read as _;
    let mut start = Vec::new();
    std::fs::File::open(path)?.take(512).read_to_end(&mut start)?;
    let start = String::from_utf8_lossy(&start).trim_start_matches('\u{feff}').trim_start().to_ascii_lowercase();
    Ok(start.starts_with("<!doctype html") || start.starts_with("<html") || start.starts_with("<head"))
}

/// Columns and item width that fill `avail` logical pixels with items at least `min_w`
/// wide, `gap` apart.
fn grid_columns(avail: f32, min_w: f32, gap: f32) -> (usize, f32) {
    let avail = avail.max(min_w);
    let cols = (((avail + gap) / (min_w + gap)).floor() as usize).max(1);
    (cols, (avail - gap * (cols - 1) as f32) / cols as f32)
}

/// How a Home view lays its entries out in rows of the virtualized list.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Layout {
    cols: usize,
    /// Width of one entry.
    item_w: f32,
    /// Space between the entries of a row, and below each row.
    gap_x: f32,
    gap_y: f32,
    /// Height of a row, `gap_y` included.
    row_h: f32,
    /// Height of an entry's thumbnail.
    thumb_h: f32,
}

impl Layout {
    /// Height of an entry (the row without the space below it).
    fn item_h(&self) -> f32 {
        self.row_h - self.gap_y
    }
}

/// Smallest card width and gap of the icon views, as File Explorer's steps.
fn icon_size(view: HomeView) -> Option<(f32, f32)> {
    Some(match view {
        HomeView::ExtraLargeIcons => (300.0, CARD_GAP),
        HomeView::LargeIcons => (CARD_MIN_W, CARD_GAP),
        HomeView::MediumIcons => (130.0, 12.0),
        HomeView::SmallIcons => (84.0, 8.0),
        _ => return None,
    })
}

/// The layout of `view` across `avail` logical pixels.
fn layout(view: HomeView, avail: f32) -> Layout {
    if let Some((min_w, gap)) = icon_size(view) {
        // Thumbnails keep a 3:2 shape; the name line sits below.
        let (cols, item_w) = grid_columns(avail, min_w, gap);
        let thumb_h = (item_w * 0.66).round();
        let label = if view == HomeView::SmallIcons { SMALL_LABEL_H } else { CARD_LABEL_H };
        return Layout { cols, item_w, gap_x: gap, gap_y: gap, row_h: thumb_h + label + gap, thumb_h };
    }
    match view {
        // Small icon and name, in as many columns as fit.
        HomeView::List => {
            let (cols, item_w) = grid_columns(avail, 240.0, 16.0);
            Layout { cols, item_w, gap_x: 16.0, gap_y: 0.0, row_h: 28.0, thumb_h: 20.0 }
        }
        // One entry per row, in columns.
        HomeView::Details => Layout { cols: 1, item_w: avail.max(0.0), gap_x: 0.0, gap_y: 0.0, row_h: 32.0, thumb_h: 24.0 },
        // A medium thumbnail with the name, type and size beside it.
        HomeView::Tiles => {
            let (cols, item_w) = grid_columns(avail, 280.0, 12.0);
            Layout { cols, item_w, gap_x: 12.0, gap_y: 12.0, row_h: 72.0 + 16.0 + 12.0, thumb_h: 72.0 }
        }
        // One entry per row: the thumbnail, then everything known about it.
        _ => Layout { cols: 1, item_w: avail.max(0.0), gap_x: 0.0, gap_y: 4.0, row_h: 80.0 + 16.0 + 4.0, thumb_h: 80.0 },
    }
}

/// The optional columns of the Details view that fit in `avail` pixels (Name always does).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DetailsColumns {
    date: bool,
    kind: bool,
    size: bool,
    dims: bool,
    location: bool,
}

const DATE_W: f32 = 124.0;
const TYPE_W: f32 = 64.0;
const SIZE_W: f32 = 72.0;
const DIMS_W: f32 = 100.0;
const LOCATION_W: f32 = 160.0;

fn details_columns(avail: f32) -> DetailsColumns {
    DetailsColumns { date: avail >= 420.0, kind: avail >= 520.0, size: avail >= 600.0, dims: avail >= 720.0, location: avail >= 880.0 }
}

/// The label of each view in the View menu.
fn view_label(v: HomeView) -> &'static str {
    match v {
        HomeView::ExtraLargeIcons => tr("Extra Large Icons"),
        HomeView::LargeIcons => tr("Large Icons"),
        HomeView::MediumIcons => tr("Medium Icons"),
        HomeView::SmallIcons => tr("Small Icons"),
        HomeView::List => tr("List"),
        HomeView::Details => tr("Details"),
        HomeView::Tiles => tr("Tiles"),
        HomeView::Content => tr("Content"),
    }
}

fn view_icon(v: HomeView) -> &'static str {
    match v {
        HomeView::ExtraLargeIcons => "view-extra-large",
        HomeView::LargeIcons => "view-large",
        HomeView::MediumIcons => "view-medium",
        HomeView::SmallIcons => "view-small",
        HomeView::List => "view-list",
        HomeView::Details => "view-details",
        HomeView::Tiles => "view-tiles",
        HomeView::Content => "view-content",
    }
}

/// Ctrl+Shift+1 to 8 pick a view, as in File Explorer. The platform layers name number-row
/// keys by their digit with Shift kept, on every layout (third_party/README.md).
fn view_for_key(ctrl: bool, shift: bool, alt: bool, key: &str) -> Option<HomeView> {
    if !ctrl || !shift || alt {
        return None;
    }
    let n = ["1", "2", "3", "4", "5", "6", "7", "8"].iter().position(|d| *d == key)?;
    HomeView::ALL.get(n).copied()
}

/// The view a key press picks on the Home page, if it is one of the view shortcuts.
pub(super) fn home_view_key(k: &gpui::Keystroke) -> Option<HomeView> {
    let m = &k.modifiers;
    view_for_key(m.control || m.platform, m.shift, m.alt, k.key.as_str())
}

/// Show Home in `view` (and remember it).
pub(super) fn set_home_view(view: HomeView, cx: &mut App) {
    if AppState::config(cx).history.home_view != view {
        AppState::update_config(cx, |c| c.history.home_view = view);
    }
    cx.refresh_windows();
}

/// The date of an entry as the Details and Content views show it.
fn entry_date(e: &HistoryEntry) -> String {
    e.created.format("%Y-%m-%d %H:%M").to_string()
}

fn entry_dims(e: &HistoryEntry) -> Option<String> {
    e.width.zip(e.height).map(|(w, h)| format!("{w} × {h}"))
}

/// The file type ("PNG"), else the kind of entry.
fn entry_type(e: &HistoryEntry) -> String {
    let ext = match e.kind {
        EntryKind::Image | EntryKind::Video | EntryKind::File => std::path::Path::new(&e.file_name).extension().and_then(|x| x.to_str()).filter(|x| !x.is_empty() && x.len() <= 8),
        // Named after their contents until they are files.
        EntryKind::Text | EntryKind::Url => e.file_path.as_ref().and_then(|p| p.extension()).and_then(|x| x.to_str()),
    };
    ext.map(str::to_uppercase).unwrap_or_else(|| crate::ui::history_window::kind_label(e.kind).to_string())
}

/// Text for the preview: a very long one is cut (the file has all of it).
fn shown_text(text: &str) -> String {
    const MOST: usize = 20_000;
    let shown = match text.char_indices().nth(MOST) {
        Some((i, _)) => format!("{}…", &text[..i]),
        None => text.to_string(),
    };
    shown.replace('\t', crate::ui::history_window::TAB)
}

/// Where it is: the destination it went to, else the folder of its file.
fn entry_location(e: &HistoryEntry) -> String {
    e.host.clone().filter(|h| !h.is_empty()).or_else(|| e.file_path.as_ref().and_then(|p| p.parent()).map(|p| p.display().to_string())).unwrap_or_default()
}

/// A click on an entry, in every view: Ctrl or Shift marks it, else it opens the preview.
fn click_entry(mw: &mut MainWindow, id: i64, i: usize, ev: &gpui::ClickEvent, window: &mut Window, cx: &mut Context<MainWindow>) {
    let m = ev.modifiers();
    if m.control || m.platform || m.shift {
        mw.mark(id, m.shift, window, cx);
    } else {
        mw.marked.clear();
        if !click_action(mw, id, cx) {
            mw.open_preview(i, window, cx);
        }
    }
}

/// What a click does instead of opening the preview; false: that's what it does.
fn click_action(mw: &mut MainWindow, id: i64, cx: &mut Context<MainWindow>) -> bool {
    use crate::ui::entry_menu::{Key, run};
    let click = AppState::config(cx).history.home_click;
    if click == HomeClick::Preview {
        return false;
    }
    let entries = mw.entries_of(&[id].into(), cx);
    match click {
        HomeClick::Preview => false,
        HomeClick::OpenFile => run(Key::Open, &entries, cx),
        HomeClick::OpenFolder => run(Key::OpenFolder, &entries, cx),
        HomeClick::Edit => run(Key::Edit, &entries, cx),
        HomeClick::OpenLink => match entries.first().and_then(|e| e.best_url()) {
            Some(url) => {
                let url = url.to_string();
                AppState::get(cx).commands.send(Command::OpenUrl { url });
                true
            }
            None => false,
        },
    }
}

/// The picture a card shows, as in the History window (see [`crate::headless::entry_picture`]).
fn card_picture(id: i64, kind: EntryKind, file: Option<std::path::PathBuf>, keep_thumbnails: bool) -> Option<std::path::PathBuf> {
    crate::headless::entry_picture(id, kind, file.as_deref(), keep_thumbnails)
}

/// What is wrong with an entry's file, for the exclamation mark beside its name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FileState {
    /// The file isn't where it was saved: deleted, moved or renamed.
    Missing,
    /// The file is there but empty (a save cut short).
    Damaged,
    /// A capture kept no file: saving failed, or it was only copied or shown.
    NotSaved,
    /// Its size or date differ from when Captare saved it (by its recorded hash): edited in
    /// another program, replaced or damaged.
    Changed,
    /// Same size and date, but its contents no longer match the recorded hash: damaged.
    Corrupt,
}

impl FileState {
    /// What is wrong with the file of an entry of `kind` saved at `file` (`linked`: it has
    /// a link, so no file is needed), with the hash recorded when it was saved (`record`).
    /// Looks at the file's size and date only, never reads it (the full checks do, now and
    /// then): not on the UI thread.
    pub(crate) fn of(kind: EntryKind, file: Option<&std::path::Path>, linked: bool, record: Option<&captare_core::integrity::Record>) -> Option<FileState> {
        use captare_core::integrity::Verdict;
        match file {
            Some(p) => match std::fs::metadata(p) {
                Ok(m) if m.is_file() && m.len() == 0 => Some(FileState::Damaged),
                Ok(m) => match record.map(|r| r.verdict(&m)) {
                    Some(Verdict::Changed) => Some(FileState::Changed),
                    Some(Verdict::Corrupt) => Some(FileState::Corrupt),
                    Some(Verdict::Good) | None => None,
                },
                Err(_) => Some(FileState::Missing),
            },
            // Text, links and uploads that kept only their link need no file.
            None if linked => None,
            None => matches!(kind, EntryKind::Image | EntryKind::Video).then_some(FileState::NotSaved),
        }
    }

    pub(crate) fn tip(self) -> &'static str {
        match self {
            FileState::Missing => tr("The file is missing: it was deleted, moved or renamed"),
            FileState::Damaged => tr("The file is empty or damaged"),
            FileState::NotSaved => tr("Not saved to a file: saving failed, or the capture was only copied"),
            FileState::Changed => tr("The file changed since Captare saved it: edited in another program, replaced or damaged"),
            FileState::Corrupt => tr("The file is damaged: its contents no longer match the hash taken when it was saved"),
        }
    }
}

/// The favorite star on a dark disc, so it stays visible on any thumbnail.
fn star_disc(inset: f32, size: f32, icon_size: f32, t: &Theme) -> gpui::Div {
    div()
        .absolute()
        .top(px(inset))
        .left(px(inset))
        .size(px(size))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(with_alpha(gpui::rgb(0x000000), 0.55))
        .child(icon("star", t.warning, icon_size))
}

/// The exclamation mark `alert` at the bottom left of a thumbnail, on a dark disc like the
/// star's (the file type's badge is at the bottom right).
pub(crate) fn alert_disc(alert: impl IntoElement, inset: f32, size: f32) -> gpui::Div {
    div()
        .absolute()
        .bottom(px(inset))
        .left(px(inset))
        .size(px(size))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(with_alpha(gpui::rgb(0x000000), 0.55))
        .child(alert)
}

/// The exclamation mark on the bottom left corner of a list row's small picture or type
/// icon, `out` pixels outside it, on the window's own colour so it stays readable there.
pub(crate) fn alert_corner(alert: impl IntoElement, out: f32, size: f32, t: &Theme) -> gpui::Div {
    alert_disc(alert, -out, size).bg(t.bg)
}

/// The mark of an entry whose file is only in an archive or backup, with which one as its
/// tooltip. It goes where the exclamation mark would be.
pub(crate) fn stored_icon(id: String, mark: &crate::history_sources::StoredMark, size: f32, t: &Theme) -> gpui::Stateful<gpui::Div> {
    div().id(ElementId::Name(id.into())).flex_none().flex().items_center().child(icon(mark.icon(), t.accent, size)).tooltip(text_tooltip(mark.tip()))
}

/// The word typed to clear the history, in the interface's language: the dialog shows it,
/// checks it and Settings names it, all from here.
pub(crate) fn clear_history_word() -> &'static str {
    // TRANSLATORS: one short word, typed to confirm clearing the whole history (as "delete" is in English). Keep it easy to type.
    tr("delete")
}

/// Ask whether to clear the whole history (the word to type unless Settings asks for a plain
/// yes or no), then clear it: entries and thumbnails only, files stay.
pub(super) fn clear_history(type_to_clear: bool, cx: &mut Context<MainWindow>) {
    let hist = AppState::get(cx).history.clone();
    cx.spawn(async move |mw, cx| {
        let h2 = hist.clone();
        let n = cx
            .background_spawn(async move { h2.lock().ok().and_then(|h| h.count().inspect_err(|e| log::error!("cannot count the history: {e:#}")).ok()).unwrap_or(0) })
            .await;
        if n == 0 {
            log::info!("clear history: nothing to clear");
            return;
        }
        let answer = crate::ui::confirm::ask(
            crate::ui::confirm::Confirm {
                title: tr("Clear History").into(),
                heading: tr("Clear the entire history?").into(),
                warning: vec![
                    trn!("This removes {n} entry from the history list, along with its thumbnail and links.", "This removes all {n} entries from the history list, along with their thumbnails and links.", n),
                    tr("This cannot be undone.").into(),
                ],
                message: tr("Files on disk and uploaded files are not deleted.").into(),
                details: Vec::new(),
                changes: Vec::new(),
                confirm: tr("Clear History").into(),
                cancel: tr("Cancel").into(),
                danger: true,
                checkbox: None,
                // Unless Settings asks for a plain yes or no: the word must be typed.
                type_to_confirm: type_to_clear.then(|| clear_history_word().to_string()),
            },
            cx,
        )
        .await;
        if !answer.confirmed {
            return;
        }
        // Entries and thumbnails only: files on disk stay.
        let r = cx
            .background_spawn(async move {
                hist.lock().map_err(|_| anyhow::anyhow!("the history database is unavailable"))?.clear()?;
                crate::pipeline::remove_all_thumbnails();
                anyhow::Ok(())
            })
            .await;
        // Not inside `mw.update`: a failure is said also when the window was closed meanwhile.
        cx.update(|cx| match r {
            Ok(()) => log::info!("history cleared ({n} entries)"),
            Err(e) => {
                crate::trail::error("cannot clear the history", &e);
                page_failure(Page::History, trf!("Cannot clear the history: {error}", error = format!("{e:#}")), cx);
            }
        });
        let _ = mw.update(cx, |mw, cx| {
            mw.close_preview();
            mw.history = Default::default();
            mw.stored.clear();
            mw.linked.clear();
            mw.stored_passwords.clear();
            mw.stored_key_files.clear();
            mw.thumbs_checked.clear();
            mw.hover_anim = None;
            crate::history_sources::invalidate();
            crate::ui::archive_window::refresh(cx);
            refresh_history(cx);
        });
    })
    .detach();
}

impl MainWindow {
    /// Minimal history card: thumbnail (click to preview) and file name. Every action is
    /// in the right-click menu (also reachable from the "⋯" button shown on hover).
    /// `small`: the Small Icons view (smaller icon, star, button and name).
    /// Start or stop playing an animated image thumbnail on hover.
    pub(super) fn set_hover_anim(&mut self, id: i64, path: Option<std::path::PathBuf>, hovered: bool, cx: &mut Context<Self>) {
        if !hovered {
            if self.hover_anim.as_ref().is_some_and(|(cur, _, _)| *cur == id) {
                self.hover_anim = None;
                cx.notify();
            }
            return;
        }
        let Some(p) = path.filter(|p| crate::ui::player::maybe_animated(p) && p.exists()) else { return };
        if self.hover_anim.as_ref().is_some_and(|(cur, _, _)| *cur == id) {
            return;
        }
        let ent = crate::ui::player::Player::open(p, false, cx);
        let sub = cx.observe(&ent, |_, _, cx| cx.notify());
        self.hover_anim = Some((id, ent, sub));
        cx.notify();
    }

    /// Current animation frame for `id` while hovered (if animated and decoded).
    pub(super) fn hover_frame(&self, id: i64, cx: &App) -> Option<std::sync::Arc<gpui::RenderImage>> {
        self.hover_anim.as_ref().filter(|(cur, _, _)| *cur == id).and_then(|(_, p, _)| p.read(cx).picture())
    }

    pub(super) fn history_card(&self, e: &HistoryEntry, i: usize, thumb_h: f32, small: bool, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let id = e.id;
        let thumb = self.thumbs.get(&id).cloned();
        let has_thumb = thumb.is_some();
        let anim_frame = self.hover_frame(id, cx);
        let anim_path = e.file_path.clone().filter(|p| crate::ui::player::maybe_animated(p));
        let is_video = crate::ui::player::is_video_entry(e.kind, &e.file_name);
        let kind_icon = crate::ui::history_window::kind_icon(e.kind);
        let menu_open = self.menu.open == Some(MenuKey::History(id));
        let marked = self.marked.contains(&id);
        let group: SharedString = format!("hcard-{id}").into();
        let accent = t.accent;
        let names = AppState::config(cx).history.home_names;
        self.draggable(div().id(ElementId::Name(format!("hist-{id}").into())), id, cx)
            .group(group.clone())
            .min_w_0()
            .flex()
            .map(|d| if names == HomeNames::Above { d.flex_col_reverse() } else { d.flex_col() })
            .gap_1()
            .when_some(anim_path, |d, p| {
                d.on_hover(cx.listener(move |mw, hovered: &bool, _, cx| {
                    mw.set_hover_anim(id, (*hovered).then(|| p.clone()), *hovered, cx);
                }))
            })
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |mw, ev: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    mw.open_history_menu(id, ev.position, window, cx);
                }),
            )
            .child(
                div()
                    .id(ElementId::Name(format!("hist-thumb-{id}").into()))
                    .relative()
                    .h(px(thumb_h))
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(t.radius + 2.0))
                    .overflow_hidden()
                    .bg(t.bg_alt)
                    .border_1()
                    .border_color(if menu_open || marked { accent } else { with_alpha(t.border, 0.6) })
                    .when(marked, |d| d.border_2())
                    // Highlight while the pointer is anywhere on the card, the "⋯" button included.
                    .group_hover(group.clone(), move |s| s.border_color(accent))
                    .cursor_pointer()
                    .on_click(cx.listener(move |mw, ev: &gpui::ClickEvent, window, cx| click_entry(mw, id, i, ev, window, cx)))
                    .child(match (anim_frame, thumb) {
                        (Some(frame), _) => img(frame).max_w_full().max_h_full().into_any_element(),
                        (None, Some(thumb)) => img(thumb).max_w_full().max_h_full().into_any_element(),
                        (None, None) => crate::ui::history_window::text_thumb(e, thumb_h, t).unwrap_or_else(|| icon(kind_icon, t.text_muted, if small { 22.0 } else { 32.0 }).into_any_element()),
                    })
                    .when(has_thumb && is_video, |d| d.child(crate::ui::player::video_watermark(if small { 12.0 } else { 22.0 })))
                    .children(type_badge(&e.file_name, small, cx))
                    .when(e.favorite, |d| d.child(if small { star_disc(3.0, 16.0, 10.0, t) } else { star_disc(5.0, 22.0, 14.0, t) }))
                    .children(self.file_alert(id, if small { 12.0 } else { 16.0 }, t).map(|a| if small { alert_disc(a, 3.0, 16.0) } else { alert_disc(a, 5.0, 22.0) }))
                    .child(if small {
                        self.more_button(id, 20.0, 13.0, &group, menu_open, t, cx).absolute().top(px(2.0)).right(px(2.0))
                    } else {
                        self.more_button(id, 26.0, 16.0, &group, menu_open, t, cx).absolute().top(px(4.0)).right(px(4.0))
                    }),
            )
            .when(names != HomeNames::Hidden, |d| {
                d.child(
                div()
                    .px_1()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .id(ElementId::Name(format!("hist-name-{id}").into()))
                            .min_w_0()
                            .flex_1()
                            .when(small, |d| d.text_xs().line_height(px(16.0)))
                            .when(!small, |d| d.text_sm())
                            .truncate()
                            .text_color(if menu_open || marked { t.accent } else { t.text })
                            .tooltip(text_tooltip(e.file_name.clone()))
                            .child(e.file_name.clone()),
                    ),
                )
            })
    }

    /// The "⋯" button that opens an entry's menu: shown while the pointer is on the entry
    /// (its `group`) or the menu is open.
    #[allow(clippy::too_many_arguments)]
    fn more_button(&self, id: i64, size: f32, icon_size: f32, group: &SharedString, menu_open: bool, t: &Theme, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        div()
            .id(ElementId::Name(format!("hist-more-{id}").into()))
            .flex_none()
            .size(px(size))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(t.radius))
            .bg(with_alpha(t.bg, 0.92))
            .border_1()
            .border_color(t.border)
            .opacity(if menu_open { 1.0 } else { 0.0 })
            .group_hover(group.clone(), |s| s.opacity(1.0))
            .cursor_pointer()
            .tooltip(tooltip_text(tr("More Actions")))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |mw, ev: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    mw.open_history_menu(id, ev.position, window, cx);
                }),
            )
            .child(icon("more", t.text, icon_size))
    }

    /// The thumbnail of an entry in a `w` x `h` box, else the icon of its kind.
    fn thumb_box(&self, e: &HistoryEntry, w: f32, h: f32, icon_size: f32, t: &Theme, cx: &App) -> gpui::Div {
        let thumb = self.thumbs.get(&e.id).cloned();
        let has_thumb = thumb.is_some();
        let anim_frame = self.hover_frame(e.id, cx);
        let is_video = crate::ui::player::is_video_entry(e.kind, &e.file_name);
        let inner = match (anim_frame, thumb) {
            (Some(frame), _) => img(frame).max_w_full().max_h_full().into_any_element(),
            (None, Some(p)) => img(p).max_w_full().max_h_full().into_any_element(),
            (None, None) => crate::ui::history_window::text_thumb(e, h, t).unwrap_or_else(|| icon(crate::ui::history_window::kind_icon(e.kind), t.text_muted, icon_size).into_any_element()),
        };
        div()
            .relative()
            .flex_none()
            .w(px(w))
            .h(px(h))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(t.radius))
            .overflow_hidden()
            .bg(t.bg_alt)
            .child(inner)
            .when(has_thumb && is_video, |d| d.child(crate::ui::player::video_watermark((w.min(h) * 0.36).clamp(8.0, 20.0))))
    }

    /// An entry of the List, Details, Tiles or Content view: a click previews it (Ctrl or
    /// Shift marks it), a right-click opens its menu. Highlighted while marked, while its
    /// menu is open and under the pointer; `boxed` draws a border like the cards'.
    /// Also gives its hover group, whether its menu is open and whether it is highlighted.
    fn entry_row(&self, e: &HistoryEntry, i: usize, h: f32, boxed: bool, t: &Theme, cx: &mut Context<Self>) -> (gpui::Stateful<gpui::Div>, SharedString, bool, bool) {
        let id = e.id;
        let menu_open = self.menu.open == Some(MenuKey::History(id));
        let marked = self.marked.contains(&id);
        let lit = menu_open || marked;
        let group: SharedString = format!("hcard-{id}").into();
        let (accent, hover) = (t.accent, t.surface_hover);
        let anim_path = e.file_path.clone().filter(|p| crate::ui::player::maybe_animated(p));
        let row = div()
            .id(ElementId::Name(format!("hist-{id}").into()))
            .group(group.clone())
            .relative()
            .w_full()
            .min_w_0()
            .h(px(h))
            .flex()
            .items_center()
            .rounded(px(t.radius + if boxed { 2.0 } else { 0.0 }))
            .cursor_pointer()
            .when_some(anim_path, |d, p| {
                d.on_hover(cx.listener(move |mw, hovered: &bool, _, cx| {
                    mw.set_hover_anim(id, (*hovered).then(|| p.clone()), *hovered, cx);
                }))
            })
            .when(lit, |d| d.bg(t.selection_bg()))
            .when(!lit, |d| d.hover(move |s| s.bg(hover)))
            .when(boxed, |d| {
                d.border_1().border_color(if lit { accent } else { with_alpha(t.border, 0.6) }).when(marked, |d| d.border_2()).group_hover(group.clone(), move |s| s.border_color(accent))
            })
            .on_click(cx.listener(move |mw, ev: &gpui::ClickEvent, window, cx| click_entry(mw, id, i, ev, window, cx)))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |mw, ev: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    mw.open_history_menu(id, ev.position, window, cx);
                }),
            );
        (self.draggable(row, id, cx), group, menu_open, lit)
    }

    /// Let an entry's file, or those of all marked ones, be dragged into another program.
    fn draggable(&self, el: gpui::Stateful<gpui::Div>, id: i64, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let view = cx.weak_entity();
        let accent = Theme::get(cx).accent;
        let onto = view.clone();
        // Pictures dropped on another one: the Image Combiner opens with all of them.
        let el = el.drag_over::<Dragged>(move |s, _, _, _| s.bg(with_alpha(accent, 0.25))).on_drop(move |d: &Dragged, _, cx| {
            let from = d.files(cx);
            let mut files = onto.update(cx, |mw, cx| crate::ui::entry_menu::files(&mw.entries_of(&[id].into(), cx))).unwrap_or_default();
            if from.iter().any(|f| files.contains(f)) {
                return;
            }
            files.extend(from);
            if files.len() > 1 && files.iter().all(|f| crate::ui::entry_menu::is_picture(f)) {
                crate::ui::tools::open_files(crate::ui::tools::Tool::Combiner, files, cx);
            }
        });
        crate::ui::drag_out::drag_out(el, move |cx| {
            view.update(cx, |mw, cx| {
                let ids = if mw.marked.contains(&id) { mw.marked.iter().copied().collect() } else { [id].into() };
                crate::ui::entry_menu::files(&mw.entries_of(&ids, cx))
            })
            .unwrap_or_default()
        })
    }

    /// The exclamation mark of an entry whose file is gone, damaged or was never saved, with
    /// what is wrong as its tooltip, or the mark of one whose file is only in an archive or
    /// backup. It goes on the picture ([`alert_disc`], [`alert_corner`]).
    fn file_alert(&self, id: i64, size: f32, t: &Theme) -> Option<gpui::Stateful<gpui::Div>> {
        let Some(&state) = self.file_states.get(&id) else {
            return self.stored_marks.get(&id).map(|m| stored_icon(format!("hist-stored-{id}"), m, size, t));
        };
        Some(
            div()
                .id(ElementId::Name(format!("hist-alert-{id}").into()))
                .flex_none()
                .flex()
                .items_center()
                .child(icon("alert", t.warning, size))
                .tooltip(tooltip_text(state.tip())),
        )
    }

    /// The name of an entry, with its star when it is a favorite.
    fn entry_name(&self, e: &HistoryEntry, lit: bool, t: &Theme) -> gpui::Div {
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .gap_1()
            .child(div().min_w_0().truncate().text_color(if lit { t.accent } else { t.text }).child(e.file_name.clone()))
            .when(e.favorite, |d| d.child(div().flex_none().child(icon("star", t.warning, 12.0))))
    }

    /// One entry of `view` (icons, list, details, tiles or content).
    #[allow(clippy::too_many_arguments)]
    fn home_entry(&self, view: HomeView, e: &HistoryEntry, i: usize, lay: &Layout, cols: DetailsColumns, t: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        let id = e.id;
        let h = lay.item_h();
        match view {
            HomeView::ExtraLargeIcons | HomeView::LargeIcons | HomeView::MediumIcons | HomeView::SmallIcons => {
                self.history_card(e, i, lay.thumb_h, view == HomeView::SmallIcons, t, cx).into_any_element()
            }
            HomeView::List => {
                let (row, group, menu_open, lit) = self.entry_row(e, i, h, false, t, cx);
                row.gap_2()
                    .px_1()
                    .text_sm()
                    .tooltip(text_tooltip(e.file_name.clone()))
                    .child(self.thumb_box(e, lay.thumb_h, lay.thumb_h, 14.0, t, cx).rounded(px(3.0)).children(self.file_alert(id, 12.0, t).map(|a| alert_corner(a, 0.0, 13.0, t))))
                    .child(self.entry_name(e, lit, t))
                    .child(self.more_button(id, 22.0, 14.0, &group, menu_open, t, cx))
                    .into_any_element()
            }
            HomeView::Details => {
                let (row, group, menu_open, lit) = self.entry_row(e, i, h, false, t, cx);
                let cell = |w: f32, text: String| div().w(px(w)).flex_none().truncate().text_color(t.text_muted).child(text);
                row.gap_3()
                    .px_3()
                    .text_sm()
                    .child(self.thumb_box(e, lay.thumb_h, lay.thumb_h, 14.0, t, cx).rounded(px(3.0)).children(self.file_alert(id, 12.0, t).map(|a| alert_corner(a, 0.0, 13.0, t))))
                    .child(self.entry_name(e, lit, t))
                    .when(cols.date, |d| d.child(cell(DATE_W, entry_date(e))))
                    .when(cols.kind, |d| d.child(cell(TYPE_W, entry_type(e))))
                    .when(cols.size, |d| d.child(cell(SIZE_W, e.size.map(human_size).unwrap_or_default())))
                    .when(cols.dims, |d| d.child(cell(DIMS_W, entry_dims(e).unwrap_or_default())))
                    .when(cols.location, |d| d.child(cell(LOCATION_W, entry_location(e))))
                    .child(self.more_button(id, 24.0, 14.0, &group, menu_open, t, cx))
                    .into_any_element()
            }
            HomeView::Tiles => {
                let (row, group, menu_open, lit) = self.entry_row(e, i, h, true, t, cx);
                let thumb_w = (lay.thumb_h * 1.5).round();
                let more = [e.size.map(human_size), entry_dims(e)].into_iter().flatten().collect::<Vec<_>>().join("  ·  ");
                row.gap_3()
                    .p_2()
                    .pr(px(32.0))
                    .child(self.thumb_box(e, thumb_w, lay.thumb_h, 24.0, t, cx).children(type_badge(&e.file_name, true, cx)).when(e.favorite, |d| d.child(star_disc(3.0, 18.0, 11.0, t))).children(self.file_alert(id, 13.0, t).map(|a| alert_disc(a, 3.0, 18.0))))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .child(div().min_w_0().text_sm().truncate().text_color(if lit { t.accent } else { t.text }).child(e.file_name.clone())),
                            )
                            .child(div().text_xs().truncate().text_color(t.text_muted).child(entry_type(e)))
                            .child(div().text_xs().truncate().text_color(t.text_muted).child(more)),
                    )
                    .child(self.more_button(id, 24.0, 14.0, &group, menu_open, t, cx).absolute().top(px(4.0)).right(px(4.0)))
                    .tooltip(text_tooltip(e.file_name.clone()))
                    .into_any_element()
            }
            HomeView::Content => {
                let (row, group, menu_open, lit) = self.entry_row(e, i, h, false, t, cx);
                let thumb_w = (lay.thumb_h * 1.5).round();
                let line = |text: String| div().text_xs().truncate().text_color(t.text_muted).child(text);
                let join = |parts: Vec<Option<String>>| parts.into_iter().flatten().collect::<Vec<_>>().join("  ·  ");
                let place = entry_location(e);
                let link = e.best_url().map(str::to_string);
                // Wide enough: the date, size and dimensions in a column of their own.
                let side = lay.item_w >= 640.0;
                // Narrow, the place makes room for the link (four lines fit beside the thumbnail).
                let place = if side || link.is_none() { place } else { String::new() };
                let info = div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(div().min_w_0().text_sm().font_weight(gpui::FontWeight::MEDIUM).truncate().text_color(if lit { t.accent } else { t.text }).child(e.file_name.clone())),
                    )
                    .child(line(if side { entry_type(e) } else { join(vec![Some(entry_type(e)), Some(entry_date(e))]) }))
                    .when(!side, |d| d.child(line(join(vec![entry_dims(e), e.size.map(human_size)]))))
                    .children(link.map(|u| div().text_xs().truncate().text_color(t.accent).child(u)))
                    .when(!place.is_empty(), |d| d.child(line(place)));
                row.gap_4()
                    .px_3()
                    .child(self.thumb_box(e, thumb_w, lay.thumb_h, 28.0, t, cx).children(type_badge(&e.file_name, true, cx)).when(e.favorite, |d| d.child(star_disc(4.0, 20.0, 12.0, t))).children(self.file_alert(id, 14.0, t).map(|a| alert_disc(a, 4.0, 20.0))))
                    .child(info)
                    .when(side, |d| {
                        d.child(
                            div()
                                .w(px(170.0))
                                .flex_none()
                                .flex()
                                .flex_col()
                                .items_end()
                                .gap_0p5()
                                .child(line(entry_date(e)))
                                .children(e.size.map(|s| line(human_size(s))))
                                .children(entry_dims(e).map(line)),
                        )
                    })
                    .child(self.more_button(id, 26.0, 16.0, &group, menu_open, t, cx))
                    .tooltip(text_tooltip(e.file_name.clone()))
                    .into_any_element()
            }
        }
    }

    /// The column titles of the Details view.
    fn details_header(&self, lay: &Layout, cols: DetailsColumns, t: &Theme) -> gpui::Div {
        let title = |w: Option<f32>, label: &str| {
            let d = div().truncate().text_xs().font_weight(gpui::FontWeight::SEMIBOLD).text_color(t.text_muted).child(label.to_uppercase());
            match w {
                Some(w) => d.w(px(w)).flex_none(),
                None => d.flex_1().min_w_0(),
            }
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_3()
            .px_3()
            .mr(px(12.0))
            .h(px(30.0))
            .border_b_1()
            .border_color(t.border)
            .child(div().w(px(lay.thumb_h)).flex_none())
            .child(title(None, tr("Name")))
            .when(cols.date, |d| d.child(title(Some(DATE_W), tr("Date"))))
            .when(cols.kind, |d| d.child(title(Some(TYPE_W), tr("Type"))))
            .when(cols.size, |d| d.child(title(Some(SIZE_W), tr("Size"))))
            .when(cols.dims, |d| d.child(title(Some(DIMS_W), tr("Dimensions"))))
            .when(cols.location, |d| d.child(title(Some(LOCATION_W), tr("Location"))))
            .child(div().w(px(24.0)).flex_none())
    }

    /// The View menu of Home: File Explorer's views, the current one marked.
    pub(super) fn home_view_menu(&self, cx: &App) -> Vec<MenuItem> {
        let current = AppState::config(cx).history.home_view;
        HomeView::ALL
            .into_iter()
            .enumerate()
            .map(|(n, v)| MenuItem::action(view_label(v), move |_, cx| set_home_view(v, cx)).icon(view_icon(v)).checked(v == current).shortcut(Some(format!("Ctrl+Shift+{}", n + 1))))
            .collect()
    }

    /// The View icon button next to Clear History.
    fn view_button(&self, view: HomeView, t: &Theme, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let open = self.menu.open == Some(MenuKey::HomeView);
        let hover = t.surface_hover;
        let b = div()
            .id("home-view")
            .h(px(32.0))
            .px_1()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .gap_0p5()
            .rounded(px(t.radius))
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .active(|s| s.opacity(0.8))
            .child(icon(view_icon(view), t.text, 18.0))
            .child(icon("chevron-down", t.text_muted, 12.0))
            .tooltip(text_tooltip(view_label(view)))
            .on_click(cx.listener(|mw, ev: &gpui::ClickEvent, window, cx| {
                did!("clicked: View (home-view)");
                if mw.menu.open == Some(MenuKey::HomeView) {
                    mw.menu.close();
                } else {
                    mw.menu.show(MenuKey::HomeView, Anchor::Point(ev.position()));
                    mw.focus.focus(window, cx);
                }
                cx.notify();
            }));
        selectable(b, open, t)
    }

    /// The Favorites icon button next to View: only the favorites, or everything again.
    fn favorites_button(&self, t: &Theme, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let on = self.history_favorites;
        let hover = t.surface_hover;
        let b = div()
            .id("home-favorites")
            .size(px(32.0))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .rounded(px(t.radius))
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .active(|s| s.opacity(0.8))
            .child(icon("star", t.warning, 18.0))
            .tooltip(text_tooltip(tr("Favorites Only")))
            .on_click(cx.listener(move |mw, _, _, cx| {
                did!("clicked: Favorites (home-favorites)");
                mw.history_favorites = !on;
                mw.history_dirty = true;
                mw.home_to_top();
                cx.notify();
            }));
        selectable(b, on, t)
    }

    /// The Clear History icon button (red trash icon matching the theme's danger colour).
    fn clear_history_button(&self, nothing_to_clear: bool, type_to_clear: bool, t: &Theme, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let hover = t.surface_hover;
        div()
            .id("clear-history")
            .size(px(32.0))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .rounded(px(t.radius))
            .cursor_pointer()
            .when(nothing_to_clear, |b| b.opacity(0.55))
            .hover(move |s| s.bg(hover))
            .active(|s| s.opacity(0.8))
            .child(icon("trash", t.danger, 17.0))
            .tooltip(tooltip_text(tr("Clear History")))
            .on_click(cx.listener(move |_, _, _, cx| {
                did!("clicked: Clear History (clear-history)");
                clear_history(type_to_clear, cx);
            }))
    }

    pub(super) fn page_history(&mut self, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        let (search_state, search_el) = crate::ui::widgets::search_field(ElementId::Name("history-search".into()), String::new(), tr("Search file names, links, text and tags"), window, cx);
        let search = search_state.read(cx).as_str().to_string();
        let typed = search.clone();
        thread_local! { static LAST: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) }; }
        let changed = LAST.with(|l| {
            let mut l = l.borrow_mut();
            let changed = *l != search;
            if changed {
                l.clone_from(&search);
            }
            changed
        });
        if self.history_dirty || changed {
            if changed {
                self.home_to_top();
            }
            self.load_history(cx, search);
        }
        let ent = cx.entity();
        let kinds: [(Option<EntryKind>, &str); 6] = [
            (None, tr("All")),
            (Some(EntryKind::Image), tr("Images")),
            (Some(EntryKind::Video), tr("Videos")),
            (Some(EntryKind::File), tr("Files")),
            (Some(EntryKind::Text), tr("Text")),
            (Some(EntryKind::Url), tr("URLs")),
        ];
        // Fill the page width: as many columns as fit at the view's minimum entry width,
        // each stretched to share the leftover space. Only the visible rows are built
        // (uniform list), so long histories stay fast.
        let view = AppState::config(cx).history.home_view;
        let mut lay = layout(view, f32::from(window.viewport_size().width) - SIDEBAR_W - HISTORY_PAGE_PAD);
        if AppState::config(cx).history.home_names == HomeNames::Hidden && icon_size(view).is_some() {
            lay.row_h = lay.thumb_h + lay.gap_y;
        }
        let cols = lay.cols;
        let details = details_columns(lay.item_w);
        // Another view (or width): keep the entry that was at the top in sight.
        if let Some((was, old)) = self.home_shown
            && (was != view || old.cols != lay.cols || old.row_h != lay.row_h)
        {
            let top = -f32::from(self.history_scroll.0.borrow().base_handle.offset().y);
            if top > 0.0 && old.row_h > 0.0 {
                let first = (top / old.row_h).floor() as usize * old.cols;
                self.history_scroll.scroll_to_item(first / cols, gpui::ScrollStrategy::Top);
            }
        }
        self.home_shown = Some((view, lay));
        let rows = self.history.len().div_ceil(cols);
        let grid = gpui::uniform_list(
            "history-grid",
            rows,
            cx.processor(move |mw: &mut MainWindow, range: std::ops::Range<usize>, _window, cx| {
                let t = Theme::get(cx).clone();
                let shown = range.start * cols..(range.end * cols).min(mw.history.len());
                mw.load_around(shown.clone(), cx);
                mw.check_thumbs(shown, cx);
                range
                    .map(|r| {
                        let mut row = div().w_full().pr(px(12.0)).flex().gap(px(lay.gap_x)).pb(px(lay.gap_y)).h(px(lay.row_h));
                        for c in 0..cols {
                            let i = r * cols + c;
                            row = row.child(match mw.history.get(i).cloned() {
                                Some(e) => div().flex_1().min_w_0().child(mw.home_entry(view, &e, i, &lay, details, &t, cx)),
                                None => div().flex_1().min_w_0(),
                            });
                        }
                        row
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.history_scroll)
        .flex_1()
        .min_h_0();
        let filtered = !self.history_search.trim().is_empty() || self.history_kind.is_some() || self.history_favorites;
        let empty = (self.history.is_empty() && !self.history_loading).then(|| match &self.history_error {
            Some(err) => div().py_12().flex().justify_center().child(div().max_w(px(560.0)).text_sm().text_color(t.danger).child(trf!("Cannot read the history: {error}", error = err))),
            None => div().py_12().flex().justify_center().child(muted(
                match search_problem(&self.history_search) {
                    Some(p) => p,
                    None if filtered => tr("No entries match the search or filter.").into(),
                    None => tr("Nothing here yet - your captures and uploads will appear here.").into(),
                },
                t,
            )),
        });
        let nothing_to_clear = self.history.is_empty() && !filtered && !self.history_loading;
        let count = (!self.history.is_empty()).then(|| {
            let n = self.history.len();
            muted(trn!("{n} entry", "{n} entries", n), t)
        });
        let header = (view == HomeView::Details && !self.history.is_empty()).then(|| self.details_header(&lay, details, t));
        let view_button = self.view_button(view, t, cx);
        let favorites_button = self.favorites_button(t, cx);
        let type_to_clear = AppState::config(cx).history.type_to_clear;
        let clear_button = self.clear_history_button(nothing_to_clear, type_to_clear, t, cx);
        div()
            .size_full()
            .p_6()
            .when(crate::ui::csd::client(window).is_some(), |d| d.pt(px(PAGE_TOP)))
            .pr(px(12.0))
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .pr(px(12.0))
                    .child(heading(tr("Home"), t))
                    .children(count)
                    .child(div().flex_1())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(icon_button("rotate-right", tr("Scan Captare Folders, Archives & Backups"), t).on_click(cx.listener(|mw, _, _, cx| mw.scan_all_sources(cx))))
                            .child(favorites_button)
                            .child(view_button)
                            .child(div().flex_none().w(px(1.0)).h(px(18.0)).mx_1().bg(t.border))
                            .child(clear_button),
                    ),
            )
            .child(div().flex().flex_wrap().gap_3().items_center().pr(px(12.0)).child(div().flex_1().min_w(px(220.0)).flex().items_center().gap_1().child(div().flex_1().min_w_0().child(search_el)).child(search_help("history-search-help", &typed, t))).child(segmented(
                "hkind",
                &kinds,
                &self.history_kind,
                move |k, cx| {
                    ent.update(cx, |mw, cx| {
                        mw.history_kind = k;
                        mw.history_dirty = true;
                        mw.home_to_top();
                        cx.notify();
                    })
                },
                t,
            )))
            .children(self.notice_el(t, cx).map(|n| n.mr(px(12.0)).mb_0()))
            .children(empty)
            .children(header)
            .child(grid)
            .child(crate::ui::scroll::bar("history-grid", &self.history_scroll.0.borrow().base_handle))
    }

    /// Look up the pictures of the entries in `range` (the rows on screen) that aren't yet,
    /// off the UI thread: a long history isn't looked through at every search or change.
    fn check_thumbs(&mut self, range: std::ops::Range<usize>, cx: &mut Context<Self>) {
        let todo: Vec<(i64, EntryKind, Option<std::path::PathBuf>, bool)> = self
            .history
            .in_range(range)
            .filter(|e| self.thumbs_checked.insert(e.id))
            .map(|e| (e.id, e.kind, e.file_path.clone(), e.best_url().is_some()))
            .collect();
        if todo.is_empty() {
            return;
        }
        let keep = AppState::config(cx).history.keep_thumbnails;
        let hist = AppState::get(cx).history.clone();
        cx.spawn(async move |this, cx| {
            type Found = (i64, Option<std::path::PathBuf>, Option<FileState>, Option<crate::history_sources::StoredMark>);
            let mut todo = todo.into_iter();
            // Shown every so often: making the thumbnails of files found in a folder takes a
            // while.
            while todo.len() > 0 {
                let hist = hist.clone();
                let (rest, found): (_, Vec<Found>) = cx
                    .background_spawn(async move {
                        let start = std::time::Instant::now();
                        let mut found = Vec::new();
                        while start.elapsed().as_millis() < 150
                            && let Some((id, kind, file, linked)) = todo.next()
                        {
                            let record = file.as_deref().and_then(|p| hist.lock().ok()?.hash_record(p).ok().flatten());
                            let mut state = FileState::of(kind, file.as_deref(), linked, record.as_ref());
                            let mut pic = card_picture(id, kind, file.clone(), keep);
                            let mut mark = None;
                            if matches!(state, Some(FileState::Missing | FileState::NotSaved))
                                && let Some(src) = crate::history_sources::lookup_blocking(&hist, id)
                            {
                                state = None;
                                mark = Some(crate::history_sources::StoredMark::of(&src));
                                if pic.is_none() {
                                    pic = crate::history_sources::cached_thumb(&src);
                                }
                            }
                            found.push((id, pic, state, mark));
                        }
                        (todo, found)
                    })
                    .await;
                todo = rest;
                let r = this.update(cx, |mw, cx| {
                    for (id, p, state, mark) in found {
                        match p {
                            Some(p) => mw.thumbs.insert(id, p),
                            None => mw.thumbs.remove(&id),
                        };
                        match state {
                            Some(s) => mw.file_states.insert(id, s),
                            None => mw.file_states.remove(&id),
                        };
                        match mark {
                            Some(m) => mw.stored_marks.insert(id, m),
                            None => mw.stored_marks.remove(&id),
                        };
                    }
                    cx.notify();
                });
                if r.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn step_preview(&mut self, d: i64) {
        if let Some(i) = self.preview {
            let n = self.history.len() as i64;
            if n > 0 {
                self.preview = Some(((i as i64 + d).rem_euclid(n)) as usize);
                self.view.reset();
            }
        }
    }

    /// The player of the previewed `file`, opened when another one was shown before.
    fn player_for(&mut self, file: Option<&std::path::Path>, cx: &mut Context<Self>) -> Option<gpui::Entity<crate::ui::player::Player>> {
        if self.player.as_ref().map(|p| p.read(cx).path().to_path_buf()).as_deref() != file {
            self.player = file.map(|f| crate::ui::player::Player::open(f.to_path_buf(), true, cx));
        }
        self.player.clone()
    }

    /// For a picture or video that is no longer on this computer: load it inline from its
    /// archive or backup (prompting for password/key if encrypted, or on click if remote),
    /// or from its link.
    fn only_linked(&mut self, e: &HistoryEntry, here: bool, t: &Theme, cx: &mut Context<Self>) -> Option<gpui::Div> {
        if here {
            return None;
        }
        let id = e.id;
        let at = || div().absolute().bottom(px(16.0)).left_0().right_0().flex().flex_col().items_center().gap_2().text_sm().text_color(gpui::rgb(0xeeeeee));
        if let Some(st) = self.stored.get(&id) {
            match st {
                StoredPreview::Loading => return Some(at().child(tr("Loading from archive/backup…"))),
                StoredPreview::Ready(_, _) => return None,
                StoredPreview::Remote(src) => {
                    let sk = src.stored_kind();
                    let label = src.label();
                    let is_archive = matches!(sk, crate::history_sources::StoredKind::Archive);
                    return Some(
                        at().child(div().text_xs().text_color(gpui::rgb(0xcccccc)).child(format!("{} · {label}", sk.badge())))
                            .child(
                                div()
                                    .flex()
                                    .gap_2()
                                    .child(button("lb-load-stored", tr("Load from Archive/Backup"), ButtonKind::Primary, t).on_click(cx.listener(move |mw, _, _, cx| {
                                        cx.stop_propagation();
                                        mw.load_stored(id, true, cx);
                                    })))
                                    .when(is_archive, |d| {
                                        d.child(button("lb-archived", tr("Open in Archive Window"), ButtonKind::Normal, t).on_click(cx.listener(move |mw, _, _, cx| {
                                            cx.stop_propagation();
                                            mw.close_preview();
                                            crate::ui::archive_window::open_history_entry(id, cx);
                                            cx.notify();
                                        })))
                                    }),
                            ),
                    );
                }
                StoredPreview::Locked(src, locked) => {
                    let label = src.label();
                    let container = src.container_path().to_path_buf();
                    let cancel_src = src.clone();
                    let is_pw = matches!(locked, captare_tools::archive::Locked::Password);
                    let pw_count = self.stored_pw_input.read(cx).as_str().chars().count().min(40);
                    let box_bg = with_alpha(gpui::rgb(0x000000), 0.85);
                    let mut card_el = div()
                        .id("lb-unlock-card")
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_2()
                        .px_4()
                        .py_3()
                        .rounded(px(t.radius))
                        .bg(box_bg)
                        .border_1()
                        .border_color(with_alpha(t.accent, 0.5))
                        .on_click(|_, _, cx| cx.stop_propagation())
                        .child(div().text_sm().child(trf!("{name} is locked", name = label)));
                    if is_pw {
                        let c2 = container.clone();
                        card_el = card_el
                            .child(
                                div()
                                    .relative()
                                    .w(px(240.0))
                                    .on_key_down(cx.listener(move |mw, ev: &gpui::KeyDownEvent, _, cx| {
                                        if ev.keystroke.key == "enter" {
                                            cx.stop_propagation();
                                            mw.submit_stored_password(id, c2.clone(), cx);
                                        }
                                    }))
                                    .child(
                                        gpui_ce_elements::editable_text::text_input("lb-unlock-pw")
                                            .state(self.stored_pw_input.downgrade())
                                            .placeholder(tr("Password"))
                                            .placeholder_color(t.text_muted)
                                            .caret_color(hsla(t.accent))
                                            .w_full()
                                            .px_2()
                                            .py(px(4.0))
                                            .rounded(px(t.radius))
                                            .border_1()
                                            .border_color(t.border)
                                            .bg(t.surface)
                                            .text_sm()
                                            .text_color(gpui::transparent_black()),
                                    )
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
                                            .child("•".repeat(pw_count)),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .gap_2()
                                    .child(button("lb-unlock-go", tr("Unlock"), ButtonKind::Primary, t).on_click(cx.listener(move |mw, _, _, cx| {
                                        cx.stop_propagation();
                                        mw.submit_stored_password(id, container.clone(), cx);
                                    })))
                                    .child(button("lb-unlock-cancel", tr("Cancel"), ButtonKind::Normal, t).on_click(cx.listener(move |mw, _, _, cx| {
                                        cx.stop_propagation();
                                        mw.stored_pw_input.update(cx, |s, cx| s.emplace("", cx));
                                        mw.stored.insert(id, StoredPreview::Remote(cancel_src.clone()));
                                        cx.notify();
                                    }))),
                            );
                    } else {
                        card_el = card_el.child(
                            div()
                                .flex()
                                .gap_2()
                                .child(button("lb-unlock-key", tr("Choose Key File…"), ButtonKind::Primary, t).on_click(cx.listener(move |mw, _, _, cx| {
                                    cx.stop_propagation();
                                    mw.choose_stored_key(id, container.clone(), cx);
                                })))
                                .child(button("lb-unlock-cancel", tr("Cancel"), ButtonKind::Normal, t).on_click(cx.listener(move |mw, _, _, cx| {
                                    cx.stop_propagation();
                                    mw.stored.insert(id, StoredPreview::Remote(cancel_src.clone()));
                                    cx.notify();
                                }))),
                        );
                    }
                    return Some(at().child(card_el));
                }
                StoredPreview::Failed(err, src) => {
                    let is_archive = matches!(src.stored_kind(), crate::history_sources::StoredKind::Archive);
                    return Some(
                        at().child(div().max_w(px(640.0)).px_3().py_2().rounded(px(6.0)).bg(with_alpha(gpui::rgb(0x000000), 0.8)).text_color(gpui::rgb(0xffb4b4)).child(err.clone()))
                            .child(
                                div()
                                    .flex()
                                    .gap_2()
                                    .child(button("lb-retry-stored", tr("Retry"), ButtonKind::Primary, t).on_click(cx.listener(move |mw, _, _, cx| {
                                        cx.stop_propagation();
                                        mw.load_stored(id, true, cx);
                                    })))
                                    .when(is_archive, |d| {
                                        d.child(button("lb-archived", tr("Open in Archive Window"), ButtonKind::Normal, t).on_click(cx.listener(move |mw, _, _, cx| {
                                            cx.stop_propagation();
                                            mw.close_preview();
                                            crate::ui::archive_window::open_history_entry(id, cx);
                                            cx.notify();
                                        })))
                                    }),
                            ),
                    );
                }
                StoredPreview::Missing => {}
            }
        }
        if !matches!(e.kind, EntryKind::Image | EntryKind::Video) {
            return None;
        }
        if !matches!(self.stored.get(&id), Some(StoredPreview::Missing)) && crate::ui::archive_window::is_archived(id, cx) {
            return Some(at().child(button("lb-archived", tr("Open from Archive"), ButtonKind::Primary, t).on_click(cx.listener(move |mw, _, _, cx| {
                cx.stop_propagation();
                mw.load_stored(id, true, cx);
            }))));
        }
        let url = e.url.clone().filter(|u| u.starts_with("https://") || u.starts_with("http://"))?;
        let name = e.file_name.clone();
        let load = button("lb-load", tr("Load from Link"), ButtonKind::Primary, t).on_click(cx.listener(move |mw, _, _, cx| {
            cx.stop_propagation();
            mw.load_link(id, url.clone(), name.clone(), cx);
        }));
        Some(match self.linked.get(&id) {
            Some(Linked::Loading) => at().child(tr("Loading…")),
            Some(Linked::Failed(err)) => at().child(div().max_w(px(640.0)).px_3().py_2().rounded(px(6.0)).bg(with_alpha(gpui::rgb(0x000000), 0.8)).text_color(gpui::rgb(0xffb4b4)).child(err.clone())).child(load),
            _ => at().child(load),
        })
    }

    fn scan_all_sources(&mut self, cx: &mut Context<Self>) {
        if crate::history_sources::is_scanning() {
            return;
        }
        self.notice = Some((self.page, tr("Scanning Captare folders, archives, and backups…").to_string(), false));
        cx.notify();
        let ent = cx.entity();
        crate::history_sources::scan_all(cx, move |report, cx| {
            ent.update(cx, |mw, cx| {
                // A failure that came in during the scan stays.
                if !matches!(mw.notice, Some((_, _, true))) {
                    mw.notice = Some((mw.page, report.summary_line(), false));
                }
                mw.history_dirty = true;
                mw.thumbs_checked.clear();
                mw.stored.clear();
                cx.notify();
            });
        });
    }

    fn load_stored(&mut self, id: i64, allow_remote: bool, cx: &mut Context<Self>) {
        if matches!(self.stored.get(&id), Some(StoredPreview::Loading)) {
            return;
        }
        self.stored.insert(id, StoredPreview::Loading);
        let hist = AppState::get(cx).history.clone();
        let st = AppState::get(cx);
        let env = crate::archiving_remote::Env { registry: st.registry.clone(), config: st.config.clone(), secrets: st.secrets.clone() };
        let pw_map = self.stored_passwords.clone();
        let key_map = self.stored_key_files.clone();
        let cfg_key = AppState::config(cx).archive.key_file.clone();
        let saved_pw = AppState::get(cx).secrets.get(crate::archiving::PASSWORD_KEY).filter(|p| !p.is_empty()).map(|p| captare_tools::archive::SecretString::from(p.to_string()));
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_spawn(async move {
                    let candidates = crate::history_sources::candidates_blocking(&hist, id);
                    if candidates.is_empty() {
                        return StoredPreview::Missing;
                    }
                    let mut first_locked = None;
                    let mut last_err = None;
                    for src in candidates {
                        if !src.reachable() {
                            if last_err.is_none() {
                                last_err = Some((src.clone(), anyhow::anyhow!("{} is missing or unreachable", src.label())));
                            }
                            continue;
                        }
                        if src.is_remote() {
                            if first_locked.is_some() {
                                continue;
                            }
                            if !allow_remote {
                                return StoredPreview::Remote(src);
                            }
                        }
                        let pw = pw_map.get(src.container_path()).cloned().or_else(|| saved_pw.clone());
                        let key_file = key_map.get(src.container_path()).cloned().or_else(|| cfg_key.clone());
                        let unlock = captare_tools::archive::Unlock { password: pw, key_file };
                        match crate::history_sources::extract_blocking(&src, &env, &unlock) {
                            Ok(p) => {
                                let _ = crate::history_sources::cached_thumb(&src).or_else(|| crate::history_sources::make_thumb_blocking(&src, &p));
                                return StoredPreview::Ready(p, src);
                            }
                            Err(err) => {
                                if let Some(locked) = captare_tools::archive::locked_out(&err) {
                                    if first_locked.is_none() {
                                        first_locked = Some((src, locked));
                                    }
                                    continue;
                                }
                                last_err = Some((src, err));
                            }
                        }
                    }
                    if let Some((src, locked)) = first_locked {
                        StoredPreview::Locked(src, locked)
                    } else if let Some((src, err)) = last_err {
                        StoredPreview::Failed(format!("{err:#}"), src)
                    } else {
                        StoredPreview::Missing
                    }
                })
                .await;
            let _ = this.update(cx, |mw, cx| {
                if let StoredPreview::Locked(ref src, _) = res {
                    mw.stored_passwords.remove(src.container_path());
                }
                mw.stored.insert(id, res);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn submit_stored_password(&mut self, id: i64, container: std::path::PathBuf, cx: &mut Context<Self>) {
        let pw = self.stored_pw_input.read(cx).as_str().to_string();
        if pw.is_empty() {
            return;
        }
        self.stored_pw_input.update(cx, |s, cx| s.emplace("", cx));
        self.stored_passwords.insert(container, captare_tools::archive::SecretString::from(pw));
        self.load_stored(id, true, cx);
    }

    fn choose_stored_key(&mut self, id: i64, container: std::path::PathBuf, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async move { crate::ui::dialogs::open_file_dialog(tr("Choose Your Private Key File"), false, false, &[]) }).await;
            let _ = this.update(cx, |mw, cx| {
                if let Ok(Some(file)) = r.map(|f| f.into_iter().next()) {
                    mw.stored_key_files.insert(container, file);
                    mw.load_stored(id, true, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn load_link(&mut self, id: i64, url: String, name: String, cx: &mut Context<Self>) {
        self.linked.insert(id, Linked::Loading);
        let settings = AppState::config(cx).upload.clone();
        cx.spawn(async move |this, cx| {
            let got = cx.background_spawn(async move { fetch_link(id, &url, &name, &settings) }).await;
            let _ = this.update(cx, |mw, cx| {
                let state = match got {
                    Ok(p) => Linked::Ready(p),
                    Err(e) => {
                        crate::trail::error("cannot load a file from its link", &e);
                        Linked::Failed(trf!("Cannot load it: {error}", error = format!("{e:#}")))
                    }
                };
                mw.linked.insert(id, state);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Full-window preview of a history entry, with previous/next arrows (ShareX style).
    pub(super) fn lightbox(&mut self, i: usize, e: HistoryEntry, sf: f32, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let n = self.history.len();
        let on_disk = self.on_disk.get(&e).clone();
        let file = on_disk.file;
        // Automatically look up local archive/backup copies when the live file isn't on disk.
        if file.is_none() && !self.stored.contains_key(&e.id) {
            self.load_stored(e.id, false, cx);
        }
        let stored_ready = match self.stored.get(&e.id) {
            Some(StoredPreview::Ready(p, src)) if p.exists() => Some((p.clone(), src.clone())),
            _ => None,
        };
        let stored_path = stored_ready.as_ref().map(|(p, _)| p.clone());
        let linked = match self.linked.get(&e.id) {
            Some(Linked::Ready(p)) => Some(p.clone()),
            _ => None,
        };
        // What is shown: the live file, else its extracted archive/backup copy, else its link.
        let source = file.clone().or(stored_path.clone()).or(linked);
        let thumb = on_disk.thumb;
        let player = self.player_for(source.as_deref().filter(|p| crate::ui::player::plays(p)), cx);
        let (picture, size, still, moves, playing, failed) = match &player {
            Some(p) => {
                let p = p.read(cx);
                (p.picture(), p.size(), p.is_still(), p.has_controls(), p.is_playing(), p.error().map(str::to_string))
            }
            None => (None, None, true, false, false, None),
        };
        let starting = player.as_ref().is_some_and(|p| p.read(cx).is_starting());
        let image_path = match (e.kind, &source) {
            _ if picture.is_some() => source.clone(),
            _ if starting => None,
            // Almost every PNG is a still: no need to wait for the answer.
            (EntryKind::Image, Some(f)) if still || f.extension().is_some_and(|x| x.eq_ignore_ascii_case("png")) => Some(f.clone()),
            _ => thumb,
        };
        // An animation's thumbnail (its first picture) stands in at the full size, so nothing
        // jumps when the playing starts.
        let size = size.filter(|_| image_path.is_some());
        let arrow = |id: &'static str, ic: &'static str, d: i64, cx: &mut Context<Self>| {
            div()
                .id(id)
                .size(px(52.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(with_alpha(gpui::rgb(0x000000), 0.45))
                .hover(|s| s.bg(with_alpha(gpui::rgb(0x000000), 0.7)))
                .cursor_pointer()
                .child(icon(ic, gpui::rgb(0xffffff), 28.0))
                .on_click(cx.listener(move |mw, _, _, cx| {
                    mw.step_preview(d);
                    cx.stop_propagation();
                    cx.notify();
                }))
        };
        let zoomable = image_path.is_some() || starting;
        let center: gpui::AnyElement = match image_path {
            Some(p) => self.zoomable_image(p, picture, size, sf, cx),
            None if starting => div().into_any_element(),
            None if e.kind == EntryKind::Text && e.text.is_some() => div()
                .id("lb-text")
                .w(px(760.0))
                .max_w_full()
                .max_h_full()
                .mx(px(84.0))
                .my_4()
                .p_4()
                .overflow_y_scroll()
                .rounded(px(t.radius))
                .bg(t.surface)
                .text_color(t.text)
                .text_sm()
                .cursor_default()
                .on_click(|_, _, cx| cx.stop_propagation())
                .child(soft_wrap(&shown_text(e.text.as_deref().unwrap_or_default())))
                .into_any_element(),
            None => div()
                .flex()
                .flex_col()
                .items_center()
                .gap_2()
                .child(icon(
                    match e.kind {
                        EntryKind::Video => "video",
                        EntryKind::Text => "text",
                        EntryKind::Url => "link",
                        _ => "file",
                    },
                    gpui::rgb(0xdddddd),
                    64.0,
                ))
                .child(div().max_w(px(640.0)).px_4().text_center().text_color(gpui::rgb(0xdddddd)).child(e.file_name.clone()))
                .into_any_element(),
        };
        let zoom_controls = self.zoom_controls(cx);
        let only_linked = self.only_linked(&e, source.is_some(), t, cx);
        let live_open = file.clone();
        let stored_for_open = stored_ready.clone();
        let stored_for_edit = stored_ready.clone().filter(|_| e.kind == EntryKind::Image);
        let f_open = live_open.clone().or(stored_path.clone());
        let f_edit = f_open.clone().filter(|_| e.kind == EntryKind::Image);
        let url = e.best_url().map(str::to_string);
        let url2 = url.clone();
        let no_file = f_open.is_none();
        let stored_meta = match self.stored.get(&e.id) {
            Some(StoredPreview::Ready(_, src)) => Some(format!("{} ({})", src.stored_kind().badge(), src.label())),
            _ => None,
        };
        let meta = [
            Some(e.created.format("%Y-%m-%d %H:%M").to_string()),
            e.width.zip(e.height).map(|(w, h)| format!("{w} × {h}")),
            e.size.map(human_size),
            stored_meta,
            Some(trf!("{index} of {count}", index = i + 1, count = n)),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("  ·  ");
        div()
            .id("lightbox")
            .size_full()
            .flex()
            .flex_col()
            .bg(with_alpha(gpui::rgb(0x000000), if AppState::config(cx).history.preview_see_through { 0.88 } else { 1.0 }))
            .cursor_pointer()
            // Clicking anywhere in the preview (except the controls) closes it; when
            // zoomed in, clicks on the image (and drags) don't.
            .on_click(cx.listener(|mw, ev: &gpui::ClickEvent, _, cx| {
                let dragged = std::mem::take(&mut mw.view.dragged);
                if !dragged
                    && mw.view.hits_image(ev.position())
                    && let Some(p) = mw.player.clone().filter(|p| p.read(cx).has_controls())
                {
                    return p.update(cx, |p, cx| p.toggle(cx));
                }
                if dragged || (mw.view.is_zoomed_in() && mw.view.hits_image(ev.position())) {
                    return;
                }
                mw.close_preview();
                cx.notify();
            }))
            .child(
                // The image uses the whole area (zoomed images pan under the arrows);
                // the fitted size keeps clear of them (see `zoom::FIT_MARGIN`).
                div()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .child(div().absolute().inset_0().flex().items_center().justify_center().child(center))
                    .when(moves && !playing, |d| d.child(crate::ui::player::play_badge(40.0)))
                    .children(failed.map(|f| {
                        div().absolute().bottom(px(12.0)).left_0().right_0().flex().justify_center().child(div().max_w(px(640.0)).px_3().py_2().rounded(px(6.0)).bg(with_alpha(gpui::rgb(0x000000), 0.8)).text_sm().text_color(gpui::rgb(0xffb4b4)).child(f))
                    }))
                    .children(only_linked)
                    .child(div().absolute().left(px(16.0)).top_0().bottom_0().flex().items_center().child(arrow("lb-prev", "chevron-left", -1, cx)))
                    .child(div().absolute().right(px(16.0)).top_0().bottom_0().flex().items_center().child(arrow("lb-next", "chevron-right", 1, cx))),
            )
            .children(player.filter(|_| moves).map(|p| div().id("lb-player").px_4().pt_2().bg(with_alpha(gpui::rgb(0x000000), 0.5)).cursor_default().on_click(|_, _, cx| cx.stop_propagation()).child(p)))
            .child(
                div()
                    .id("lb-bar")
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_3()
                    .px_4()
                    .py_2()
                    .bg(with_alpha(gpui::rgb(0x000000), 0.5))
                    .text_color(gpui::rgb(0xeeeeee))
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(div().id("lb-name").truncate().text_sm().tooltip(text_tooltip(e.file_name.clone())).child(e.file_name.clone()))
                            .child(div().text_xs().text_color(gpui::rgb(0xaaaaaa)).child(meta)),
                    )
                    .when(zoomable, |d| d.child(zoom_controls))
                    .when_some(f_open, |d, f| {
                        let stored_opt = if live_open.is_none() { stored_for_open.clone() } else { None };
                        d.child(button("lb-open", tr("Open"), ButtonKind::Normal, t).on_click(move |_, _, cx| {
                            if let Some((p, src)) = stored_opt.clone() {
                                if !crate::history_sources::is_safe_to_open(&p) {
                                    crate::pipeline::notify_text(tr("Blocked"), tr("This file type cannot be opened directly from an archive or backup"), cx);
                                    return;
                                }
                                if let Some(direct) = src.direct_local_path() {
                                    cx.spawn(async move |cx| {
                                        let r = cx.background_spawn(async move { crate::history_sources::copy_for_open_blocking(&src, &direct) }).await;
                                        cx.update(|cx| match r {
                                            Ok(copy) => AppState::get(cx).commands.send(Command::OpenPath { path: copy }),
                                            Err(e) => crate::pipeline::error(tr("Cannot open the file or folder"), &e, cx),
                                        });
                                    })
                                    .detach();
                                    return;
                                }
                            }
                            AppState::get(cx).commands.send(Command::OpenPath { path: f.clone() });
                        }))
                    })
                    .when_some(f_edit, |d, f| {
                        let is_stored = live_open.is_none() && stored_for_edit.is_some();
                        d.child(
                            button("lb-edit", tr("Annotate"), ButtonKind::Normal, t).on_click(move |_, _, cx| {
                                if is_stored {
                                    crate::ui::editor::open_copy(f.clone(), cx);
                                } else {
                                    AppState::get(cx).commands.send(Command::EditImage { path: f.clone() });
                                }
                            }),
                        )
                    })
                    .when_some(url.filter(|_| no_file), |d, u| {
                        d.child(button("lb-open-url", tr("Open Link"), ButtonKind::Normal, t).on_click(move |_, _, cx| AppState::get(cx).commands.send(Command::OpenUrl { url: u.clone() })))
                    })
                    .when_some(url2, |d, u| {
                        d.child(
                            button("lb-copy", tr("Copy Link"), ButtonKind::Normal, t).on_click(move |_, _, cx| AppState::get(cx).commands.send(Command::CopyText { text: u.clone() })),
                        )
                    })
                    .child(button("lb-close", tr("Close"), ButtonKind::Primary, t).on_click(cx.listener(|mw, _, _, cx| {
                        mw.close_preview();
                        cx.notify();
                    }))),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_empty_or_unsaved_file_is_marked() {
        let dir = tempfile::tempdir().unwrap();
        let (good, empty, gone) = (dir.path().join("a.png"), dir.path().join("b.png"), dir.path().join("c.png"));
        std::fs::write(&good, b"PNG").unwrap();
        std::fs::write(&empty, b"").unwrap();
        assert_eq!(FileState::of(EntryKind::Image, Some(&good), false, None), None);
        assert_eq!(FileState::of(EntryKind::Image, Some(&empty), false, None), Some(FileState::Damaged));
        assert_eq!(FileState::of(EntryKind::Video, Some(&gone), true, None), Some(FileState::Missing), "a link doesn't bring the file back");
        assert_eq!(FileState::of(EntryKind::Image, None, false, None), Some(FileState::NotSaved));
        // Uploaded and deleted after upload, text and links: no file is expected.
        assert_eq!(FileState::of(EntryKind::Image, None, true, None), None);
        assert_eq!(FileState::of(EntryKind::Text, None, false, None), None);
        // With a recorded hash: a changed size or date, or a failed full check, is marked.
        let meta = std::fs::metadata(&good).unwrap();
        let (size, modified) = captare_core::integrity::stamp(&meta);
        let mut rec = captare_core::integrity::Record { hash: String::new(), size, modified, verified: 0, corrupt: false };
        assert_eq!(FileState::of(EntryKind::Image, Some(&good), false, Some(&rec)), None);
        rec.corrupt = true;
        assert_eq!(FileState::of(EntryKind::Image, Some(&good), false, Some(&rec)), Some(FileState::Corrupt));
        rec.size += 1;
        assert_eq!(FileState::of(EntryKind::Image, Some(&good), false, Some(&rec)), Some(FileState::Changed));
    }

    #[test]
    fn web_pages_are_not_taken_for_the_file() {
        let t = tempfile::tempdir().unwrap();
        let is = |b: &[u8]| {
            let p = t.path().join("f");
            std::fs::write(&p, b).unwrap();
            is_web_page(&p).unwrap()
        };
        assert!(is(b"\n <!DOCTYPE html><html>") && is("\u{feff}<html lang=en>".as_bytes()));
        assert!(!is(b"GIF89a") && !is(b"<svg xmlns=...>") && !is(b""));
    }

    #[test]
    fn grid_fills_the_width() {
        let (cols, w) = grid_columns(900.0, CARD_MIN_W, CARD_GAP);
        assert_eq!(cols, 4);
        assert!(w >= CARD_MIN_W);
        assert!((w * 4.0 + CARD_GAP * 3.0 - 900.0).abs() < 0.01);
        // Narrower than one card: a single card of the minimum width.
        assert_eq!(grid_columns(50.0, CARD_MIN_W, CARD_GAP), (1, CARD_MIN_W));
    }

    #[test]
    fn large_icons_look_as_the_grid_always_did() {
        for avail in [300.0, 760.0, 900.0, 1500.0] {
            let l = layout(HomeView::LargeIcons, avail);
            let (cols, w) = grid_columns(avail, 188.0, 16.0);
            let thumb_h = (w * 0.66).round();
            assert_eq!(l, Layout { cols, item_w: w, gap_x: 16.0, gap_y: 16.0, row_h: thumb_h + 24.0 + 16.0, thumb_h });
        }
    }

    #[test]
    fn every_view_fills_the_width() {
        let avail = 1200.0;
        let cols = |v| layout(v, avail).cols;
        // Smaller icons, more of them in a row.
        assert!(cols(HomeView::ExtraLargeIcons) < cols(HomeView::LargeIcons));
        assert!(cols(HomeView::LargeIcons) < cols(HomeView::MediumIcons));
        assert!(cols(HomeView::MediumIcons) < cols(HomeView::SmallIcons));
        assert_eq!((cols(HomeView::Details), cols(HomeView::Content)), (1, 1));
        assert!(cols(HomeView::List) > 1 && cols(HomeView::Tiles) > 1);
        for v in HomeView::ALL {
            let l = layout(v, avail);
            assert!((l.item_w * l.cols as f32 + l.gap_x * (l.cols - 1) as f32 - avail).abs() < 0.01, "{v:?} leaves a gap");
            assert!(l.item_h() >= l.thumb_h && l.row_h > 0.0, "{v:?}: the thumbnail fits its row");
            // A window narrower than one entry still shows one.
            assert_eq!(layout(v, 40.0).cols, 1);
        }
    }

    #[test]
    fn details_drop_columns_when_narrow() {
        let all = details_columns(1200.0);
        assert!(all.date && all.kind && all.size && all.dims && all.location);
        let none = details_columns(300.0);
        assert!(!none.date && !none.kind && !none.size && !none.dims && !none.location);
        // Location goes first, then dimensions, size, type and date.
        let mid = details_columns(650.0);
        assert!(mid.date && mid.kind && mid.size && !mid.dims && !mid.location);
        // What is shown leaves the name at least 150 pixels.
        for w in (420..1400).step_by(10) {
            let c = details_columns(w as f32);
            let fixed: f32 = [(c.date, DATE_W), (c.kind, TYPE_W), (c.size, SIZE_W), (c.dims, DIMS_W), (c.location, LOCATION_W)].iter().filter(|(on, _)| *on).map(|(_, w)| w + 12.0).sum();
            // Padding, thumbnail and the "⋯" button, with their gaps.
            assert!(w as f32 - fixed - (24.0 + 24.0 + 12.0 + 24.0 + 12.0) >= 150.0, "{w}: {c:?}");
        }
    }

    #[test]
    fn ctrl_shift_digits_pick_the_views_in_menu_order() {
        assert_eq!(view_for_key(true, true, false, "1"), Some(HomeView::ExtraLargeIcons));
        assert_eq!(view_for_key(true, true, false, "2"), Some(HomeView::LargeIcons));
        assert_eq!(view_for_key(true, true, false, "6"), Some(HomeView::Details));
        assert_eq!(view_for_key(true, true, false, "8"), Some(HomeView::Content));
        // Ctrl+"*" (Shift cleared) is not what the layers report for Ctrl+Shift+8.
        assert_eq!(view_for_key(true, false, false, "*"), None);
        assert_eq!(view_for_key(true, true, false, "9"), None);
        assert_eq!(view_for_key(true, false, false, "1"), None);
        assert_eq!(view_for_key(false, true, false, "1"), None);
        assert_eq!(view_for_key(true, true, true, "1"), None);
        for (n, v) in HomeView::ALL.into_iter().enumerate() {
            assert_eq!(view_for_key(true, true, false, &(n + 1).to_string()), Some(v));
            assert!(!view_label(v).is_empty());
        }
    }

    #[test]
    fn every_view_icon_exists() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/icons/ui");
        for v in HomeView::ALL {
            assert!(dir.join(format!("{}.svg", view_icon(v))).is_file(), "no icon for {v:?}");
        }
    }

    #[test]
    fn entries_show_their_type_and_place() {
        let mut e = HistoryEntry::new(EntryKind::Image, "shot.png");
        assert_eq!(entry_type(&e), "PNG");
        e.host = Some("Imgur".into());
        assert_eq!(entry_location(&e), "Imgur");
        e.host = None;
        e.file_path = Some(std::path::PathBuf::from("pictures").join("shot.png"));
        assert_eq!(entry_location(&e), "pictures");
        let mut u = HistoryEntry::new(EntryKind::Url, "example.com/a.b");
        u.file_path = Some("/x/example.com.url".into());
        assert_eq!(entry_type(&u), "URL");
        u.file_path = None;
        assert_eq!(entry_type(&u), crate::ui::history_window::kind_label(EntryKind::Url));
        e.width = Some(640);
        e.height = Some(480);
        assert_eq!(entry_dims(&e).as_deref(), Some("640 × 480"));
    }
}
