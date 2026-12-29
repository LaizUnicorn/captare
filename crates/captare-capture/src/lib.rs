//! Platform integration for Captare: screen/window capture, recording, global hotkeys,
//! clipboard, desktop portals (dialogs, open URI) and notifications.
//!
//! All APIs are blocking; callers run them on background threads.
//!
//! Backends:
//! * **Linux / Wayland** - KWin `ScreenShot2` (KDE), `wlr-screencopy` (Sway, Hyprland,
//!   Wayfire, labwc, niri, …), `ext-image-copy-capture` (COSMIC, newer wlroots), GNOME
//!   Shell screenshot, `xdg-desktop-portal` fallback. Monitor layout via `xdg-output`.
//!   Window lists from KWin scripts or compositor IPC (Hyprland, sway, niri, Wayfire),
//!   else foreign-toplevel names. See [`desktop`] and `docs/desktops.md`.
//! * **Linux / X11** - core `GetImage` + RandR + EWMH.
//! * **Windows** - GDI `BitBlt` per monitor at physical resolution, per-monitor-v2 DPI.
//! * **macOS** - CoreGraphics display/window images.

use anyhow::Result;
use captare_core::config::CaptureBackend;
use captare_core::{Layout, Monitor, Rect};
use image::RgbaImage;

mod stitch;
pub mod cursor_layer;
pub use cursor_layer::CursorLayer;
pub use stitch::{stitch, stitch_all, split_workspace_image};

pub mod clipboard;
pub mod desktop;
#[cfg(target_os = "linux")]
pub mod file_manager;
pub mod hotkeys;
pub mod notify;
pub mod portal;
pub mod print;
pub mod record;
pub mod services;
pub mod shell;
pub mod taskbar;
pub mod trash;
pub mod webcam;
mod util;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod win;

pub use desktop::{Desktop, OverlaySurface, SessionKind, WaylandGlobals, WindowSource};
#[cfg(unix)]
pub use util::WakePipe;
#[cfg(windows)]
pub use win::{
    WorkArea, activate_window, animations_enabled, cursor_logical, exclude_from_capture, force_foreground, foreground_window, frameless_window, fullscreen_in_front, is_elevated, key_for_symbol, light_taskbar, logical_unit, passive_frame, passive_overlay, pressed_special_key, print_file, raise_overlay, move_and_size, run_elevated, scroll_area, set_frame_interactive, set_frame_rect, set_topmost, toast_window,
    mark_mouse, marking_mouse, set_above, set_borderless, window_frame, window_parts, window_with_alpha, work_areas,
};

#[cfg(not(windows))]
pub fn set_frame_rect(_hwnd: isize, _region: captare_core::Rect, _border: f32) {}

#[cfg(not(windows))]
pub fn set_frame_interactive(_hwnd: isize, _interactive: bool) {}

/// Pointer position in global logical coordinates, where the desktop tells it (KDE,
/// Hyprland, X11); may block for a moment (a KWin script on KDE).
#[cfg(target_os = "linux")]
pub fn cursor_logical() -> Option<(i32, i32)> {
    linux::cursor()
}

#[cfg(target_os = "macos")]
pub fn cursor_logical() -> Option<(i32, i32)> {
    macos::cursor()
}

/// Captare's logical unit in pixels, where it can change while the pixels stay (Windows).
#[cfg(not(windows))]
pub fn logical_unit() -> f64 {
    1.0
}

/// Whether [`scroll_area`] can scroll other programs here (Windows only for now: the
/// scrolling capture otherwise waits for the user to scroll).
pub fn can_auto_scroll() -> bool {
    cfg!(windows)
}

#[cfg(not(windows))]
pub fn scroll_area(_area: captare_core::Rect, _notches: i32, _with: ScrollMethod) -> anyhow::Result<()> {
    anyhow::bail!("automatic scrolling is not available on this system")
}

