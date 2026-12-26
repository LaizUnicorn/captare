//! Emoji picker shared by the capture overlay and the editor.
//!
//! The grid shows the same color glyphs that end up in the image (rendered with the
//! system's color emoji font - Noto Color Emoji on Linux, Segoe UI Emoji on Windows,
//! Apple Color Emoji on macOS) instead of relying on UI text fallback, which can pick
//! a monochrome symbol font. Glyphs are rendered once per process, in the background (the
//! first one also waits for the fonts to be found, seconds on a cold disk), and cached.
//! The list is the complete Unicode emoji set (via the `emojis` crate).
//!
//! What the user picks is remembered across sessions (how often and when, in
//! `emoji-usage.json` in the data folder): the most used ones head the picker, and the
//! "Recently Used" tab lists the latest.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard};
use std::sync::atomic::{AtomicUsize, Ordering};

use gpui::prelude::FluentBuilder as _;
use gpui::{App, AppContext as _, InteractiveElement, IntoElement, ParentElement, RenderImage, StatefulInteractiveElement, Styled, Window, div, img, px};

use crate::i18n::{n_, tr};
use crate::theme::Theme;

/// Picker tabs, in the order phone keyboards use: `(name, tab icon, group)`. The emoji
/// come from the full Unicode list (CLDR order), default skin tone.
const GROUPS: &[(&str, &str, emojis::Group)] = &[
    (n_("Smileys & Emotion"), "😀", emojis::Group::SmileysAndEmotion),
    (n_("People & Body"), "👋", emojis::Group::PeopleAndBody),
    (n_("Animals & Nature"), "🐶", emojis::Group::AnimalsAndNature),
    (n_("Food & Drink"), "🍔", emojis::Group::FoodAndDrink),
    (n_("Travel & Places"), "🚗", emojis::Group::TravelAndPlaces),
    (n_("Activities"), "⚽", emojis::Group::Activities),
    (n_("Objects"), "💡", emojis::Group::Objects),
    (n_("Symbols"), "🔣", emojis::Group::Symbols),
    (n_("Flags"), "🏁", emojis::Group::Flags),
];

/// The emoji of a tab that the installed color font can draw (newer ones would show as
/// boxes on systems with an older font). Computed once per tab; slow the first time.
fn group_emoji(tab: usize) -> Vec<&'static str> {
    static LISTS: std::sync::OnceLock<Vec<std::sync::OnceLock<Vec<&'static str>>>> = std::sync::OnceLock::new();
    let lists = LISTS.get_or_init(|| GROUPS.iter().map(|_| std::sync::OnceLock::new()).collect());
    lists[tab].get_or_init(|| GROUPS[tab].2.emojis().map(|e| e.as_str()).filter(|e| captare_image::text::emoji_supported(e)).collect()).clone()
}

/// Index of the "Recent" tab (shown before the categories).
const RECENT: usize = usize::MAX;
const RECENT_ICON: &str = "🕘";
const MAX_RECENT: usize = 30;
/// The "Most Used" row at the top: one row of the grid.
const MOST_USED: usize = COLUMNS;
/// How many different emoji the usage file keeps.
const MAX_TRACKED: usize = 200;
const COLUMNS: usize = 10;
const CELL: f32 = 34.0;
const GRID_H: f32 = CELL * 8.0 + 12.0;
/// Rendered size of each glyph; drawn at `GLYPH` logical px, so this stays sharp at 2× scale.
const RENDER_PX: f32 = 64.0;
const GLYPH: f32 = 26.0;

/// The tab the picker opens on; remembered for the rest of the session.
static TAB: AtomicUsize = AtomicUsize::new(0);

/// `(emoji, times picked, when last picked in ms)` for each picked emoji.
type Usage = Vec<(&'static str, u32, u64)>;

#[derive(Default)]
struct Glyphs {
    /// `None`: no emoji font draws it.
    drawn: HashMap<&'static str, Option<Arc<RenderImage>>>,
    /// Tabs whose glyphs are all there, and those being prepared.
    ready: HashSet<usize>,
    busy: HashSet<usize>,
}

static GLYPHS: std::sync::LazyLock<Mutex<Glyphs>> = std::sync::LazyLock::new(Default::default);

fn glyphs() -> MutexGuard<'static, Glyphs> {
    GLYPHS.lock().unwrap_or_else(|e| e.into_inner())
}

thread_local! {
    /// `(emoji, times picked, when last picked in ms)`; loaded from disk on first use.
    static USAGE: RefCell<Option<Usage>> = const { RefCell::new(None) };
}

