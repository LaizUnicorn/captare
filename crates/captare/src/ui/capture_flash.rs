//! The "screenshot taken" animation (Settings → Capture → Capture Animation): a brief
//! white flash and a fading accent outline over what was just captured. The region
//! overlay already flashes its selection while closing; this covers the captures that
//! open no overlay (full screen, monitor, active window, last and custom region), which
//! gave no visual sign at all.
//!
//! One borderless, transparent, unfocused window per monitor touched, closed when the
//! animation ends (~0.4 s); nothing is kept running. On Windows the window is click-through,
//! never activated and left out of screenshots and recordings (a capture taken during the
//! fade doesn't contain it). On Linux it is click-through too, and drawn only where
//! layer-shell overlays exist (KDE Plasma, wlroots compositors, Hyprland, niri, COSMIC):
//! elsewhere a window could take the keyboard focus, so there is no animation there.

use std::time::{Duration, Instant};

use captare_core::Rect;
use gpui::{App, Bounds, Context, IntoElement, Pixels, Render, Window, WindowBackgroundAppearance, WindowBounds, WindowKind, WindowOptions, canvas, div, prelude::*, px};

use crate::theme::{Theme, with_alpha};

/// Whole animation.
const DURATION: Duration = Duration::from_millis(420);
/// The white flash fades out over the first part.
const FLASH: f32 = 0.45;

/// [`DURATION`], or a test's (`CAPTARE_TEST_FLASH_VISIBLE=<ms>`, debug builds).
fn duration() -> Duration {
    crate::debug_hooks::parse::<u64>(crate::debug_hooks::FLASH_VISIBLE).map(Duration::from_millis).unwrap_or(DURATION)
}

struct FlashView {
    /// Captured areas in this window's coordinates.
    areas: Vec<Bounds<Pixels>>,
    start: Instant,
}

impl Render for FlashView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = (self.start.elapsed().as_secs_f32() / duration().as_secs_f32()).min(1.0);
        // Drawn until the end; a timer in `show` closes the window (closing it from inside
        // a draw made gpui log "window not found").
        if t < 1.0 {
            window.request_animation_frame();
        }
        let accent = Theme::get(cx).accent;
        let areas = self.areas.clone();
        // Ease out: quick flash, gentle fade.
        let flash = 0.38 * (1.0 - (t / FLASH).min(1.0)).powi(2);
        let outline = (1.0 - t).powf(1.5);
        div().size_full().child(
            canvas(
                |_, _, _| {},
                move |_, _, window, _| {
                    for a in &areas {
                        if flash > 0.0 {
                            window.paint_quad(gpui::PaintQuad::new(*a).background(with_alpha(gpui::rgb(0xffffff), flash)));
                        }
                        let inner = a.dilate(px(-1.5));
                        window.paint_quad(crate::ui::widgets::outline(inner, with_alpha(accent, 0.9 * outline), gpui::BorderStyle::Solid).border_widths(px(3.0)));
                    }
                },
            )
            .size_full(),
        )
    }
}

/// Play the animation over `areas` (global logical rectangles), when it is turned on
/// (`on`: the capture animation setting, the workflow's own when it has one).
pub fn show(areas: &[Rect], on: bool, cx: &mut App) {
    if !on || areas.is_empty() {
        return;
    }
    #[cfg(target_os = "linux")]
    if captare_capture::overlay_surface() != captare_capture::OverlaySurface::LayerShell {
        return;
    }
    if cfg!(not(any(windows, target_os = "linux"))) {
        return;
    }
    let Some(layout) = crate::ui::window::known_layout() else { return };
    let displays = cx.displays();
    for mon in &layout.monitors {
        let m = mon.logical;
        let local: Vec<Bounds<Pixels>> = areas
            .iter()
            .filter_map(|a| a.intersect(&m))
            .map(|r| crate::ui::window::window_area(mon, Rect::new(r.x - m.x, r.y - m.y, r.w, r.h)))
            .collect();
        if local.is_empty() {
            continue;
        }
        let bounds = crate::ui::window::monitor_area(mon);
        let opts = options(bounds, crate::ui::overlay::match_display(&displays, mon));
        let opened = cx.open_window(opts, |window, cx| {
            window.set_background_appearance(WindowBackgroundAppearance::Transparent);
            cx.new(|_| FlashView { areas: local, start: Instant::now() })
        });
        match opened {
            Ok(h) => {
                // Clicks and the wheel go through to the programs under it: it covers the
                // whole monitor for over half a second, and on Linux it would otherwise
                // take them (an empty input region takes no input at all).
                #[cfg(target_os = "linux")]
                let _ = h.update(cx, |_, window, _| window.set_input_region(Some(&[])));
                // Outside the window update: the call moves the window (see raise_overlay).
                #[cfg(windows)]
                if let Some(hwnd) = h.update(cx, |_, window, _| crate::ui::overlay::win32_handle(window)).ok().flatten() {
                    let hide = !crate::debug_hooks::flash_visible_to_capture();
                    cx.spawn(async move |_| captare_capture::passive_overlay(hwnd, hide)).detach();
                }
                cx.spawn(async move |cx| {
                    cx.background_executor().timer(duration() + Duration::from_millis(150)).await;
                    let _ = h.update(cx, |_, window, _| window.remove_window());
                })
                .detach();
            }
            Err(e) => log::debug!("no capture animation on {}: {e:#}", mon.name),
        }
    }
}

fn options(bounds: Bounds<Pixels>, display_id: Option<gpui::DisplayId>) -> WindowOptions {
    #[cfg(not(target_os = "linux"))]
    let kind = WindowKind::PopUp;
    #[cfg(target_os = "linux")]
    let kind = {
        use gpui::layer_shell::{Anchor, KeyboardInteractivity, Layer, LayerShellOptions};
        WindowKind::LayerShell(LayerShellOptions {
            namespace: captare_capture::layer_namespace("captare-flash"),
            layer: Layer::Overlay,
            anchor: Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT,
            exclusive_zone: Some(px(-1.0)),
            exclusive_edge: None,
            margin: None,
            // Never takes the keyboard.
            keyboard_interactivity: KeyboardInteractivity::None,
        })
    };
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: None,
        focus: false,
        show: true,
        kind,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        display_id,
        app_id: Some(captare_core::APP_ID.to_string()),
        // It never has the focus, and gpui draws such windows at 30 frames a second.
        inactive_frame_interval: None,
        #[cfg(windows)]
        windows_window_background: gpui::WindowsWindowBackground::Transparent,
        window_decorations: Some(gpui::WindowDecorations::Client),
        #[cfg(target_os = "linux")]
        linux_window_background: gpui::LinuxWindowBackground::Transparent,
        ..Default::default()
    }
}