/// What the mouse highlighter ([`mark_mouse`]) shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MouseMarks {
    /// Growing rings, not dots.
    pub rings: bool,
    /// The colors of the left, right and middle button; `None`: not shown.
    pub buttons: [Option<[u8; 3]>; 3],
    /// Always a spot of this color under the pointer.
    pub spot: Option<[u8; 3]>,
    /// The width, in unscaled pixels.
    pub size: u32,
    /// How long a mark stays after the button is let go.
    pub millis: u32,
}

/// Turn Captare's own mouse highlighter on, change it, or turn it off (Windows; KDE Plasma has
/// effects of its own).
#[cfg(not(windows))]
pub fn mark_mouse(_marks: Option<MouseMarks>) -> anyhow::Result<()> {
    anyhow::bail!("not available on this system")
}

#[cfg(not(windows))]
pub fn marking_mouse() -> bool {
    false
}

/// Whether the border was taken off the window `id`, and whether it is kept above the others.
#[cfg(not(windows))]
pub fn window_frame(_id: &str) -> Option<(bool, bool)> {
    None
}

#[cfg(not(windows))]
pub fn set_borderless(_id: &str, _on: bool, _keep_taskbar: bool) -> anyhow::Result<()> {
    anyhow::bail!("not available on this system")
}

#[cfg(not(windows))]
pub fn set_above(_id: &str, _on: bool) -> anyhow::Result<()> {
    anyhow::bail!("not available on this system")
}

/// See the Windows version.
#[cfg(not(windows))]
pub fn window_with_alpha(_id: &str, _picture: &RgbaImage, _shadow: bool) -> Option<RgbaImage> {
    None
}

/// How [`scroll_area`] scrolls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollMethod {
    /// Wheel messages to the window; the pointer stays where it is.
    Wheel,
    /// The system wheel, with the pointer over the area.
    RealWheel,
    /// Scroll bar messages to the window.
    ScrollBar,
    /// Keys, to the window under the area once it has the focus.
    ArrowDown,
    PageDown,
}

/// The parts of the window `id` ([`WindowInfo::id`]) a selection can snap to, the smallest
/// first, in global logical coordinates: its child windows, and with `controls` what the program
/// tells about its buttons, lists and so on. Can take a while: programs that don't answer are
/// given up after two seconds.
#[cfg(not(windows))]
pub fn window_parts(_id: &str, _controls: bool) -> Vec<captare_core::Rect> {
    Vec::new()
}

/// The topmost window of `list` whose title or program contains `text`, whatever the case.
fn named<'a>(list: &'a [WindowInfo], text: &str) -> Option<&'a WindowInfo> {
    let text = text.trim().to_lowercase();
    let has = |s: &str| s.to_lowercase().contains(&text);
    if text.is_empty() {
        return None;
    }
    let own = std::process::id();
    let whole = || list.iter().filter(|w| !w.part && w.pid != Some(own));
    whole().find(|w| has(&w.title)).or_else(|| whole().find(|w| has(&w.app_id)))
}

fn env_var(k: &str) -> Option<String> {
    std::env::var(k).ok()
}

/// The kind of graphical session this process runs in.
pub fn session_kind() -> SessionKind {
    #[cfg(windows)]
    {
        SessionKind::Windows
    }
    #[cfg(target_os = "macos")]
    {
        SessionKind::MacOs
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        desktop::detect_session(&env_var)
    }
}

/// The Wayland globals the compositor advertises (probed once, with a timeout; empty
/// outside Wayland or when the probe fails).
pub fn wayland_globals() -> &'static WaylandGlobals {
    static G: std::sync::OnceLock<WaylandGlobals> = std::sync::OnceLock::new();
    G.get_or_init(|| {
        #[cfg(target_os = "linux")]
        if session_kind() == SessionKind::Wayland {
            return match linux::wayland::probe_globals() {
                Ok(g) => g,
                Err(e) => {
                    log::warn!("could not list the Wayland globals: {e:#}");
                    WaylandGlobals::default()
                }
            };
        }
        WaylandGlobals::default()
    })
}