#[derive(serde::Serialize, serde::Deserialize, Default)]
struct UsageFile {
    entries: Vec<UsageEntry>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct UsageEntry {
    emoji: String,
    count: u32,
    last: u64,
}

fn usage_file() -> std::path::PathBuf {
    captare_core::paths::data_dir().join("emoji-usage.json")
}

/// The saved usage; entries that are not emoji (a hand-edited file) are dropped.
fn load_usage() -> Vec<(&'static str, u32, u64)> {
    #[cfg(test)]
    let file = UsageFile::default();
    #[cfg(not(test))]
    let file: UsageFile = match std::fs::read(usage_file()) {
        Ok(b) => serde_json::from_slice(&b).inspect_err(|e| log::warn!("the emoji usage in {} is not valid, starting over: {e}", usage_file().display())).unwrap_or_default(),
        Err(e) => {
            if e.kind() != std::io::ErrorKind::NotFound {
                log::warn!("cannot read the emoji usage in {}: {e}", usage_file().display());
            }
            UsageFile::default()
        }
    };
    file.entries.into_iter().filter_map(|u| emojis::get(&u.emoji).map(|e| (e.as_str(), u.count, u.last))).take(MAX_TRACKED).collect()
}

/// Write the usage off the UI thread (tests write nothing).
fn save_usage(entries: Vec<(&'static str, u32, u64)>) {
    if cfg!(test) {
        return;
    }
    // Quick picks each start a writer: one at a time, and an older list never replaces
    // a newer one already written.
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    static WRITTEN: std::sync::Mutex<u64> = std::sync::Mutex::new(0);
    let seq = NEXT.fetch_add(1, Ordering::Relaxed) + 1;
    std::thread::spawn(move || {
        let mut written = WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
        if *written > seq {
            return;
        }
        *written = seq;
        let file = UsageFile { entries: entries.into_iter().map(|(e, count, last)| UsageEntry { emoji: e.to_string(), count, last }).collect() };
        let path = usage_file();
        let r = serde_json::to_vec(&file)
            .map_err(anyhow::Error::from)
            .and_then(|b| captare_core::fsutil::ensure_private_dir(&captare_core::paths::data_dir()).map_err(anyhow::Error::from).map(|_| b))
            .and_then(|b| captare_core::fsutil::atomic_write(&path, &b, 0o600).map_err(anyhow::Error::from));
        if let Err(e) = r {
            log::warn!("cannot save {}: {e:#}", path.display());
        }
    });
}

fn with_usage<R>(f: impl FnOnce(&mut Vec<(&'static str, u32, u64)>) -> R) -> R {
    USAGE.with(|u| f(u.borrow_mut().get_or_insert_with(load_usage)))
}

/// What the picker shows on every tab: the tabs' icons and the emoji picked before.
fn always_shown() -> Vec<&'static str> {
    let mut v = vec![RECENT_ICON];
    v.extend(GROUPS.iter().map(|g| g.1));
    v.extend(most_used());
    v.extend(recents());
    v
}

/// The tab the picker shows.
fn current_tab(any_recent: bool) -> usize {
    match TAB.load(Ordering::Relaxed) {
        RECENT if any_recent => RECENT,
        t if t < GROUPS.len() => t,
        _ => 0,
    }
}

/// Render what `tab` needs. Slow: in the background only.
fn prepare(tab: usize, always: Vec<&'static str>) {
    let start = std::time::Instant::now();
    let list = if tab == RECENT { Vec::new() } else { group_emoji(tab) };
    let (shown, mut new) = (list.len(), 0);
    for e in always.into_iter().chain(list) {
        // Not held while rendering: the UI thread looks things up in between.
        if !glyphs().drawn.contains_key(e) {
            let image = captare_image::text::render_emoji(e, RENDER_PX).map(crate::images::into_render);
            glyphs().drawn.insert(e, image);
            new += 1;
        }
    }
    let name = GROUPS.get(tab).map_or("Recently Used", |g| g.0);
    log::debug!("emoji: \"{name}\" is ready ({shown} emoji, {new} drawn now) after {} ms", start.elapsed().as_millis());
}

/// Whether everything on `tab` can be shown. If not, it is prepared in the background and
/// the windows are drawn again then.
fn ready(tab: usize, cx: &mut App) -> bool {
    let always = always_shown();
    {
        let mut g = glyphs();
        if g.ready.contains(&tab) && always.iter().all(|e| g.drawn.contains_key(e)) {
            return true;
        }
        if !g.busy.insert(tab) {
            return false;
        }
    }
    cx.spawn(async move |cx| {
        cx.background_spawn(async move { prepare(tab, always) }).await;
        {
            let mut g = glyphs();
            g.busy.remove(&tab);
            g.ready.insert(tab);
        }
        cx.update(|cx| cx.refresh_windows());
    })
    .detach();
    false
}

/// The picker will probably be opened soon: get it ready.
pub fn warm(cx: &mut App) {
    ready(current_tab(with_usage(|u| !u.is_empty())), cx);
}

fn remember(e: &'static str) {
    did!("emoji: picked {e}");
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or_default();
    let snapshot = with_usage(|u| {
        record_pick(u, e, now);
        u.clone()
    });
    save_usage(snapshot);
}

/// Count a pick of `e` at `now` (ms) and keep the list within `MAX_TRACKED`.
fn record_pick(u: &mut Vec<(&'static str, u32, u64)>, e: &'static str, now: u64) {
    // Strictly increasing, so two picks in the same millisecond keep their order.
    // Saturating: the times come from a file that may have been edited by hand.
    let now = u.iter().map(|x| x.2.saturating_add(1)).max().unwrap_or(0).max(now);
    match u.iter_mut().find(|x| x.0 == e) {
        Some(x) => {
            x.1 = x.1.saturating_add(1);
            x.2 = now;
        }
        None => u.push((e, 1, now)),
    }
    if u.len() > MAX_TRACKED {
        // Forget the least used (the oldest of those), never the one just picked.
        if let Some(i) = u.iter().enumerate().filter(|(_, x)| x.0 != e).min_by_key(|(_, x)| (x.1, x.2)).map(|(i, _)| i) {
            u.remove(i);
        }
    }
}

/// Latest first.
fn recents() -> Vec<&'static str> {
    with_usage(|u| {
        let mut v = u.clone();
        v.sort_by_key(|x| std::cmp::Reverse(x.2));
        v.into_iter().take(MAX_RECENT).map(|x| x.0).collect()
    })
}

/// Most picked first (the more recent one first on a tie).
fn most_used() -> Vec<&'static str> {
    with_usage(|u| {
        let mut v = u.clone();
        v.sort_by(|a, b| b.1.cmp(&a.1).then(b.2.cmp(&a.2)));
        v.into_iter().take(MOST_USED).map(|x| x.0).collect()
    })
}

/// Width of the picker's content (without the popover padding).
pub fn width() -> f32 {
    COLUMNS as f32 * (CELL + 2.0)
}

/// One cell: the color glyph, or the text as a fallback when no emoji font renders it.
/// Empty while the glyph is not ready.
fn cell(id: String, e: &'static str, size: f32, active: bool, theme: &Theme) -> gpui::Stateful<gpui::Div> {
    let hover = theme.surface_hover;
    let drawn = glyphs().drawn.get(e).cloned();
    let content = match drawn {
        Some(Some(i)) => img(gpui::ImageSource::Render(i)).size(px(size)).into_any_element(),
        Some(None) => div().text_size(px(size * 0.8)).child(e).into_any_element(),
        None => div().size(px(size)).into_any_element(),
    };
    let d =
        div().id(gpui::ElementId::Name(id.into())).size(px(CELL)).flex().items_center().justify_center().rounded_md().cursor_pointer().hover(move |s| s.bg(hover)).child(content);
    if active { d.bg(theme.surface_hover) } else { d }
}

/// The picker body: category tabs, the category name and a scrollable grid.
/// `on_pick` receives the chosen emoji; the popover chrome is up to the caller.
pub fn picker(id: &'static str, theme: &Theme, cx: &mut App, on_pick: impl Fn(&'static str, &mut Window, &mut App) + 'static) -> gpui::AnyElement {
    let on_pick = Rc::new(on_pick);
    let recent = recents();
    let tab = current_tab(!recent.is_empty());
    let ready = ready(tab, cx);

    // The most used emoji, always on top whatever the tab.
    let top = most_used();
    let mut most = None;
    if !top.is_empty() {
        let mut row = div().flex().flex_wrap().gap_0p5();
        for (i, e) in top.into_iter().enumerate() {
            let on_pick = on_pick.clone();
            row = row.child(cell(format!("{id}-most-{i}"), e, GLYPH, false, theme).on_click(move |_, window, cx| {
                remember(e);
                on_pick(e, window, cx);
            }));
        }
        most = Some(div().flex().flex_col().gap_0p5().pb_1().border_b_1().border_color(theme.border).child(div().text_xs().text_color(theme.text_muted).child(tr("Most Used"))).child(row));
    }

    let mut tabs = div().flex().gap_0p5().pb_1().border_b_1().border_color(theme.border);
    let tab_button = |idx: usize, icon: &'static str, theme: &Theme| {
        cell(format!("{id}-tab-{idx}"), icon, 20.0, idx == tab, theme).on_click(move |_, window, _| {
            did!("emoji: tab {}", GROUPS.get(idx).map_or("Recently Used", |g| g.0));
            TAB.store(idx, Ordering::Relaxed);
            window.refresh();
        })
    };
    if !recent.is_empty() {
        tabs = tabs.child(tab_button(RECENT, RECENT_ICON, theme));
    }
    for (i, (_, icon, _)) in GROUPS.iter().enumerate() {
        tabs = tabs.child(tab_button(i, icon, theme));
    }

