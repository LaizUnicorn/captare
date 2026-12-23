//! Every window opens where it was last left: its place, its size and whether it was
//! maximized or full screen. Kept in `windows.json` beside the history, per window.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use gpui::{App, Bounds, Pixels, Window, WindowBounds, point, px, size};
use serde::{Deserialize, Serialize};

/// What to bring back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Remember {
    /// Place, size and state.
    All,
    /// Only the place (questions keep the size their text needs).
    Place,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum State {
    Normal,
    Maximized,
    Fullscreen,
}

/// One window's last placement; the bounds are those it has when not maximized.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
struct Placement {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    state: State,
    /// Wayland: whether the place is known (from KWin) and not just the size, which is all
    /// a window knows about itself there.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    placed: bool,
}

/// The windows whose place is remembered, by key (see [`follow`]).
static FOLLOWED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

static SAVED: Mutex<Option<BTreeMap<String, Placement>>> = Mutex::new(None);
static CHANGES: AtomicU64 = AtomicU64::new(0);

fn path() -> std::path::PathBuf {
    captare_core::paths::data_dir().join("windows.json")
}

fn with<R>(f: impl FnOnce(&mut BTreeMap<String, Placement>) -> R) -> R {
    let mut g = SAVED.lock().unwrap_or_else(|e| e.into_inner());
    let map = g.get_or_insert_with(|| {
        std::fs::read(path())
            .ok()
            .and_then(|b| serde_json::from_slice(&b).inspect_err(|e| log::warn!("cannot read the window places, starting afresh: {e}")).ok())
            .unwrap_or_default()
    });
    f(map)
}

/// The name a window is remembered by: its title without " - Captare" and without what
/// changes in it (the file or preset after a colon).
pub fn key(title: &str) -> String {
    let t = title.strip_suffix(" - Captare").unwrap_or(title);
    t.split(':').next().unwrap_or(t).trim().to_string()
}

/// Positions mean nothing on Wayland: the compositor places windows itself (with KWin's
/// help they come back all the same, see `placement_kwin`).
fn positions_work() -> bool {
    #[cfg(target_os = "linux")]
    {
        captare_capture::session_kind() == captare_capture::SessionKind::X11
    }
    #[cfg(not(target_os = "linux"))]
    {
        true
    }
}

/// Whether enough of `b` is on one of the screens to grab and move it.
fn visible(b: Bounds<Pixels>, screens: &[Bounds<Pixels>]) -> bool {
    screens.iter().any(|s| {
        let seen = b.intersect(s).size;
        seen.width >= px(120.0) && seen.height >= px(60.0)
    })
}

/// `b` moved, and shrunk if need be, onto the screen that shows most of it, unless every
/// corner already is on a screen (a window spread over two monitors stays as it was).
/// A window left bigger than a screen that has since changed would otherwise open with
/// its title bar buttons out of reach.
fn onto_screen(b: Bounds<Pixels>, screens: &[Bounds<Pixels>]) -> Bounds<Pixels> {
    let on = |p: gpui::Point<Pixels>| screens.iter().any(|s| s.contains(&p));
    let inset = px(1.0);
    let corners = [b.origin, point(b.right() - inset, b.top()), point(b.left(), b.bottom() - inset), point(b.right() - inset, b.bottom() - inset)];
    if corners.into_iter().all(on) {
        return b;
    }
    let area = |s: &Bounds<Pixels>| {
        let i = b.intersect(s).size;
        f32::from(i.width).max(0.0) * f32::from(i.height).max(0.0)
    };
    let Some(s) = screens.iter().max_by(|a, c| area(a).total_cmp(&area(c))) else { return b };
    let sz = size(b.size.width.min(s.size.width), b.size.height.min(s.size.height));
    let x = b.left().max(s.left()).min(s.right() - sz.width);
    let y = b.top().max(s.top()).min(s.bottom() - sz.height);
    Bounds::new(point(x, y), sz)
}

/// Where `default` (the window's own choice) should open instead, if it was left
/// somewhere that is still on a screen.
fn restored(saved: Option<Placement>, default: Bounds<Pixels>, remember: Remember, screens: &[Bounds<Pixels>], positions: bool) -> Option<WindowBounds> {
    let p = saved?;
    if !(p.w.is_finite() && p.h.is_finite() && p.x.is_finite() && p.y.is_finite()) || p.w < 160.0 || p.h < 100.0 {
        return None;
    }
    let size = match remember {
        Remember::All => size(px(p.w), px(p.h)),
        Remember::Place => default.size,
    };
    let b = if positions {
        let b = Bounds::new(point(px(p.x), px(p.y)), size);
        if !visible(b, screens) {
            return None;
        }
        onto_screen(b, screens)
    } else {
        // The compositor picks the output, so fit the screen the window would open on
        // (where its own place is, else the largest): a size left on a bigger monitor
        // that is gone would otherwise put its title bar buttons out of reach.
        let area = |s: &Bounds<Pixels>| f32::from(s.size.width) * f32::from(s.size.height);
        let screen = screens.iter().find(|s| s.contains(&default.center())).or_else(|| screens.iter().max_by(|a, c| area(a).total_cmp(&area(c))));
        let size = match screen {
            Some(s) => gpui::size(size.width.min(s.size.width), size.height.min(s.size.height)),
            None => size,
        };
        Bounds::centered_at(default.center(), size)
    };
    Some(match (remember, p.state) {
        (Remember::All, State::Maximized) => WindowBounds::Maximized(b),
        (Remember::All, State::Fullscreen) => WindowBounds::Fullscreen(b),
        _ => WindowBounds::Windowed(b),
    })
}