/// Best guess of the desktop environment / compositor (cached).
pub fn desktop() -> Desktop {
    static D: std::sync::OnceLock<Desktop> = std::sync::OnceLock::new();
    *D.get_or_init(|| {
        let session = session_kind();
        let g = (session == SessionKind::Wayland).then(wayland_globals);
        let d = desktop::detect_desktop(session, &env_var, g);
        log::debug!("desktop: {} ({session:?} session)", d.name());
        d
    })
}

/// Where window lists come from on this desktop.
pub fn window_source() -> WindowSource {
    let source = desktop::window_source(session_kind(), desktop(), &env_var, wayland_globals());
    static LOGGED: std::sync::Once = std::sync::Once::new();
    LOGGED.call_once(|| log::debug!("window lists come from {source:?}"));
    source
}

/// How the capture overlay is shown (layer-shell, fullscreen toplevel, X11 popup).
pub fn overlay_surface() -> OverlaySurface {
    let surface = desktop::overlay_surface(session_kind(), wayland_globals(), std::env::var("CAPTARE_OVERLAY").ok().as_deref());
    static LOGGED: std::sync::Once = std::sync::Once::new();
    LOGGED.call_once(|| log::debug!("the capture overlay is shown as {surface:?}"));
    surface
}

/// Whether the compositor offers `zwlr_layer_shell_v1` (Wayland only).
pub fn has_layer_shell() -> bool {
    overlay_surface() == OverlaySurface::LayerShell
}

/// The layer-shell namespace for one of Captare's own surfaces. KWin reads a window type out of
/// it, and plays its opening and closing animation (the window grows and shrinks) on every type
/// it doesn't know: "utility" is the one that just appears.
#[cfg(target_os = "linux")]
pub fn layer_namespace(name: &str) -> String {
    if desktop() == Desktop::Kde { "utility".into() } else { name.into() }
}

/// Whether the desktop can leave Captare's own windows out of recordings of the screen (KDE
/// Plasma 6.6 and later, on Wayland). Asks KWin: not for the UI thread.
#[cfg(target_os = "linux")]
pub fn can_hide_from_recording() -> bool {
    if session_kind() != SessionKind::Wayland || desktop() != Desktop::Kde {
        return false;
    }
    linux::kwin::can_hide_windows().unwrap_or_else(|e| {
        log::warn!("KWin didn't say whether it can leave windows out of recordings: {e:#}");
        false
    })
}

/// Leave Captare's windows of these (logical) sizes out of recordings of the screen. False when
/// not all of them are. Not for the UI thread.
#[cfg(target_os = "linux")]
pub fn hide_from_recording(sizes: &[(i32, i32)]) -> bool {
    linux::kwin::hide_from_capture(sizes).unwrap_or_else(|e| {
        log::warn!("KWin can't leave the recording windows out of the video: {e:#}");
        false
    })
}

/// Whether a see-through overlay over the live desktop can be shown. False on X11
/// without a compositing manager, where transparent windows render black.
pub fn supports_transparent_overlay() -> bool {
    static T: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *T.get_or_init(|| match session_kind() {
        #[cfg(target_os = "linux")]
        SessionKind::X11 => {
            let on = linux::x11::compositing_manager_running().unwrap_or(false);
            log::debug!("X11 compositing manager: {}", if on { "running" } else { "none, the overlay can't be see-through" });
            on
        }
        _ => true,
    })
}

/// Capture backends worth offering in Settings on this session.
pub fn relevant_backends() -> Vec<CaptureBackend> {
    desktop::relevant_backends(session_kind(), desktop(), wayland_globals())
}

