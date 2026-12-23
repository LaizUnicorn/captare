//! Shared window construction: every decorated Captare window uses the same app id,
//! icon and title format.

use crate::ui::placement::Remember;
use gpui::{App, Bounds, Pixels, SharedString, WindowBounds, WindowOptions, point, px, size};

/// Bring an open window to the front. On Wayland a background app may only raise its
/// window with an activation token from the desktop (tray click, shortcut, launcher);
/// without one the compositor just marks it as wanting attention.
pub fn raise(window: &mut gpui::Window) {
    #[cfg(target_os = "linux")]
    if let Some(token) = captare_capture::hotkeys::take_activation_token()
        && window.activate_with_token(&token)
    {
        return;
    }
    window.activate();
}

/// `"{title} - Captare"`, the title of every secondary window.
pub fn title(name: &str) -> String {
    format!("{name} - Captare")
}

/// Monitor layout from the capture backend (true logical sizes). gpui's
/// own were wrong with fractional scaling, which made windows taller than the screen.
static LAYOUT: std::sync::RwLock<Option<captare_core::geometry::Layout>> = std::sync::RwLock::new(None);

/// Remember the monitor layout (fetched at startup and whenever a capture reads it).
pub fn remember_layout(layout: &captare_core::geometry::Layout) {
    if !layout.monitors.is_empty()
        && let Ok(mut l) = LAYOUT.write()
    {
        *l = Some(layout.clone());
    }
}

/// The remembered monitor layout, in the capture backend's order (the order
/// `CaptureKind::Monitor(i)` indexes).
pub fn known_layout() -> Option<captare_core::geometry::Layout> {
    LAYOUT.read().ok().and_then(|l| l.clone())
}

/// Where `r` (global logical) is for a window on monitor `m`, in gpui's units.
pub fn window_area(m: &captare_core::Monitor, r: captare_core::Rect) -> Bounds<Pixels> {
    let f = |v: i32| px((f64::from(v) / m.units_per_window_px()) as f32);
    Bounds::new(point(f(r.x), f(r.y)), size(f(r.w), f(r.h)))
}

/// The bounds of a window covering monitor `m`.
pub fn monitor_area(m: &captare_core::Monitor) -> Bounds<Pixels> {
    window_area(m, m.logical)
}

/// The kind of the small borderless windows the user moves (pins, the ruler). On X11 a
/// pop-up isn't the window manager's, so it could be neither moved nor resized: there they
/// are floating windows, which our copy of the backend keeps above the others.
pub fn tool_kind() -> gpui::WindowKind {
    #[cfg(target_os = "linux")]
    if captare_capture::session_kind() == captare_capture::SessionKind::X11 {
        return gpui::WindowKind::Floating;
    }
    gpui::WindowKind::PopUp
}

/// The primary monitor's area in logical pixels.
pub fn primary_area(cx: &App) -> Option<Bounds<Pixels>> {
    let from_layout = LAYOUT.read().ok().and_then(|l| {
        let l = l.as_ref()?;
        let m = l.monitors.iter().find(|m| m.primary).or(l.monitors.first())?;
        Some(monitor_area(m))
    });
    from_layout.or_else(|| cx.primary_display().map(|d| d.bounds()))
}

/// A `w`×`h` window centred on the primary display (shrunk to fit it), or at `fallback`
/// when there is none.
pub fn centered_bounds(w: f32, h: f32, fallback: (f32, f32), cx: &App) -> Bounds<Pixels> {
    match primary_area(cx) {
        Some(area) => {
            let (aw, ah) = (f32::from(area.size.width), f32::from(area.size.height));
            let (w, h) = (w.min(aw * 0.94), h.min(ah * 0.9));
            Bounds::centered_at(area.center(), size(px(w), px(h)))
        }
        None => Bounds::new(point(px(fallback.0), px(fallback.1)), size(px(w), px(h))),
    }
}

/// From the window's top to the bottom of its screen, or to the taskbar where that is known.
pub fn room_below(window: &gpui::Window, cx: &App) -> Option<Pixels> {
    let at = window.bounds();
    #[cfg(windows)]
    {
        let middle = point(at.center().x, at.top());
        let areas = captare_capture::work_areas().into_iter().map(|a| window_area(&a.monitor, a.area));
        if let Some(area) = areas.into_iter().find(|a| a.contains(&middle)) {
            return Some(area.bottom() - at.top());
        }
    }
    window.display(cx).map(|d| d.bounds().bottom() - at.top())
}

/// Options for a normal decorated, focused window with the Captare app id and icon.
pub fn app_window_options(title: impl Into<SharedString>, bounds: Bounds<Pixels>, min: (f32, f32)) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        // Windows: no system caption; Captare draws the title bar (see `csd`).
        titlebar: Some(gpui::TitlebarOptions { title: Some(title.into()), appears_transparent: crate::ui::csd::hides_system_title_bar(), ..Default::default() }),
        app_id: Some(captare_core::APP_ID.to_string()),
        icon: crate::icon::window_icon(),
        window_min_size: Some(size(px(min.0), px(min.1))),
        // Client-side only where the compositor draws none (see `csd`).
        window_decorations: Some(crate::ui::csd::requested()),
        focus: true,
        show: true,
        ..Default::default()
    }
}

/// Standard tool window titled `"{name} - Captare"`, `w`×`h`, centred on the primary
/// display (at 120,120 without one).
pub fn tool_window_options(name: &str, w: f32, h: f32, min: (f32, f32), cx: &App) -> WindowOptions {
    app_window_options(title(name), centered_bounds(w, h, (120.0, 120.0), cx), min)
}

