//! Captare's notification pop-up (ShareX's toast window): title, text, a preview of the
//! picture, buttons, and a click action per mouse button. It shows on the chosen screen
//! and corner, stacks with the others there, stays while the pointer is over it and
//! fades out. It never takes the focus.
//!
//! Where a pop-up cannot be placed (Wayland without layer-shell, e.g. GNOME) the
//! system's notifications are used instead (see [`available`]).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use captare_core::config::{NotificationSettings, ToastClickAction, ToastPlacement, ToastScreen};
use gpui::{App, Bounds, Context, Global, MouseButton, MouseMoveEvent, Pixels, Point, RenderImage, Task, Window, WindowBounds, WindowHandle, WindowKind, WindowOptions, div, image_cache, img, point, prelude::*, px, retain_all, size};

use crate::command::Command;
use crate::i18n::tr;
use crate::state::AppState;
use crate::theme::Theme;
use crate::ui::widgets::{ButtonKind, bare_icon_button, button, icon};

/// What one pop-up shows and acts on.
#[derive(Debug, Clone, PartialEq)]
pub struct Spec {
    pub summary: String,
    pub body: String,
    /// Picture shown in the pop-up (the capture, or a video's thumbnail).
    pub image: Option<PathBuf>,
    /// The file the notification is about (for the click actions).
    pub file: Option<PathBuf>,
    /// Its link, once uploaded.
    pub url: Option<String>,
    /// Buttons: what each runs, and its label.
    pub buttons: Vec<(Command, String)>,
    /// The buttons the user chose, instead (see [`fitting`]).
    pub picks: Vec<ToastClickAction>,
    /// An error: shown longer, with the error colour, even when notifications are off.
    pub error: bool,
    /// A workflow's own look and click actions (`None`: the global ones).
    pub settings: Option<captare_core::config::NotificationSettings>,
    /// Says that something is under way ("Finishing recording…"): [`done`] with this
    /// number closes it, or keeps it from opening when it is over before then.
    pub while_busy: Option<u64>,
    /// How far the work is: the pop-up then stays for the progress time of the settings,
    /// and follows [`set_progress`].
    pub progress: Option<Progress>,
}

/// How far the work a pop-up tells about is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Progress {
    /// Draw the loading bar.
    pub bar: bool,
    /// 0 to 1; `None` while it is not known.
    pub fraction: Option<f32>,
    /// An upload (else a save): its icon.
    pub upload: bool,
}

/// The numbers of the work [`done`] was called for.
static DONE: std::sync::Mutex<Vec<u64>> = std::sync::Mutex::new(Vec::new());

/// A new number for [`Spec::while_busy`].
pub fn busy_id() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// The work `id` is over: close its pop-up, or don't show it if it is still on its way.
pub fn done(id: u64, cx: &mut App) {
    if let Ok(mut d) = DONE.lock() {
        d.push(id);
        // Only the last few can still be on their way.
        let n = d.len();
        d.drain(..n.saturating_sub(16));
    }
    let open = cx.default_global::<Open>().0.iter().map(|(h, ..)| *h).collect::<Vec<_>>();
    for h in open {
        let _ = h.update(cx, |t, _, cx| {
            if t.spec.while_busy == Some(id) {
                t.close(cx);
            }
        });
    }
}

/// Whether the pop-up of the work `id` is on screen.
pub fn is_open(id: u64, cx: &mut App) -> bool {
    let open = cx.default_global::<Open>().0.iter().map(|(h, ..)| *h).collect::<Vec<_>>();
    open.into_iter().any(|h| h.update(cx, |t, _, _| t.spec.while_busy == Some(id)).unwrap_or(false))
}

/// New numbers for the pop-up of the work `id`, if it is still on screen.
pub fn set_progress(id: u64, summary: String, body: String, fraction: Option<f32>, cx: &mut App) {
    let open = cx.default_global::<Open>().0.iter().map(|(h, ..)| *h).collect::<Vec<_>>();
    for h in open {
        let _ = h.update(cx, |t, _, cx| {
            if t.spec.while_busy != Some(id) {
                return;
            }
            let Some(p) = &mut t.spec.progress else { return };
            if (p.fraction, &t.spec.summary, &t.spec.body) == (fraction, &summary, &body) {
                return;
            }
            p.fraction = fraction;
            (t.spec.summary, t.spec.body) = (summary.clone(), body.clone());
            t.slide(cx);
            cx.notify();
        });
    }
}

fn is_done(spec: &Spec) -> bool {
    spec.while_busy.is_some_and(|id| DONE.lock().is_ok_and(|d| d.contains(&id)))
}

/// A capture saved nowhere is lost unless the user does something: its alert stays until
/// it is answered or closed.
fn must_be_answered(spec: &Spec) -> bool {
    spec.buttons.iter().any(|(c, _)| matches!(c, Command::RetrySave { .. }))
}