/// One-line facts about the session for diagnostics (`captare` About page, logs).
pub fn diagnostics() -> Vec<(&'static str, String)> {
    let session = session_kind();
    // Desktop, screenshot chain and window list only mean something on Linux.
    if !cfg!(target_os = "linux") {
        return vec![("Session", format!("{session:?}")), ("Overlay", format!("{:?}", overlay_surface()))];
    }
    let mut v = vec![("Session", format!("{session:?}")), ("Desktop", desktop().name().to_string())];
    if session == SessionKind::Wayland {
        let g = wayland_globals();
        let yes = |b: bool| if b { "yes" } else { "no" };
        v.push(("layer-shell", yes(g.layer_shell).into()));
        v.push(("wlr-screencopy", yes(g.wlr_screencopy).into()));
        v.push(("ext-image-copy-capture", yes(g.ext_image_copy).into()));
        v.push(("foreign-toplevel", if g.wlr_foreign_toplevel { "wlr" } else if g.cosmic_toplevel_info && g.ext_foreign_toplevel_list { "ext + cosmic" } else if g.ext_foreign_toplevel_list { "ext" } else { "no" }.into()));
    }
    let chain = desktop::screenshot_chain(session, desktop(), wayland_globals());
    v.push(("Screenshot chain", chain.iter().map(|b| format!("{b:?}")).collect::<Vec<_>>().join(" → ")));
    v.push(("Window list", format!("{:?}", window_source())));
    v.push(("Overlay", format!("{:?}", overlay_surface())));
    v
}

/// One monitor captured at its native physical resolution.
#[derive(Debug, Clone)]
pub struct MonitorShot {
    pub monitor: Monitor,
    pub image: RgbaImage,
}

pub(crate) fn monitor_not_found(index: usize, count: usize) -> anyhow::Error {
    anyhow::anyhow!("monitor-{index} not found: {count} monitor(s), numbered from 0")
}

/// Combine per-output captures so that one output that fails (a frozen output that never
/// delivers a frame, a refused copy) doesn't fail the whole grab: it is filled with
/// black and logged. Fails only when no output could be captured.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn tolerate_failed_outputs(results: Vec<(Monitor, Result<RgbaImage>)>) -> Result<Vec<MonitorShot>> {
    if results.is_empty() {
        anyhow::bail!("no monitors to capture");
    }
    if results.iter().all(|(_, r)| r.is_err()) {
        let mut errors = results.into_iter().filter_map(|(m, r)| r.err().map(|e| e.context(format!("capturing output {}", m.name))));
        return Err(errors.next().unwrap_or_else(|| anyhow::anyhow!("no output could be captured")));
    }
    Ok(results
        .into_iter()
        .map(|(monitor, r)| {
            let image = r.unwrap_or_else(|e| {
                log::warn!("output {} was not captured (filled with black): {e:#}", monitor.name);
                RgbaImage::from_pixel(monitor.physical_width.max(1), monitor.physical_height.max(1), image::Rgba([0, 0, 0, 255]))
            });
            MonitorShot { monitor, image }
        })
        .collect())
}

#[derive(Debug, Clone, PartialEq)]
pub struct WindowInfo {
    /// Backend specific handle (KWin internal UUID, X11 window id, HWND, CGWindowID).
    pub id: String,
    pub title: String,
    /// Wayland app id / X11 WM_CLASS / process executable name.
    pub app_id: String,
    /// Frame rectangle in global logical coordinates. Empty when the compositor names
    /// the window but does not say where it is (foreign-toplevel lists, niri windows
    /// off screen); such windows are left out of [`Capturer::windows`].
    pub logical: Rect,
    pub pid: Option<u32>,
    pub active: bool,
    /// An area inside the window listed just before it (its client area, without the
    /// title bar), offered by the region overlay for snapping only, as ShareX does; never
    /// a window of its own (window menus and `captare capture window` skip these).
    pub part: bool,
}