/// `cx.open_window` for a decorated window: also remembers its title for the title bar
/// drawn when the compositor leaves decorations to the client (see `csd::frame`).
pub fn open<V: 'static + gpui::Render>(
    cx: &mut App,
    opts: WindowOptions,
    build: impl FnOnce(&mut gpui::Window, &mut App) -> gpui::Entity<V>,
) -> anyhow::Result<gpui::WindowHandle<V>> {
    open_with(cx, opts, true, Some(Remember::All), |w, cx, _| build(w, cx))
}

/// [`open`] for a question: it opens where the last one like it was left, at the size its
/// text needs.
pub fn open_dialog<V: 'static + gpui::Render>(
    cx: &mut App,
    opts: WindowOptions,
    build: impl FnOnce(&mut gpui::Window, &mut App) -> gpui::Entity<V>,
) -> anyhow::Result<gpui::WindowHandle<V>> {
    open_with(cx, opts, true, Some(Remember::Place), |w, cx, _| build(w, cx))
}

/// [`open`] for a question that comes back where the last one like it was left and at the
/// size it was left. `build` learns whether it was (`false` the first time: the window may
/// then fit itself to its text).
pub fn open_remembered_dialog<V: 'static + gpui::Render>(
    cx: &mut App,
    opts: WindowOptions,
    build: impl FnOnce(&mut gpui::Window, &mut App, bool) -> gpui::Entity<V>,
) -> anyhow::Result<gpui::WindowHandle<V>> {
    open_with(cx, opts, true, Some(Remember::All), build)
}

/// [`open`] for a window that merges the window buttons into its own top bar
/// (`csd::bare`): no extra room for a title bar.
/// `build` learns whether the window opens where it was left (`false` the first time: it may
/// then fit itself to its content).
pub fn open_bare<V: 'static + gpui::Render>(
    cx: &mut App,
    opts: WindowOptions,
    build: impl FnOnce(&mut gpui::Window, &mut App, bool) -> gpui::Entity<V>,
) -> anyhow::Result<gpui::WindowHandle<V>> {
    open_with(cx, opts, false, Some(Remember::All), build)
}

/// [`open_bare`] for a window that places itself (the editor has its own setting for it).
pub fn open_bare_unremembered<V: 'static + gpui::Render>(
    cx: &mut App,
    opts: WindowOptions,
    build: impl FnOnce(&mut gpui::Window, &mut App) -> gpui::Entity<V>,
) -> anyhow::Result<gpui::WindowHandle<V>> {
    open_with(cx, opts, false, None, |w, cx, _| build(w, cx))
}

fn open_with<V: 'static + gpui::Render>(
    cx: &mut App,
    mut opts: WindowOptions,
    title_bar: bool,
    remember: Option<Remember>,
    build: impl FnOnce(&mut gpui::Window, &mut App, bool) -> gpui::Entity<V>,
) -> anyhow::Result<gpui::WindowHandle<V>> {
    let title = opts.titlebar.as_ref().and_then(|t| t.title.clone()).unwrap_or_default();
    log::info!("{}window opened: {title}", crate::trail::current());
    // Room for the title bar Captare draws where the compositor draws none.
    let grown = title_bar && (crate::ui::csd::seen_client() || crate::ui::csd::hides_system_title_bar());
    if grown && let Some(WindowBounds::Windowed(b)) = &mut opts.window_bounds {
        b.size.height += px(crate::ui::csd::BAR_H);
    }
    // Where it was left (saved with the title bar already in its size).
    let restored = remember.is_some_and(|r| crate::ui::placement::apply(&title, r, &mut opts, cx));
    log::debug!("{}window \"{title}\" opens", crate::trail::current());
    cx.open_window(opts, move |window, cx| {
        let key = title.to_string();
        crate::ui::csd::register(window, title, grown, cx);
        // Any window may be the only open one when the system switches to dark or light.
        crate::theme::Theme::follow_system(window.appearance(), cx);
        window.observe_window_appearance(|window, cx| crate::theme::Theme::follow_system(window.appearance(), cx)).detach();
        let view = build(window, cx, restored);
        if remember.is_some() {
            view.update(cx, |_, cx| cx.observe_window_bounds(window, move |_, window, cx| crate::ui::placement::note(&key, window, cx)).detach());
        }
        view
    })
}

/// When the last command was dispatched, for the "first frame after N ms" timing log
/// (`RUST_LOG=captare::timing=debug`).
static COMMAND_AT: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);

/// Remember when a command started (called by the command dispatcher).
pub fn mark_command() {
    if let Ok(mut t) = COMMAND_AT.lock() {
        *t = Some(std::time::Instant::now());
    }
}

/// Log how long after the last command `name`'s first frame was drawn.
pub fn trace_first_frame(name: &'static str, window: &gpui::Window) {
    if !log::log_enabled!(target: "captare::timing", log::Level::Debug) {
        return;
    }
    let opened = std::time::Instant::now();
    window.on_next_frame(move |_, _| {
        let since_cmd = COMMAND_AT.lock().ok().and_then(|t| *t).map(|t| t.elapsed().as_secs_f64() * 1000.0);
        log::debug!(
            target: "captare::timing",
            "{name}: first frame {:.1} ms after open_window, {} after the command",
            opened.elapsed().as_secs_f64() * 1000.0,
            since_cmd.map(|m| format!("{m:.1} ms")).unwrap_or_else(|| "?".into())
        );
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn titles_use_a_plain_hyphen() {
        assert_eq!(super::title("Hash Checker"), "Hash Checker - Captare");
    }
}