/// Whether Captare's pop-up can be shown here.
pub fn available() -> bool {
    #[cfg(target_os = "linux")]
    {
        captare_capture::has_layer_shell() || captare_capture::session_kind() == captare_capture::SessionKind::X11
    }
    #[cfg(not(target_os = "linux"))]
    true
}

/// A full-screen program is in front (Windows; elsewhere this is not known).
pub fn fullscreen_in_front() -> bool {
    #[cfg(windows)]
    {
        captare_capture::fullscreen_in_front()
    }
    #[cfg(not(windows))]
    false
}

/// The pop-ups on screen, newest last, to stack new ones beside them: each one's corner,
/// the top-left of the screen area it is on, and its place there.
#[derive(Default)]
struct Open(Vec<OpenToast>);
type OpenToast = (WindowHandle<Toast>, ToastPlacement, (i32, i32), Slot);
impl Global for Open {}

/// Where a pop-up sits in its column: the distance from the corner, and its height.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Slot {
    from: f32,
    height: f32,
}

/// The place nearest the corner where `height` fits between the pop-ups already there.
fn free_place(mut taken: Vec<Slot>, height: f32) -> f32 {
    taken.sort_by(|a, b| a.from.total_cmp(&b.from));
    let mut at = 0.0f32;
    for s in taken {
        if at + height + GAP <= s.from {
            break;
        }
        at = at.max(s.from + s.height + GAP);
    }
    at
}

const MARGIN: f32 = 12.0;
const GAP: f32 = 8.0;
const PAD: f32 = 12.0;
const TITLE_H: f32 = 20.0;
const LINE_H: f32 = 17.0;
const BUTTONS_H: f32 = 30.0;
const BAR_H: f32 = 6.0;
/// The part of a bar that slides along it while how far the work is isn't known, and the
/// time between two of its steps.
const SLIDER: f32 = 0.3;
const SLIDE_STEP: Duration = Duration::from_millis(80);

pub fn show(spec: Spec, cx: &mut App) {
    // Linux learns where the pointer is from the desktop, which can take a moment (a KWin
    // script on KDE): ask off the UI thread, then place the pop-up on that screen.
    #[cfg(target_os = "linux")]
    if spec.settings.as_ref().unwrap_or(&AppState::config(cx).notifications).screen == ToastScreen::Pointer {
        cx.spawn(async move |cx| {
            let pointer = cx.background_spawn(async { captare_capture::cursor_logical() }).await;
            cx.update(|cx| place(spec, pointer, cx));
        })
        .detach();
        return;
    }
    place(spec, None, cx);
}