#[derive(Debug, Clone)]
pub struct WindowShot {
    pub info: Option<WindowInfo>,
    pub image: RgbaImage,
    /// Physical pixels per logical pixel of the captured image.
    pub scale: f64,
}

/// Internal backend interface.
pub(crate) trait Backend: Send + Sync {
    fn name(&self) -> &'static str;
    fn layout(&self) -> Result<Layout>;
    fn capture_monitors(&self, show_cursor: bool) -> Result<Vec<MonitorShot>>;
    /// One monitor (`index` in layout order, as in `monitor-N`). Backends that capture
    /// per output override it to wait for that output only.
    fn capture_monitor(&self, index: usize, show_cursor: bool) -> Result<MonitorShot> {
        let shots = self.capture_monitors(show_cursor)?;
        let n = shots.len();
        shots.into_iter().nth(index).ok_or_else(|| monitor_not_found(index, n))
    }
    /// Like `capture_monitors`, but leaving Captare's own windows out where the
    /// backend can (KWin); elsewhere the same as `capture_monitors`.
    fn capture_monitors_without_own(&self, show_cursor: bool) -> Result<Vec<MonitorShot>> {
        self.capture_monitors(show_cursor)
    }
    fn capture_active_window(&self, show_cursor: bool, decorations: bool) -> Result<WindowShot>;
    fn capture_window_interactive(&self, show_cursor: bool, decorations: bool) -> Result<WindowShot>;
    /// Include the window's drop shadow in window captures (KWin only).
    fn set_window_shadow(&self, _on: bool) {}
    /// Every window the backend knows, topmost first; rectangles may be empty. May hold
    /// [`WindowInfo::part`] entries (snapping only).
    fn windows(&self) -> Result<Vec<WindowInfo>> {
        Ok(Vec::new())
    }
    /// The focused window, possibly without a rectangle.
    fn active_window(&self) -> Result<Option<WindowInfo>> {
        Ok(self.windows()?.into_iter().find(|w| w.active && !w.part))
    }
    fn cursor_position(&self) -> Option<(i32, i32)> {
        None
    }
    /// A second grab for the cursor's own layer is quick and asks nothing (not the
    /// portal, whose grabs can show a dialog).
    fn grabs_cursor_layer(&self) -> bool {
        true
    }
}

/// Whether the image shows nothing: empty, or every pixel black or transparent. Stops at
/// the first pixel that shows something.
fn is_blank(img: &RgbaImage) -> bool {
    img.as_raw().as_chunks::<4>().0.iter().all(|p| p[3] == 0 || p[..3] == [0, 0, 0])
}

fn yes_no(b: bool) -> &'static str {
    if b { "yes" } else { "no" }
}

/// Screen capturer; the backend is chosen at construction time.
pub struct Capturer {
    inner: Box<dyn Backend>,
}

impl Capturer {
    /// Create a capturer. `CaptureBackend::Auto` tries the chain from
    /// [`desktop::screenshot_chain`] (KWin on KDE, GNOME Shell/portal on GNOME,
    /// wlr-screencopy or ext-image-copy-capture where advertised, then the portal; X11
    /// on X11 sessions) and keeps the first that works. On Windows and macOS the native
    /// backend is always used.
    pub fn new(backend: CaptureBackend) -> Result<Capturer> {
        #[cfg(target_os = "linux")]
        let inner = linux::create_backend(backend)?;
        #[cfg(windows)]
        let inner: Box<dyn Backend> = {
            let _ = backend;
            Box::new(win::WinBackend::new()?)
        };
        #[cfg(target_os = "macos")]
        let inner: Box<dyn Backend> = {
            let _ = backend;
            Box::new(macos::MacBackend::new()?)
        };
        log::info!("capture backend: {}", inner.name());
        Ok(Capturer { inner })
    }