/// What to bring back of a window that would get `remember` back, and whether its place is
/// part of it, by the settings for sizes and positions; `None`: nothing.
fn wanted(remember: Remember, sizes: bool, positions: bool, positions_work: bool) -> Option<(Remember, bool)> {
    match (sizes, positions) {
        (true, true) => Some((remember, positions_work)),
        (true, false) => (remember == Remember::All).then_some((remember, false)),
        (false, true) => positions_work.then_some((Remember::Place, true)),
        (false, false) => None,
    }
}

/// The bounds a window named `title` opens with: where it was left, else `opts`'s own.
pub fn apply(title: &str, remember: Remember, opts: &mut gpui::WindowOptions, cx: &App) -> bool {
    let Some(WindowBounds::Windowed(default)) = opts.window_bounds else { return false };
    let screens: Vec<_> = cx.displays().iter().map(|d| d.bounds()).collect();
    let g = &crate::state::AppState::config(cx).general;
    follow(title, g.remember_window_position);
    let Some((remember, positions)) = wanted(remember, g.remember_window_size, g.remember_window_position, positions_work()) else { return false };
    let saved = with(|m| m.get(&key(title)).copied());
    match restored(saved, default, remember, &screens, positions) {
        Some(b) => {
            log::debug!("window \"{}\" opens where it was left: {b:?}", key(title));
            opts.window_bounds = Some(b);
            true
        }
        None => false,
    }
}

/// Whether windows titled `title` open where they were left, for those KWin places. The
/// windows opened through [`apply`] do.
pub fn follow(title: &str, on: bool) {
    let mut f = FOLLOWED.lock().unwrap_or_else(|e| e.into_inner());
    if on {
        f.insert(key(title));
    } else {
        f.remove(&key(title));
    }
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn followed(key: &str) -> bool {
    FOLLOWED.lock().unwrap_or_else(|e| e.into_inner()).contains(key)
}

/// Where KWin puts the new window titled `title`, whose frame has `size`: where the last
/// one was left, if that is still on one of the `screens`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn place_for(title: &str, size: gpui::Size<Pixels>, screens: &[Bounds<Pixels>]) -> Option<gpui::Point<Pixels>> {
    let key = key(title);
    if !followed(&key) {
        return None;
    }
    let p = with(|m| m.get(&key).copied()).filter(|p| p.placed && p.x.is_finite() && p.y.is_finite())?;
    let b = Bounds::new(point(px(p.x), px(p.y)), size);
    visible(b, screens).then(|| onto_screen(b, screens).origin)
}

/// KWin says the window titled `title` was left at `frame`. `inner`: its size without the
/// title bar; `filled`: it is maximized or full screen, where only its monitor counts.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn left_at(title: &str, frame: Bounds<Pixels>, inner: gpui::Size<Pixels>, filled: bool, screens: &[Bounds<Pixels>]) {
    let key = key(title);
    if !followed(&key) {
        return;
    }
    let changed = with(|m| {
        let old = m.get(&key).copied();
        let Some(p) = moved(old, frame, inner, filled, screens) else { return false };
        m.insert(key, p);
        old != Some(p)
    });
    if changed {
        save_soon();
    }
}

/// `old` with the place KWin reported, see [`left_at`]. `None`: nothing to remember.
fn moved(old: Option<Placement>, frame: Bounds<Pixels>, inner: gpui::Size<Pixels>, filled: bool, screens: &[Bounds<Pixels>]) -> Option<Placement> {
    let (x, y, w, h) = (f32::from(frame.origin.x), f32::from(frame.origin.y), f32::from(inner.width), f32::from(inner.height));
    if !(x.is_finite() && y.is_finite() && w >= 160.0 && h >= 100.0) {
        return None;
    }
    if !filled {
        // The size and state are the window's own to note; until it did, they are these.
        return Some(match old {
            Some(p) => Placement { x, y, placed: true, ..p },
            None => Placement { x, y, w, h, state: State::Normal, placed: true },
        });
    }
    // Filling a screen: keep the place it has otherwise, unless it fills another one now.
    let p = old?;
    let screen = screens.iter().find(|s| s.contains(&frame.center()))?;
    let at = point(px(p.x), px(p.y));
    if p.placed && screen.contains(&at) {
        return Some(p);
    }
    let centered = Bounds::centered_at(screen.center(), size(px(p.w).min(screen.size.width), px(p.h).min(screen.size.height)));
    Some(Placement { x: f32::from(centered.origin.x), y: f32::from(centered.origin.y), placed: true, ..p })
}