/// Open the pop-up; `pointer` (global logical) picks the screen on Linux.
fn place(spec: Spec, pointer: Option<(i32, i32)>, cx: &mut App) {
    if is_done(&spec) {
        return log::debug!("notification \"{}\" not shown: it is over", spec.summary);
    }
    let s = spec.settings.clone().unwrap_or_else(|| AppState::config(cx).notifications.clone());
    let w = s.width.clamp(260, 720) as f32;
    // The picture keeps its shape inside at most 60 % of the width in height.
    let inner = w - 2.0 * PAD;
    let image_h = spec.image.as_deref().and_then(|p| image::image_dimensions(p).ok()).map(|(iw, ih)| {
        let h = inner * ih as f32 / iw.max(1) as f32;
        h.clamp(48.0, w * 0.6)
    });
    let lines = body_lines(&spec.body, inner, spec.error);
    let h = PAD
        + TITLE_H
        + if spec.body.is_empty() { 0.0 } else { 4.0 + lines as f32 * LINE_H }
        + if has_bar(&spec) { 8.0 + BAR_H } else { 0.0 }
        + image_h.map(|h| h + 8.0).unwrap_or(0.0)
        + if spec.buttons.is_empty() && spec.picks.is_empty() { 0.0 } else { 8.0 + BUTTONS_H }
        + PAD;
    let (area, display) = screen_area(s.screen, pointer, cx);
    // Below (or above) the pop-ups still open in this corner of this screen (those on
    // another screen leave this one's corner free).
    let screen = (f32::from(area.origin.x).round() as i32, f32::from(area.origin.y).round() as i32);
    let mut open = std::mem::take(&mut cx.default_global::<Open>().0);
    open.retain(|(h, ..)| h.update(cx, |_, _, _| ()).is_ok());
    let offset = free_place(open.iter().filter(|(_, p, at, _)| *p == s.placement && *at == screen).map(|(.., s)| *s).collect(), h);
    cx.default_global::<Open>().0 = open;
    let (ax, ay) = (f32::from(area.origin.x), f32::from(area.origin.y));
    let (aw, ah) = (f32::from(area.size.width), f32::from(area.size.height));
    let x = match s.placement {
        ToastPlacement::TopLeft | ToastPlacement::BottomLeft => ax + MARGIN,
        ToastPlacement::TopCenter | ToastPlacement::BottomCenter => ax + (aw - w) / 2.0,
        ToastPlacement::TopRight | ToastPlacement::BottomRight => ax + aw - w - MARGIN,
    };
    let top = matches!(s.placement, ToastPlacement::TopLeft | ToastPlacement::TopCenter | ToastPlacement::TopRight);
    let y = if top { ay + MARGIN + offset } else { ay + ah - h - MARGIN - offset };
    // A full column starts again at the corner rather than leaving the screen.
    let (y, offset) = if y < ay || y + h > ay + ah { (if top { ay + MARGIN } else { ay + ah - h - MARGIN }, 0.0) } else { (y, offset) };

    #[allow(unused_mut)]
    let mut kind = WindowKind::PopUp;
    // On Linux only a layer surface is told its output: X11 reads a display id as an X
    // screen number.
    #[cfg(not(target_os = "linux"))]
    let display_id = display;
    #[cfg(target_os = "linux")]
    let mut display_id: Option<gpui::DisplayId> = None;
    #[cfg(target_os = "linux")]
    if captare_capture::has_layer_shell() {
        use gpui::layer_shell::{Anchor, KeyboardInteractivity, Layer, LayerShellOptions};
        // Held to the chosen corner of its output rather than placed from the top-left:
        // the compositor then keeps it inside that output's size and clear of its panels,
        // whatever size Captare thinks the screen is. Centred: no side anchored.
        let (vertical, v) = if top { (Anchor::TOP, y - ay) } else { (Anchor::BOTTOM, ay + ah - h - y) };
        let (horizontal, hm) = match s.placement {
            ToastPlacement::TopLeft | ToastPlacement::BottomLeft => (Anchor::LEFT, MARGIN),
            ToastPlacement::TopRight | ToastPlacement::BottomRight => (Anchor::RIGHT, MARGIN),
            ToastPlacement::TopCenter | ToastPlacement::BottomCenter => (Anchor::empty(), 0.0),
        };
        let (v, hm) = (px(v.max(0.0)), px(hm));
        kind = WindowKind::LayerShell(LayerShellOptions {
            namespace: captare_capture::layer_namespace("captare-notification"),
            layer: Layer::Overlay,
            anchor: vertical | horizontal,
            exclusive_zone: None,
            exclusive_edge: None,
            margin: Some(if top { (v, hm, px(0.0), hm) } else { (px(0.0), hm, v, hm) }),
            keyboard_interactivity: KeyboardInteractivity::None,
        });
        display_id = display;
    }
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(x), px(y)), size(px(w), px(h))))),
        titlebar: None,
        kind,
        focus: false,
        show: true,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        app_id: Some(format!("{}.Notification", captare_core::APP_ID)),
        display_id,
        window_decorations: Some(gpui::WindowDecorations::Client),
        #[cfg(windows)]
        windows_window_background: gpui::WindowsWindowBackground::Transparent,
        #[cfg(target_os = "linux")]
        linux_window_background: gpui::LinuxWindowBackground::Transparent,
        ..Default::default()
    };
    let error = spec.error;
    let placement = s.placement;
    match cx.open_window(opts, move |window, cx| {
        let handle = window.window_handle();
        let picture_px = image_h.map(|h| ((inner * window.scale_factor()).ceil() as u32, (h * window.scale_factor()).ceil() as u32));
        let pointer = window.mouse_position();
        cx.new(|cx| {
            let mut t = Toast::new(spec, image_h, picture_px, lines, &s, handle, cx);
            t.opened_pointer = pointer;
            t
        })
    }) {
        Ok(handle) => {
            #[cfg(windows)]
            if let Some(hwnd) = handle.update(cx, |_, window, _| crate::ui::overlay::win32_handle(window)).ok().flatten() {
                captare_capture::toast_window(hwnd);
                // A pop-up never belongs in a screenshot or a recording (the scrolling
                // capture's hint sat in its frames).
                if !crate::debug_hooks::flash_visible_to_capture() {
                    captare_capture::exclude_from_capture(hwnd);
                }
            }
            cx.default_global::<Open>().0.push((handle, placement, screen, Slot { from: offset, height: h }));
        }
        Err(e) => log::warn!("notification pop-up unavailable{}: {e:#}", if error { " (error)" } else { "" }),
    }
}

fn has_bar(spec: &Spec) -> bool {
    spec.progress.is_some_and(|p| p.bar)
}

/// Lines given to the text: two, or as many as an error needs (up to eight), since there
/// is nowhere else to read the rest of it.
fn body_lines(body: &str, width: f32, error: bool) -> usize {
    if !error {
        return 2;
    }
    // About 5.5 px a character at this size; wrapping at words wastes some of each line.
    let per_line = (width / 6.2).max(10.0);
    let lines: usize = body.lines().map(|l| (l.chars().count() as f32 / per_line).ceil().max(1.0) as usize).sum();
    lines.clamp(2, 8)
}