    let (name, list): (&str, Vec<&'static str>) = match (tab, ready) {
        (RECENT, _) => (tr("Recently Used"), recent),
        (_, true) => (tr(GROUPS[tab].0), group_emoji(tab)),
        // As high as the list that is about to come, so nothing jumps.
        (_, false) => (tr("Loading Emoji…"), Vec::new()),
    };
    let mut grid = div().flex().flex_wrap().gap_0p5();
    for (i, e) in list.into_iter().enumerate() {
        let on_pick = on_pick.clone();
        grid = grid.child(cell(format!("{id}-{tab}-{i}"), e, GLYPH, false, theme).on_click(move |_, window, cx| {
            remember(e);
            on_pick(e, window, cx);
        }));
    }

    div()
        .w(px(width()))
        .flex()
        .flex_col()
        .gap_1()
        .children(most)
        .child(tabs)
        .child(div().text_xs().text_color(theme.text_muted).child(name))
        .child(crate::ui::scroll::scrolls(gpui::ElementId::Name(format!("{id}-bar").into()), div().id(gpui::ElementId::Name(format!("{id}-grid").into())).max_h(px(GRID_H)).when(!ready, |d| d.h(px(GRID_H))).child(grid)))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_cover_the_full_list() {
        let total: usize = GROUPS.iter().map(|g| g.2.emojis().count()).sum();
        assert!(total > 1800, "{total}");
        for (name, icon, group) in GROUPS {
            assert!(group.emojis().any(|e| e.as_str() == *icon), "{name}: tab icon {icon} belongs to its group");
        }
    }