/// Note where `window` is now (called whenever it moves, resizes, maximizes or goes full
/// screen); written to disk once it has been still for a moment.
pub fn note(title: &str, window: &Window, cx: &App) {
    let (b, state) = match window.window_bounds() {
        WindowBounds::Windowed(b) => (b, State::Normal),
        WindowBounds::Maximized(b) => (b, State::Maximized),
        WindowBounds::Fullscreen(b) => (b, State::Fullscreen),
    };
    let mut p = Placement { x: f32::from(b.origin.x), y: f32::from(b.origin.y), w: f32::from(b.size.width), h: f32::from(b.size.height), state, placed: false };
    if p.w < 160.0 || p.h < 100.0 {
        return;
    }
    let positions = positions_work();
    let same = with(|m| {
        let old = m.get(&key(title)).copied();
        if !positions && let Some(old) = old {
            // The place is KWin's to tell.
            (p.x, p.y, p.placed) = (old.x, old.y, old.placed);
        }
        m.insert(key(title), p);
        old == Some(p)
    });
    if same {
        return;
    }
    let n = CHANGES.fetch_add(1, Ordering::SeqCst) + 1;
    let timer = cx.background_executor().timer(std::time::Duration::from_millis(700));
    cx.background_executor()
        .spawn(async move {
            timer.await;
            if CHANGES.load(Ordering::SeqCst) == n {
                save();
            }
        })
        .detach();
}

/// [`save`] once nothing changed for a moment, from any thread.
fn save_soon() {
    let n = CHANGES.fetch_add(1, Ordering::SeqCst) + 1;
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(700));
        if CHANGES.load(Ordering::SeqCst) == n {
            save();
        }
    });
}