/// The work area (without the taskbar) of the chosen screen, logical, and its display.
/// `pointer` is where the pointer is on Linux (Windows asks itself).
fn screen_area(screen: ToastScreen, pointer: Option<(i32, i32)>, cx: &App) -> (Bounds<Pixels>, Option<gpui::DisplayId>) {
    #[cfg(windows)]
    {
        let _ = pointer;
        let areas = captare_capture::work_areas();
        let chosen = match screen {
            ToastScreen::Pointer => areas.iter().find(|a| a.pointer),
            ToastScreen::Primary => None,
        };
        if let Some(a) = chosen.or_else(|| areas.iter().find(|a| a.monitor.primary)).or(areas.first()) {
            let r = a.area;
            let area = Bounds::new(point(px(r.x as f32), px(r.y as f32)), size(px(r.w as f32), px(r.h as f32)));
            return (area, crate::ui::overlay::match_display(&cx.displays(), &a.monitor));
        }
    }
    #[cfg(target_os = "linux")]
    if let Some(layout) = crate::ui::window::known_layout() {
        let chosen = match screen {
            ToastScreen::Pointer => pointer.and_then(|(x, y)| layout.monitor_at(x, y)),
            ToastScreen::Primary => None,
        };
        if let Some(m) = chosen.or(layout.primary()) {
            let r = if captare_capture::session_kind() == captare_capture::SessionKind::X11 { x11_work_area(m).unwrap_or(m.logical) } else { m.logical };
            return (crate::ui::window::window_area(m, r), crate::ui::overlay::match_display(&cx.displays(), m));
        }
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    let _ = (screen, pointer);
    (crate::ui::window::primary_area(cx).unwrap_or_else(|| Bounds::new(point(px(0.0), px(0.0)), size(px(1280.0), px(720.0)))), None)
}

/// The X11 desktop's work area (`_NET_WORKAREA`: the screen less its panels) on
/// monitor `m`, logical. None where the window manager doesn't set it.
#[cfg(target_os = "linux")]
fn x11_work_area(m: &captare_core::Monitor) -> Option<captare_core::Rect> {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _};
    let (conn, screen) = x11rb::connect(None).ok()?;
    let root = conn.setup().roots.get(screen)?.root;
    let atom = conn.intern_atom(true, b"_NET_WORKAREA").ok()?.reply().ok()?.atom;
    if atom == x11rb::NONE {
        return None;
    }
    // The first desktop's area: every desktop has the same panels in practice.
    let reply = conn.get_property(false, root, atom, AtomEnum::CARDINAL, 0, 4).ok()?.reply().ok()?;
    let v: Vec<u32> = reply.value32()?.collect();
    let &[x, y, w, h] = v.get(..4)? else { return None };
    Some(work_area_on(m, [x, y, w, h]))
}

/// The part of monitor `m` inside an X11 work area (root-window pixels; X11 has one
/// scale for every monitor), logical. The whole monitor where they barely meet, so a
/// strange work area never squeezes the pop-up into a sliver.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn work_area_on(m: &captare_core::Monitor, area: [u32; 4]) -> captare_core::Rect {
    let scale = if m.logical.w > 0 && m.physical_width > 0 { m.physical_width as f64 / m.logical.w as f64 } else { 1.0 };
    let l = |v: u32| (v as f64 / scale).round() as i32;
    let wa = captare_core::Rect::new(l(area[0]), l(area[1]), l(area[2]), l(area[3]));
    match m.logical.intersect(&wa) {
        Some(r) if r.area() * 2 >= m.logical.area() => r,
        _ => m.logical,
    }
}

pub struct Toast {
    /// Its own window, to close it.
    handle: gpui::AnyWindowHandle,
    spec: Spec,
    /// Where the window thought the pointer was when it opened. On Wayland that can be
    /// where it was in a window that closed under it (the recording bar's Stop button):
    /// the pop-up would think the pointer rests on it and never count down. Only a pointer
    /// that moved holds it.
    opened_pointer: Point<Pixels>,
    image_h: Option<f32>,
    /// The picture decoded at the size it is shown (a full capture would sit in memory
    /// whole for a few hundred pixels); `None` while it loads or when it couldn't be read
    /// that way (then the file itself is shown).
    picture: Option<Arc<RenderImage>>,
    picture_failed: bool,
    /// Lines of text shown.
    lines: usize,
    /// Time left before it starts fading (and then fades).
    left: Duration,
    fade: Duration,
    auto_hide: bool,
    hovered: bool,
    opacity: f32,
    /// When the countdown last ran.
    last_tick: Instant,
    /// Wakes the countdown: when the fade is due, then each fade step. None while the
    /// pointer is over it or when it never hides: nothing runs while it just stays.
    ticker: Option<Task<()>>,
    /// Moves the bar's slider along while how far the work is isn't known, and where the
    /// slider is (0 to 1).
    slider: Option<Task<()>>,
    slid: f32,
    left_click: ToastClickAction,
    right_click: ToastClickAction,
    middle_click: ToastClickAction,
}

