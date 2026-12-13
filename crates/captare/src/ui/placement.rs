//! Every window opens where it was last left: its place, its size and whether it was
//! maximized or full screen. Kept in `windows.json` beside the history, per window.

use std::collections::BTreeMap;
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
}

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

/// Positions mean nothing on Wayland: the compositor places windows itself.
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

/// The bounds a window named `title` opens with: where it was left, else `opts`'s own.
pub fn apply(title: &str, remember: Remember, opts: &mut gpui::WindowOptions, cx: &App) -> bool {
    let Some(WindowBounds::Windowed(default)) = opts.window_bounds else { return false };
    let screens: Vec<_> = cx.displays().iter().map(|d| d.bounds()).collect();
    let saved = with(|m| m.get(&key(title)).copied());
    match restored(saved, default, remember, &screens, positions_work()) {
        Some(b) => {
            log::debug!("window \"{}\" opens where it was left: {b:?}", key(title));
            opts.window_bounds = Some(b);
            true
        }
        None => false,
    }
}

/// Note where `window` is now (called whenever it moves, resizes, maximizes or goes full
/// screen); written to disk once it has been still for a moment.
pub fn note(title: &str, window: &Window, cx: &App) {
    let (b, state) = match window.window_bounds() {
        WindowBounds::Windowed(b) => (b, State::Normal),
        WindowBounds::Maximized(b) => (b, State::Maximized),
        WindowBounds::Fullscreen(b) => (b, State::Fullscreen),
    };
    let p = Placement { x: f32::from(b.origin.x), y: f32::from(b.origin.y), w: f32::from(b.size.width), h: f32::from(b.size.height), state };
    if p.w < 160.0 || p.h < 100.0 || with(|m| m.insert(key(title), p)) == Some(p) {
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
    fn keys_leave_out_what_changes() {
        assert_eq!(key("History - Captare"), "History");
        assert_eq!(key("Image Effects: Showcase - Captare"), "Image Effects");
        assert_eq!(key("Captare"), "Captare");
    }

    #[test]
    fn windows_come_back_where_they_were_if_that_is_on_a_screen() {
        let screens = [b(0.0, 0.0, 1920.0, 1040.0), b(1920.0, 0.0, 2560.0, 1400.0)];
        let default = b(400.0, 200.0, 1100.0, 720.0);
        let p = |x, y, state| Some(Placement { x, y, w: 960.0, h: 1040.0, state });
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
        let big = Some(Placement { x: 100.0, y: 100.0, w: 2400.0, h: 1500.0, state: State::Normal });
        assert_eq!(restored(big, default, Remember::All, &screens[..1], true), Some(WindowBounds::Windowed(b(0.0, 0.0, 1920.0, 1040.0))));
        // Spread over both monitors on purpose: left alone.
        let spread = Some(Placement { x: 1500.0, y: 100.0, w: 1000.0, h: 800.0, state: State::Normal });
        assert_eq!(restored(spread, default, Remember::All, &screens, true), Some(WindowBounds::Windowed(b(1500.0, 100.0, 1000.0, 800.0))));
        // Hanging off the bottom: pulled up.
        assert_eq!(restored(p(100.0, 500.0, State::Normal), default, Remember::All, &screens, true), Some(WindowBounds::Windowed(b(100.0, 0.0, 960.0, 1040.0))));
        // Without positions (Wayland) a size left on a bigger monitor still fits this one.
        let big = Some(Placement { x: 0.0, y: 0.0, w: 2400.0, h: 1500.0, state: State::Normal });
        assert_eq!(restored(big, default, Remember::All, &screens[..1], false), Some(WindowBounds::Windowed(Bounds::centered_at(default.center(), size(px(1920.0), px(1040.0))))));
        assert_eq!(restored(Some(Placement { x: 0.0, y: 0.0, w: f32::NAN, h: 10.0, state: State::Normal }), default, Remember::All, &screens, true), None);
    }
}