/// Write the places now (also when quitting).
pub fn save() {
    let Some((json, count)) = with(|m| serde_json::to_vec_pretty(m).ok().map(|j| (j, m.len()))) else { return };
    let p = path();
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Err(e) = captare_core::fsutil::atomic_write(&p, &json, 0o600) {
        log::warn!("cannot save where the windows are: {e}");
    } else {
        log::debug!("saved where {count} windows are");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
    }

    #[test]
    fn sizes_and_places_are_brought_back_as_set() {
        use Remember::{All, Place};
        assert_eq!((wanted(All, true, true, true), wanted(Place, true, true, true)), (Some((All, true)), Some((Place, true))));
        // Wayland: as before.
        assert_eq!(wanted(All, true, true, false), Some((All, false)));
        assert_eq!((wanted(All, true, false, true), wanted(Place, true, false, true)), (Some((All, false)), None));
        assert_eq!((wanted(All, false, true, true), wanted(All, false, true, false)), (Some((Place, true)), None));
        assert_eq!(wanted(All, false, false, true), None);
    }

    #[test]
    fn keys_leave_out_what_changes() {
        assert_eq!(key("History - Captare"), "History");
        assert_eq!(key("Image Effects: Showcase - Captare"), "Image Effects");
        assert_eq!(key("Captare"), "Captare");
    }

    #[test]
    fn windows_come_back_where_they_were_if_that_is_on_a_screen() {
        let screens = [b(0.0, 0.0, 1920.0, 1040.0), b(1920.0, 0.0, 2560.0, 1400.0)];
        let default = b(400.0, 200.0, 1100.0, 720.0);
        let p = |x, y, state| Some(Placement { x, y, w: 960.0, h: 1040.0, state, placed: false });
        // Half the screen, on either monitor; maximized ones keep their normal size.
        assert_eq!(restored(p(960.0, 0.0, State::Normal), default, Remember::All, &screens, true), Some(WindowBounds::Windowed(b(960.0, 0.0, 960.0, 1040.0))));
        assert_eq!(restored(p(2000.0, 10.0, State::Maximized), default, Remember::All, &screens, true), Some(WindowBounds::Maximized(b(2000.0, 10.0, 960.0, 1040.0))));
        assert_eq!(restored(p(0.0, 0.0, State::Fullscreen), default, Remember::All, &screens, true), Some(WindowBounds::Fullscreen(b(0.0, 0.0, 960.0, 1040.0))));
        // A monitor that is gone, or only a sliver left on one: the window's own place.
        assert_eq!(restored(p(5000.0, 0.0, State::Normal), default, Remember::All, &screens, true), None);
        assert_eq!(restored(p(1850.0, -1000.0, State::Normal), default, Remember::All, &screens[..1], true), None);
        assert_eq!(restored(None, default, Remember::All, &screens, true), None);
        // Questions keep their size and state; without positions the size still counts.
        assert_eq!(restored(p(100.0, 50.0, State::Maximized), default, Remember::Place, &screens, true), Some(WindowBounds::Windowed(b(100.0, 50.0, 1100.0, 720.0))));
        assert_eq!(restored(p(100.0, 50.0, State::Normal), default, Remember::All, &[], false), Some(WindowBounds::Windowed(Bounds::centered_at(default.center(), size(px(960.0), px(1040.0))))));
        // Left bigger than the screen it is on now: brought onto it, whole.
        let big = Some(Placement { x: 100.0, y: 100.0, w: 2400.0, h: 1500.0, state: State::Normal, placed: false });
        assert_eq!(restored(big, default, Remember::All, &screens[..1], true), Some(WindowBounds::Windowed(b(0.0, 0.0, 1920.0, 1040.0))));
        // Spread over both monitors on purpose: left alone.
        let spread = Some(Placement { x: 1500.0, y: 100.0, w: 1000.0, h: 800.0, state: State::Normal, placed: false });
        assert_eq!(restored(spread, default, Remember::All, &screens, true), Some(WindowBounds::Windowed(b(1500.0, 100.0, 1000.0, 800.0))));
        // Hanging off the bottom: pulled up.
        assert_eq!(restored(p(100.0, 500.0, State::Normal), default, Remember::All, &screens, true), Some(WindowBounds::Windowed(b(100.0, 0.0, 960.0, 1040.0))));
        // Without positions (Wayland) a size left on a bigger monitor still fits this one.
        let big = Some(Placement { x: 0.0, y: 0.0, w: 2400.0, h: 1500.0, state: State::Normal, placed: false });
        assert_eq!(restored(big, default, Remember::All, &screens[..1], false), Some(WindowBounds::Windowed(Bounds::centered_at(default.center(), size(px(1920.0), px(1040.0))))));
        assert_eq!(restored(Some(Placement { x: 0.0, y: 0.0, w: f32::NAN, h: 10.0, state: State::Normal, placed: false }), default, Remember::All, &screens, true), None);
    }

    /// Wayland on KDE: KWin tells and sets the place, the window knows only its size.
    #[test]
    fn kwin_places_windows_where_they_were_left() {
        let screens = [b(0.0, 0.0, 1536.0, 864.0), b(1536.0, 0.0, 1920.0, 1080.0)];
        let inner = size(px(1100.0), px(700.0));
        let p = Placement { x: 0.0, y: 0.0, w: 1100.0, h: 700.0, state: State::Normal, placed: false };
        // Moved before the window noted anything itself, and after.
        let want = Placement { x: 40.0, y: 60.0, placed: true, ..p };
        assert_eq!(moved(None, b(40.0, 60.0, 1100.0, 730.0), inner, false, &screens), Some(want));
        assert_eq!(moved(Some(p), b(40.0, 60.0, 900.0, 630.0), size(px(900.0), px(600.0)), false, &screens), Some(want));
        // Maximized on the same monitor the place stays; on the other one it moves there.
        let max = Placement { state: State::Maximized, ..want };
        assert_eq!(moved(Some(max), screens[0], screens[0].size, true, &screens), Some(max));
        assert_eq!(moved(Some(max), screens[1], screens[1].size, true, &screens), Some(Placement { x: 1946.0, y: 190.0, ..max }));
        assert_eq!(moved(None, screens[0], screens[0].size, true, &screens), None);

        // Asked for again: only followed windows, only places on a screen.
        let title = "Kwin Test - Captare";
        let frame = size(px(1100.0), px(730.0));
        with(|m| m.insert(key(title), want));
        assert_eq!(place_for(title, frame, &screens), None);
        follow(title, true);
        assert_eq!(place_for(title, frame, &screens), Some(point(px(40.0), px(60.0))));
        with(|m| m.insert(key(title), Placement { x: 1000.0, y: 400.0, ..want }));
        assert_eq!(place_for(title, frame, &screens[..1]), Some(point(px(436.0), px(134.0))), "brought onto the screen");
        with(|m| m.insert(key(title), Placement { x: 5000.0, ..want }));
        assert_eq!(place_for(title, frame, &screens), None);
        // Places written by older versions were never real on Wayland.
        with(|m| m.insert(key(title), p));
        assert_eq!(place_for(title, frame, &screens), None);
        follow(title, false);
        with(|m| m.remove(&key(title)));
        let old: Placement = serde_json::from_str(r#"{"x":1,"y":2,"w":3,"h":4,"state":"normal"}"#).unwrap();
        assert!(!old.placed);
    }
}