impl Toast {
    fn new(spec: Spec, image_h: Option<f32>, picture_px: Option<(u32, u32)>, lines: usize, s: &NotificationSettings, handle: gpui::AnyWindowHandle, cx: &mut Context<Self>) -> Self {
        let finite_clamp = |v: f32, lo: f32, hi: f32, d: f32| if v.is_finite() { v.clamp(lo, hi) } else { d };
        let fade = Duration::from_secs_f32(finite_clamp(s.fade, 0.0, 10.0, 0.3));
        // Errors stay longer: they have more to read.
        let (stay, auto_hide) = match spec.progress {
            Some(_) => {
                let d = finite_clamp(s.progress_duration, 0.0, 600.0, 3.0);
                (d, s.auto_hide && d > 0.0)
            }
            None => (finite_clamp(s.duration, 0.5, 120.0, 5.0) * if spec.error { 2.5 } else { 1.0 }, s.auto_hide && !must_be_answered(&spec)),
        };
        // Animated GIFs keep playing from the file itself.
        if let (Some(p), Some((w, h))) = (spec.image.clone().filter(|p| !is_gif(p)), picture_px) {
            cx.spawn(async move |this, cx| {
                let decoded = cx.background_spawn(async move { captare_image::encode::open(&p).map(|i| crate::images::into_render(captare_image::encode::thumbnail(&i, w, h))) }).await;
                let _ = this.update(cx, |t, cx| {
                    match decoded {
                        Ok(r) => t.picture = Some(r),
                        Err(e) => {
                            log::debug!("notification picture shown from the file: {e:#}");
                            t.picture_failed = true;
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        let mut toast = Toast {
            handle,
            picture: None,
            picture_failed: picture_px.is_none() || spec.image.as_deref().is_some_and(is_gif),
            spec,
            image_h,
            lines,
            left: Duration::from_secs_f32(stay) + fade,
            fade,
            auto_hide,
            hovered: false,
            opened_pointer: Point::default(),
            opacity: 1.0,
            last_tick: Instant::now(),
            ticker: None,
            slider: None,
            slid: 0.0,
            left_click: s.left_click,
            right_click: s.right_click,
            middle_click: s.middle_click,
        };
        toast.schedule(cx);
        toast.slide(cx);
        toast
    }

    /// Run the slider while the bar has no number to show, and only then.
    fn slide(&mut self, cx: &mut Context<Self>) {
        if !self.spec.progress.is_some_and(|p| p.bar && p.fraction.is_none()) {
            self.slider = None;
        } else if self.slider.is_none() {
            self.slider = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(SLIDE_STEP).await;
                    let step = this.update(cx, |t, cx| {
                        t.slid = (t.slid + 0.04) % 1.0;
                        cx.notify();
                    });
                    if step.is_err() {
                        break;
                    }
                }
            }));
        }
    }

    /// Start the countdown's timer: asleep until the fade is due, then a step every 40 ms
    /// while it fades. Nothing runs while the pointer is over it or when it never hides.
    fn schedule(&mut self, cx: &mut Context<Self>) {
        self.ticker = None;
        if !self.auto_hide || self.hovered {
            return;
        }
        let wait = self.left.saturating_sub(self.fade);
        self.ticker = Some(cx.spawn(async move |this, cx| {
            if !wait.is_zero() {
                cx.background_executor().timer(wait).await;
            }
            loop {
                match this.update(cx, |t, cx| t.tick(cx)) {
                    Ok(false) => {}
                    _ => break,
                }
                cx.background_executor().timer(FADE_STEP).await;
            }
        }));
    }

    /// The pointer came or went: count the time it was away, then hold (over it) or
    /// carry on counting down.
    fn set_hovered(&mut self, hovered: bool, cx: &mut Context<Self>) {
        if self.tick(cx) {
            return;
        }
        self.hovered = hovered;
        self.tick(cx);
        self.schedule(cx);
    }

    /// Count down (not while the pointer is over it) and fade; `true` once closed.
    fn tick(&mut self, cx: &mut Context<Self>) -> bool {
        let now = Instant::now();
        let dt = now - self.last_tick;
        self.last_tick = now;
        if !self.auto_hide {
            return false;
        }
        if self.hovered {
            // Back to full while the pointer is over it.
            self.left = self.left.max(self.fade + Duration::from_millis(500));
        } else {
            self.left = self.left.saturating_sub(dt);
        }
        let opacity = if self.fade.is_zero() || self.left >= self.fade { 1.0 } else { self.left.as_secs_f32() / self.fade.as_secs_f32() };
        if (opacity - self.opacity).abs() > 0.01 {
            self.opacity = opacity;
            cx.notify();
        }
        if self.left.is_zero() {
            self.close(cx);
            return true;
        }
        false
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        // After the current update: this runs inside the window's own.
        let h = self.handle;
        cx.defer(move |cx| {
            let _ = h.update(cx, |_, window, _| window.remove_window());
        });
    }

    fn act(&mut self, action: ToastClickAction, cx: &mut Context<Self>) {
        if action == ToastClickAction::Nothing {
            return;
        }
        run(action, &self.spec, cx);
        self.close(cx);
    }
}

/// Time between two fade steps.
const FADE_STEP: Duration = Duration::from_millis(40);

fn is_gif(p: &Path) -> bool {
    p.extension().is_some_and(|e| e.eq_ignore_ascii_case("gif"))
}

fn is_image(p: &Path) -> bool {
    matches!(
        p.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).as_deref(),
        Some("png" | "jpg" | "jpeg" | "webp" | "bmp" | "gif" | "tif" | "tiff" | "ico" | "avif")
    )
}

/// Those of `chosen` that can do something for a notification about `file` or a link.
pub fn fitting(chosen: &[ToastClickAction], file: Option<&Path>, link: bool) -> Vec<ToastClickAction> {
    use ToastClickAction as A;
    let fits = |a: &ToastClickAction| match a {
        A::Nothing => false,
        A::Close => file.is_some() || link,
        A::OpenUrl | A::CopyUrl | A::OpenFile => file.is_some() || link,
        A::CopyImage | A::Annotate | A::PinToScreen => file.is_some_and(is_image),
        A::OpenFolder | A::CopyFile | A::CopyFilePath | A::Upload | A::DeleteFile => file.is_some(),
    };
    chosen.iter().copied().filter(fits).collect()
}

/// Carry out a click action on what the notification is about.
fn run(action: ToastClickAction, spec: &Spec, cx: &mut App) {
    use ToastClickAction as A;
    let commands = AppState::get(cx).commands.from("a notification");
    let file = spec.file.clone().filter(|f| f.exists());
    let image_file = file.clone().filter(|f| is_image(f));
    let cmd = match action {
        A::Close | A::Nothing => None,
        A::OpenUrl => spec.url.clone().map(|url| Command::OpenUrl { url }).or_else(|| file.clone().map(|path| Command::OpenPath { path })),
        A::OpenFile => file.clone().map(|path| Command::OpenPath { path }).or_else(|| spec.url.clone().map(|url| Command::OpenUrl { url })),
        A::OpenFolder => file.clone().map(|path| Command::RevealPath { path }),
        A::CopyUrl => spec.url.clone().or_else(|| file.as_ref().map(|f| f.display().to_string())).map(|text| Command::CopyText { text }),
        A::CopyFilePath => file.as_ref().map(|f| Command::CopyText { text: f.display().to_string() }),
        A::Annotate => image_file.clone().map(|path| Command::EditImage { path }),
        A::Upload => file.clone().map(|p| Command::UploadPaths { paths: vec![p], workflow: None }),
        A::PinToScreen => image_file.clone().map(|path| Command::PinImage { path }),
        A::DeleteFile => {
            if let Some(f) = file.clone() {
                crate::ui::main_window::ask_delete_file(f, cx);
            }
            None
        }
        A::CopyFile => {
            if let Some(f) = file.clone() {
                crate::app::report_failure(tr("Cannot copy to the clipboard"), move || captare_capture::clipboard::set_files(vec![f]), cx);
            }
            None
        }
        A::CopyImage => {
            if let Some(f) = image_file.clone() {
                let copy = move || captare_capture::clipboard::set_image_png(captare_image::encode::encode_png(&captare_image::encode::open(&f)?)?);
                crate::app::report_failure(tr("Cannot copy to the clipboard"), copy, cx);
            }
            None
        }
    };
    if let Some(c) = cmd {
        commands.send(c);
    }
}

impl Render for Toast {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx).clone();
        let accent = if self.spec.error { t.danger } else { t.accent };
        let mut root = div()
            .id("toast")
            .size_full()
            .opacity(self.opacity)
            .flex()
            .flex_col()
            .p(px(PAD))
            .rounded(px(10.0))
            .bg(t.bg)
            .border_1()
            .border_color(if self.spec.error { t.danger } else { t.border })
            .text_color(t.text)
            .overflow_hidden()
            .cursor_pointer()
            .map(|d| crate::ui::widgets::ThemeFont::theme_font(d, &t))
            .on_hover(cx.listener(|this, hovered: &bool, window, cx| {
                if !*hovered || window.mouse_position() != this.opened_pointer {
                    this.set_hovered(*hovered, cx);
                    cx.notify();
                }
            }))
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                // The pointer really came: hold it (see `opened_pointer`).
                if !this.hovered && ev.position != this.opened_pointer {
                    this.set_hovered(true, cx);
                    cx.notify();
                }
            }))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.act(this.left_click, cx)))
            .on_mouse_down(MouseButton::Right, cx.listener(|this, _, _, cx| this.act(this.right_click, cx)))
            .on_mouse_down(MouseButton::Middle, cx.listener(|this, _, _, cx| this.act(this.middle_click, cx)));
        // Title row: mark, title, close.
        root = root.child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_2()
                .h(px(TITLE_H))
                .child(icon(
                    match self.spec.progress {
                        _ if self.spec.error => "info",
                        Some(p) if p.upload => "upload",
                        Some(_) => "save",
                        None => "check",
                    },
                    accent,
                    16.0,
                ))
                .child(div().flex_1().min_w_0().truncate().text_sm().font_weight(gpui::FontWeight::SEMIBOLD).child(self.spec.summary.clone()))
                .child(
                    bare_icon_button("close", "toast-close".into(), &t)
                        .size(px(20.0))
                        .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.close(cx);
                        })),
                ),
        );
        if self.spec.progress.is_some() && !self.spec.body.is_empty() {
            // Each line on its own: a long file name never pushes the numbers out.
            let lines = self.spec.body.lines().map(|l| div().h(px(LINE_H)).w_full().truncate().child(l.to_string()));
            root = root.child(div().flex_none().mt(px(4.0)).h(px(self.lines as f32 * LINE_H)).overflow_hidden().line_height(px(LINE_H)).text_xs().text_color(t.text_muted).children(lines));
        } else if !self.spec.body.is_empty() {
            root = root.child(div().flex_none().mt(px(4.0)).h(px(self.lines as f32 * LINE_H)).overflow_hidden().line_height(px(LINE_H)).line_clamp(self.lines).text_ellipsis().text_xs().text_color(t.text_muted).child(crate::ui::widgets::soft_wrap(&self.spec.body)));
        }
        if let Some(p) = self.spec.progress.filter(|p| p.bar) {
            // Not known yet: a part of the bar slides along it, in at one end, out at the other.
            let (from, to) = match p.fraction {
                Some(f) => (0.0, f.clamp(0.0, 1.0)),
                None => {
                    let at = self.slid * (1.0 + SLIDER) - SLIDER;
                    (at.max(0.0), (at + SLIDER).min(1.0))
                }
            };
            root = root.child(
                div().relative().flex_none().mt(px(8.0)).h(px(BAR_H)).w_full().rounded_full().overflow_hidden().bg(t.bg_alt).child(
                    div().absolute().top_0().left(gpui::relative(from)).w(gpui::relative((to - from).max(0.0))).h_full().rounded_full().bg(accent),
                ),
            );
        }
        if let (Some(p), Some(h)) = (self.spec.image.clone(), self.image_h) {
            // The file itself (a GIF, or what couldn't be decoded here) through a cache of
            // this window's own, so it is freed when the pop-up closes.
            let picture = match (&self.picture, self.picture_failed) {
                (Some(r), _) => Some(img(gpui::ImageSource::Render(r.clone())).max_w_full().max_h_full().into_any_element()),
                (None, true) => Some(image_cache(retain_all("toast-picture")).size_full().flex().items_center().justify_center().child(img(p).max_w_full().max_h_full()).into_any_element()),
                (None, false) => None,
            };
            root = root.child(div().flex_none().mt(px(8.0)).h(px(h)).w_full().flex().items_center().justify_center().rounded(px(6.0)).bg(t.bg_alt).overflow_hidden().children(picture));
        }
        if !self.spec.picks.is_empty() {
            let mut row = div().flex().flex_none().w_full().min_w_0().mt(px(8.0)).h(px(BUTTONS_H)).gap_2();
            for (i, a) in self.spec.picks.iter().copied().enumerate() {
                let kind = if i == 0 { ButtonKind::Primary } else { ButtonKind::Normal };
                row = row.child(button(("toast-pick", i), "", kind, &t).gap_0().flex_shrink(1.0).min_w_0().child(div().min_w_0().truncate().child(action_label(a))).h(px(BUTTONS_H)).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.act(a, cx);
                    }),
                ));
            }
            root = root.child(row);
        }
        if !self.spec.buttons.is_empty() {
            let mut row = div().flex().flex_none().w_full().min_w_0().mt(px(8.0)).h(px(BUTTONS_H)).gap_2();
            for (i, (cmd, label)) in self.spec.buttons.iter().enumerate() {
                let cmd = cmd.clone();
                row = row.child(
                    // Too little room for all of them: the labels are shortened.
                    button(("toast-btn", i), "", if i == 0 && self.spec.progress.is_none() { ButtonKind::Primary } else { ButtonKind::Normal }, &t).gap_0().flex_shrink(1.0).min_w_0().child(div().min_w_0().truncate().child(label.clone())).h(px(BUTTONS_H)).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            AppState::get(cx).commands.from("a notification").send(cmd.clone());
                            this.close(cx);
                        }),
                    ),
                );
            }
            root = root.child(row);
        }
        root
    }
}