    #[test]
    fn a_prepared_tab_has_every_glyph() {
        let tab = GROUPS.len() - 1;
        prepare(tab, vec![RECENT_ICON]);
        let g = glyphs();
        assert!(g.drawn.contains_key(RECENT_ICON));
        assert!(group_emoji(tab).iter().all(|e| g.drawn.contains_key(e)));
    }

    #[test]
    fn most_used_counts_picks() {
        let faces: Vec<&'static str> = emojis::Group::AnimalsAndNature.emojis().map(|e| e.as_str()).collect();
        for _ in 0..3 {
            remember(faces[2]);
        }
        remember(faces[1]);
        remember(faces[1]);
        let top = most_used();
        let pos = |e: &str| top.iter().position(|x| *x == e);
        assert!(pos(faces[2]) < pos(faces[1]), "three picks rank above two");
        assert!(top.len() <= MOST_USED);
    }

    #[test]
    fn a_new_pick_is_never_evicted() {
        let all: Vec<&'static str> = emojis::iter().map(|e| e.as_str()).collect();
        // A full list where everything was picked twice: the new pick has the lowest count.
        let mut u: Vec<(&'static str, u32, u64)> = all.iter().take(MAX_TRACKED).enumerate().map(|(i, e)| (*e, 2, i as u64)).collect();
        let new = all[MAX_TRACKED];
        record_pick(&mut u, new, 0);
        assert_eq!(u.len(), MAX_TRACKED);
        assert!(u.iter().any(|x| x.0 == new), "the just-picked emoji stays");
        assert!(!u.iter().any(|x| x.0 == all[0]), "the oldest of the least used goes");
    }

    #[test]
    fn a_hand_edited_time_does_not_overflow() {
        let all: Vec<&'static str> = emojis::iter().map(|e| e.as_str()).collect();
        let mut u = vec![(all[0], 1, u64::MAX)];
        record_pick(&mut u, all[1], 5);
        assert_eq!(u.len(), 2);
    }

    #[test]
    fn recents_are_most_recent_first_and_capped() {
        let faces: Vec<&'static str> = emojis::Group::SmileysAndEmotion.emojis().map(|e| e.as_str()).collect();
        for e in faces.iter().take(MAX_RECENT + 5) {
            remember(e);
        }
        remember(faces[MAX_RECENT + 1]);
        let r = recents();
        assert_eq!(r.len(), MAX_RECENT);
        assert_eq!(r[0], faces[MAX_RECENT + 1]);
        assert_eq!(r.iter().filter(|e| **e == r[0]).count(), 1);
    }
}
