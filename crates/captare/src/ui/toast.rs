//! Captare's notification pop-up (ShareX's toast window): title, text, a preview of the
//! picture, buttons, and a click action per mouse button. It shows on the chosen screen
//! and corner, stacks with the others there, stays while the pointer is over it and
//! fades out. It never takes the focus.
//!
//! Where a pop-up cannot be placed (Wayland without layer-shell, e.g. GNOME) the
//! system's notifications are used instead (see [`available`]).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use captare_core::config::{NotificationSettings, ToastClickAction, ToastPlacement, ToastScreen};
use gpui::{App, Bounds, Context, Global, MouseButton, Pixels, Window, WindowBounds, WindowHandle, WindowKind, WindowOptions, div, img, point, prelude::*, px, size};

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
    /// An error: shown longer, with the error colour, even when notifications are off.
    pub error: bool,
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

pub fn show(spec: Spec, cx: &mut App) {
    let s = AppState::config(cx).notifications.clone();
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
        + image_h.map(|h| h + 8.0).unwrap_or(0.0)
        + if spec.buttons.is_empty() { 0.0 } else { 8.0 + BUTTONS_H }
        + PAD;
    let (area, display_id) = screen_area(s.screen, cx);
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
    #[cfg(target_os = "linux")]
    if captare_capture::has_layer_shell() {
        use gpui::layer_shell::{Anchor, KeyboardInteractivity, Layer, LayerShellOptions};
        kind = WindowKind::LayerShell(LayerShellOptions {
            namespace: "captare-notification".into(),
            layer: Layer::Overlay,
            anchor: Anchor::TOP | Anchor::LEFT,
            exclusive_zone: None,
            exclusive_edge: None,
            margin: Some((px((y - ay).max(0.0)), px(0.0), px(0.0), px((x - ax).max(0.0)))),
            keyboard_interactivity: KeyboardInteractivity::None,
        });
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
        cx.new(|cx| Toast::new(spec, image_h, lines, &s, handle, cx))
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
fn screen_area(screen: ToastScreen, cx: &App) -> (Bounds<Pixels>, Option<gpui::DisplayId>) {
    #[cfg(windows)]
    {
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
    #[cfg(not(windows))]
    let _ = screen;
    (crate::ui::window::primary_area(cx).unwrap_or_else(|| Bounds::new(point(px(0.0), px(0.0)), size(px(1280.0), px(720.0)))), None)
}

pub struct Toast {
    /// Its own window, to close it.
    handle: gpui::AnyWindowHandle,
    spec: Spec,
    image_h: Option<f32>,
    /// Lines of text shown.
    lines: usize,
    /// Time left before it starts fading (and then fades).
    left: Duration,
    fade: Duration,
    auto_hide: bool,
    hovered: bool,
    opacity: f32,
    left_click: ToastClickAction,
    right_click: ToastClickAction,
    middle_click: ToastClickAction,
}

impl Toast {
    fn new(spec: Spec, image_h: Option<f32>, lines: usize, s: &NotificationSettings, handle: gpui::AnyWindowHandle, cx: &mut Context<Self>) -> Self {
        let fade = Duration::from_secs_f32(s.fade.clamp(0.0, 10.0));
        // Errors stay longer: they have more to read.
        let stay = s.duration.clamp(0.5, 120.0) * if spec.error { 2.5 } else { 1.0 };
        cx.spawn(async move |this, cx| {
            let mut last = Instant::now();
            loop {
                cx.background_executor().timer(Duration::from_millis(40)).await;
                let now = Instant::now();
                let dt = now - last;
                last = now;
                let done = this.update(cx, |t, cx| t.tick(dt, cx));
                match done {
                    Ok(false) => {}
                    _ => break,
                }
            }
        })
        .detach();
        Toast {
            handle,
            spec,
            image_h,
            lines,
            left: Duration::from_secs_f32(stay) + fade,
            fade,
            auto_hide: s.auto_hide,
            hovered: false,
            opacity: 1.0,
            left_click: s.left_click,
            right_click: s.right_click,
            middle_click: s.middle_click,
        }
    }

    /// Count down (not while the pointer is over it) and fade; `true` once closed.
    fn tick(&mut self, dt: Duration, cx: &mut Context<Self>) -> bool {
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

fn is_image(p: &Path) -> bool {
    matches!(
        p.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).as_deref(),
        Some("png" | "jpg" | "jpeg" | "webp" | "bmp" | "gif" | "tif" | "tiff" | "ico" | "avif")
    )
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
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                this.hovered = *hovered;
                cx.notify();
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
                .child(icon(if self.spec.error { "info" } else { "check" }, accent, 16.0))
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
        if !self.spec.body.is_empty() {
            root = root.child(div().flex_none().mt(px(4.0)).h(px(self.lines as f32 * LINE_H)).overflow_hidden().line_height(px(LINE_H)).line_clamp(self.lines).text_ellipsis().text_xs().text_color(t.text_muted).child(crate::ui::widgets::soft_wrap(&self.spec.body)));
        }
        if let (Some(p), Some(h)) = (self.spec.image.clone(), self.image_h) {
            root = root.child(
                div().flex_none().mt(px(8.0)).h(px(h)).w_full().flex().items_center().justify_center().rounded(px(6.0)).bg(t.bg_alt).overflow_hidden().child(img(p).max_w_full().max_h_full()),
            );
        }
        if !self.spec.buttons.is_empty() {
            let mut row = div().flex().flex_none().w_full().min_w_0().mt(px(8.0)).h(px(BUTTONS_H)).gap_2();
            for (i, (cmd, label)) in self.spec.buttons.iter().enumerate() {
                let cmd = cmd.clone();
                row = row.child(
                    // Too little room for all of them: the labels are shortened.
                    button(("toast-btn", i), "", if i == 0 { ButtonKind::Primary } else { ButtonKind::Normal }, &t).gap_0().flex_shrink(1.0).min_w_0().child(div().min_w_0().truncate().child(label.clone())).h(px(BUTTONS_H)).on_mouse_down(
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
    fn errors_get_the_lines_they_need() {
        assert_eq!(body_lines(&"x".repeat(900), 300.0, false), 2);
        assert_eq!(body_lines("short", 300.0, true), 2);
        assert!((4..=8).contains(&body_lines(&"word ".repeat(40), 300.0, true)));
        assert_eq!(body_lines(&"x".repeat(9000), 300.0, true), 8);
    }
}