/// Title of a choice in the settings.
pub fn action_label(a: ToastClickAction) -> &'static str {
    tr(a.label())
}

/// Labels of the placements, in the settings' order.
pub fn placement_label(p: ToastPlacement) -> &'static str {
    match p {
        ToastPlacement::TopLeft => tr("Top Left"),
        ToastPlacement::TopCenter => tr("Top Center"),
        ToastPlacement::TopRight => tr("Top Right"),
        ToastPlacement::BottomLeft => tr("Bottom Left"),
        ToastPlacement::BottomCenter => tr("Bottom Center"),
        ToastPlacement::BottomRight => tr("Bottom Right"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x11_work_area_keeps_clear_of_panels() {
        let m = |x, w: i32, scale: f64| captare_core::Monitor {
            name: String::new(),
            description: String::new(),
            logical: captare_core::Rect::new(x, 0, w, 1080),
            physical_width: (w as f64 * scale) as u32,
            physical_height: (1080.0 * scale) as u32,
            scale,
            refresh_mhz: 0,
            primary: true,
        };
        // A 40 px panel at the bottom of two side-by-side screens.
        assert_eq!(work_area_on(&m(0, 1920, 1.0), [0, 0, 3840, 1040]), captare_core::Rect::new(0, 0, 1920, 1040));
        assert_eq!(work_area_on(&m(1920, 1920, 1.0), [0, 0, 3840, 1040]), captare_core::Rect::new(1920, 0, 1920, 1040));
        // At twice the size, root pixels are halved into logical ones.
        assert_eq!(work_area_on(&m(0, 1920, 2.0), [0, 60, 3840, 2100]), captare_core::Rect::new(0, 30, 1920, 1050));
        // A work area that misses the screen leaves the whole screen.
        assert_eq!(work_area_on(&m(1920, 1920, 1.0), [0, 0, 1920, 1080]), captare_core::Rect::new(1920, 0, 1920, 1080));
    }

    #[test]
    fn a_new_notification_never_covers_another() {
        let s = |from, height| Slot { from, height };
        assert_eq!(free_place(vec![], 100.0), 0.0);
        assert_eq!(free_place(vec![s(0.0, 100.0)], 80.0), 100.0 + GAP);
        // The one at the corner closed: its place is free again if the new one fits.
        assert_eq!(free_place(vec![s(108.0, 100.0)], 100.0), 0.0);
        assert_eq!(free_place(vec![s(108.0, 100.0)], 120.0), 208.0 + GAP);
        // Between two, in any order.
        assert_eq!(free_place(vec![s(300.0, 50.0), s(0.0, 100.0)], 100.0), 108.0);
    }

    #[test]
    fn only_the_alert_of_an_unsaved_capture_stays() {
        let spec = |c: Command| Spec {
            summary: String::new(),
            body: String::new(),
            image: None,
            file: None,
            url: None,
            buttons: vec![(c, String::new())],
            picks: vec![],
            error: true,
            settings: None,
            while_busy: None,
            progress: None,
        };
        assert!(must_be_answered(&spec(Command::RetrySave { id: 1, save_as: false })));
        assert!(!must_be_answered(&spec(Command::Quit)));
    }

    #[test]
    fn only_buttons_that_can_do_something_show() {
        use ToastClickAction as A;
        let all = A::ALL;
        assert!(fitting(&all, None, false).is_empty());
        assert_eq!(fitting(&all, None, true), [A::Close, A::OpenUrl, A::OpenFile, A::CopyUrl]);
        let video = fitting(&all, Some(Path::new("a.mp4")), false);
        assert!(video.contains(&A::DeleteFile) && !video.contains(&A::Annotate) && !video.contains(&A::Nothing));
        assert_eq!(fitting(&[A::CopyImage, A::OpenUrl], Some(Path::new("a.png")), false), [A::CopyImage, A::OpenUrl], "in the order chosen");
    }

    #[test]
    fn errors_get_the_lines_they_need() {
        assert_eq!(body_lines(&"x".repeat(900), 300.0, false), 2);
        assert_eq!(body_lines("short", 300.0, true), 2);
        assert!((4..=8).contains(&body_lines(&"word ".repeat(40), 300.0, true)));
        assert_eq!(body_lines(&"x".repeat(9000), 300.0, true), 8);
    }
}