    pub fn backend_name(&self) -> &'static str {
        self.inner.name()
    }

    /// Monitor layout: logical rectangles, physical sizes and scale per monitor.
    pub fn layout(&self) -> Result<Layout> {
        let layout = self.inner.layout()?;
        if log::log_enabled!(log::Level::Debug) {
            let list: Vec<String> = layout
                .monitors
                .iter()
                .map(|m| format!("{} {} ({}x{} px, scale {}{})", m.name, util::rect_text(&m.logical), m.physical_width, m.physical_height, m.scale, if m.primary { ", primary" } else { "" }))
                .collect();
            log::debug!("{} monitor(s): {}", list.len(), list.join("; "));
        }
        Ok(layout)
    }

    /// Log what a monitor capture gave.
    fn note_shots(&self, what: &str, show_cursor: bool, started: std::time::Instant, shots: Option<&[MonitorShot]>) {
        let ms = started.elapsed().as_millis();
        let Some(shots) = shots else {
            log::debug!("capturing {what} with {} failed after {ms} ms", self.inner.name());
            return;
        };
        if log::log_enabled!(log::Level::Debug) {
            let list: Vec<String> = shots
                .iter()
                .map(|s| format!("{} {}, image {}x{}, scale {}", s.monitor.name, util::rect_text(&s.monitor.logical), s.image.width(), s.image.height(), s.monitor.scale))
                .collect();
            log::debug!("captured {what} with {} in {ms} ms (cursor: {}): {}", self.inner.name(), yes_no(show_cursor), list.join("; "));
        }
        for s in shots.iter().filter(|s| is_blank(&s.image)) {
            log::warn!("the capture of monitor {} is completely black", s.monitor.name);
        }
    }

    /// Log what a window capture gave.
    fn note_window(&self, what: &str, show_cursor: bool, decorations: bool, started: std::time::Instant, shot: Option<&WindowShot>) {
        let ms = started.elapsed().as_millis();
        let Some(s) = shot else {
            log::debug!("capturing {what} with {} failed after {ms} ms", self.inner.name());
            return;
        };
        let window = s.info.as_ref().map(|w| format!("{:?} of {}, {}", w.title, w.app_id, util::rect_text(&w.logical))).unwrap_or_else(|| "unnamed".into());
        log::debug!(
            "captured {what} with {} in {ms} ms (cursor: {}, decorations: {}): {window}, image {}x{}, scale {}",
            self.inner.name(),
            yes_no(show_cursor),
            yes_no(decorations),
            s.image.width(),
            s.image.height(),
            s.scale
        );
        if is_blank(&s.image) {
            log::warn!("the capture of {what} is completely black");
        }
    }

    /// Capture every monitor at native resolution.
    pub fn capture_monitors(&self, show_cursor: bool) -> Result<Vec<MonitorShot>> {
        let t = std::time::Instant::now();
        let r = self.inner.capture_monitors(show_cursor);
        self.note_shots("every monitor", show_cursor, t, r.as_deref().ok());
        r
    }

    /// Capture one monitor (`index` in layout order, from 0), waiting only for that one.
    pub fn capture_monitor(&self, index: usize, show_cursor: bool) -> Result<MonitorShot> {
        let t = std::time::Instant::now();
        let r = self.inner.capture_monitor(index, show_cursor);
        self.note_shots(&format!("monitor-{index}"), show_cursor, t, r.as_ref().ok().map(std::slice::from_ref));
        r
    }

    /// Capture every monitor without Captare's own windows (where supported).
    pub fn capture_monitors_without_own(&self, show_cursor: bool) -> Result<Vec<MonitorShot>> {
        let t = std::time::Instant::now();
        let r = self.inner.capture_monitors_without_own(show_cursor);
        self.note_shots("every monitor without Captare's windows", show_cursor, t, r.as_deref().ok());
        r
    }

    pub fn capture_active_window(&self, show_cursor: bool, decorations: bool) -> Result<WindowShot> {
        let t = std::time::Instant::now();
        let r = self.inner.capture_active_window(show_cursor, decorations);
        self.note_window("the active window", show_cursor, decorations, t, r.as_ref().ok());
        r
    }

    /// Include window shadows in later window captures (where the backend supports it).
    pub fn set_window_shadow(&self, on: bool) {
        self.inner.set_window_shadow(on)
    }

    /// Let the user click a window, then capture it.
    pub fn capture_window_interactive(&self, show_cursor: bool, decorations: bool) -> Result<WindowShot> {
        log::debug!("waiting for a window to be picked");
        let t = std::time::Instant::now();
        let r = self.inner.capture_window_interactive(show_cursor, decorations);
        self.note_window("the picked window", show_cursor, decorations, t, r.as_ref().ok());
        r
    }

    /// Visible windows in stacking order (topmost first), logical coordinates. Empty when
    /// the desktop does not tell where windows are (GNOME, COSMIC).
    pub fn windows(&self) -> Result<Vec<WindowInfo>> {
        Ok(self.snap_targets()?.into_iter().filter(|w| !w.part).collect())
    }

    /// [`Self::windows`] plus the areas inside them the region overlay snaps to
    /// ([`WindowInfo::part`], listed just before their window).
    pub fn snap_targets(&self) -> Result<Vec<WindowInfo>> {
        let t = std::time::Instant::now();
        let all = self.inner.windows()?;
        let total = all.len();
        let placed: Vec<WindowInfo> = all.into_iter().filter(|w| !w.logical.is_empty()).collect();
        let parts = placed.iter().filter(|w| w.part).count();
        log::debug!("window list: {} window(s) and {parts} area(s) inside them, {} left out without a position ({} ms)", placed.len() - parts, total - placed.len(), t.elapsed().as_millis());
        Ok(placed)
    }

    /// The focused window (title and program name; the rectangle may be empty), for
    /// `%pn` / `%t` file names. `None` when the desktop does not say.
    /// Capture the topmost window whose title (or else program) contains `text`. On Windows it is
    /// brought to the front first; elsewhere what is above it is in the picture.
    pub fn capture_window_named(&self, text: &str, cursor: bool, decorations: bool) -> Result<WindowShot> {
        if text.trim().is_empty() {
            anyhow::bail!("no window title is set: Task Settings > Screenshot > Window by Title");
        }
        let list = self.windows()?;
        let w = named(&list, text).ok_or_else(|| anyhow::anyhow!("no open window has \"{}\" in its title", text.trim()))?;
        #[cfg(windows)]
        {
            if !win::activate_window(&w.id) {
                anyhow::bail!("could not bring the window \"{}\" to the front", w.title);
            }
            // It has to be drawn in front first.
            std::thread::sleep(std::time::Duration::from_millis(250));
            if !win::is_foreground_window(&w.id) {
                anyhow::bail!("the window \"{}\" did not come to the front", w.title);
            }
            self.capture_active_window(cursor, decorations)
        }
        #[cfg(not(windows))]
        {
            if w.active {
                return self.capture_active_window(cursor, decorations);
            }
            let shots = self.capture_monitors(cursor)?;
            let layout = captare_core::Layout { monitors: shots.iter().map(|s| s.monitor.clone()).collect() };
            let area = layout.clamp(&w.logical);
            if area.is_empty() {
                anyhow::bail!("the window \"{}\" is not on any monitor", w.title);
            }
            Ok(WindowShot { info: Some(w.clone()), image: stitch(&shots, area), scale: layout.max_scale_in(&area) })
        }
    }

    pub fn active_window(&self) -> Result<Option<WindowInfo>> {
        let w = self.inner.active_window()?;
        match &w {
            Some(w) => log::debug!("active window: {:?} of {}", w.title, w.app_id),
            None => log::debug!("active window: none reported"),
        }
        Ok(w)
    }

    /// Pointer position in global logical coordinates.
    pub fn cursor_position(&self) -> Option<(i32, i32)> {
        self.inner.cursor_position()
    }

    /// Pointer position in physical pixels (Windows); falls back to [`Self::cursor_position`] elsewhere.
    pub fn cursor_position_physical(&self) -> Option<(i32, i32)> {
        #[cfg(windows)]
        {
            win::cursor_physical()
        }
        #[cfg(not(windows))]
        {
            self.inner.cursor_position()
        }
    }

    /// Whether [`Capturer::cursor_layer`] can work here.
    pub fn grabs_cursor_layer(&self) -> bool {
        self.inner.grabs_cursor_layer()
    }

    /// The cursor of `shots` (grabbed without it) as a layer of its own: the pointer's
    /// monitor grabbed again with the cursor, compared near the pointer. `None` when the
    /// pointer, the second grab or a cursor in it isn't there.
    pub fn cursor_layer(&self, shots: &[MonitorShot]) -> Option<CursorLayer> {
        if !self.grabs_cursor_layer() {
            return None;
        }
        let t = std::time::Instant::now();
        let Some(at) = self.cursor_position() else {
            log::debug!("no cursor layer: the pointer's place is unknown");
            return None;
        };
        let (monitor, pointer, reach) = cursor_layer::locate(shots, at)?;
        let with = match self.inner.capture_monitor(monitor, true) {
            Ok(s) => s,
            Err(e) => {
                log::warn!("no cursor layer: the grab with the cursor failed: {e:#}");
                return None;
            }
        };
        let found = cursor_layer::diff(&shots[monitor].image, &with.image, pointer, reach);
        match &found {
            Some((r, _)) => log::debug!("cursor layer: {}×{} at {},{} on monitor-{monitor} in {} ms", r.w, r.h, r.x, r.y, t.elapsed().as_millis()),
            None => log::debug!("no cursor layer: the cursor is hidden or the grabs differ in size ({} ms)", t.elapsed().as_millis()),
        }
        found.map(|(rect, image)| CursorLayer { monitor, rect, image })
    }

    /// Convenience: capture a logical region (multi-monitor aware).
    pub fn capture_region(&self, region: Rect, show_cursor: bool) -> Result<RgbaImage> {
        let shots = self.capture_monitors(show_cursor)?;
        Ok(stitch(&shots, region))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mon(name: &str, x: i32, w: u32) -> Monitor {
        Monitor {
            name: name.into(),
            description: String::new(),
            logical: Rect::new(x, 0, w as i32, 100),
            physical_width: w,
            physical_height: 100,
            scale: 1.0,
            refresh_mhz: 0,
            primary: x == 0,
        }
    }

    #[test]
    fn one_frozen_output_is_filled_with_black() {
        let ok = RgbaImage::from_pixel(200, 100, image::Rgba([255, 0, 0, 255]));
        let shots = tolerate_failed_outputs(vec![(mon("A", 0, 200), Ok(ok)), (mon("B", 200, 300), Err(anyhow::anyhow!("the compositor did not answer in time")))]).unwrap();
        assert_eq!(shots.len(), 2);
        assert_eq!(shots[0].image.get_pixel(0, 0).0, [255, 0, 0, 255]);
        assert_eq!((shots[1].image.width(), shots[1].image.height()), (300, 100));
        assert_eq!(shots[1].image.get_pixel(10, 10).0, [0, 0, 0, 255]);
        // The full-screen stitch still has the working monitor.
        assert_eq!(stitch_all(&shots).width(), 500);
    }

    #[test]
    fn all_outputs_failing_is_an_error_naming_the_output() {
        let e = tolerate_failed_outputs(vec![(mon("A", 0, 200), Err(anyhow::anyhow!("timeout")))]).unwrap_err();
        assert!(format!("{e:#}").contains("capturing output A"), "{e:#}");
        assert!(tolerate_failed_outputs(Vec::new()).is_err());
    }
}
