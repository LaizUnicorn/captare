//! The webcam in a small window while recording. It is part of what is recorded, and can be
//! dragged where it is wanted.

use std::sync::{Arc, Mutex};

use captare_capture::webcam::{self, Webcam};
use captare_core::Rect;
use captare_core::config::{Corner, Webcam as Settings};
use gpui::{AnyWindowHandle, App, AppContext as _, Bounds, Context, Corners, MouseButton, Pixels, RenderImage, Window, WindowBounds, WindowOptions, canvas, div, point, prelude::*, px, size};

use crate::i18n::tr;
use crate::theme::Theme;

/// Away from the edges of what is recorded.
#[cfg(test)]
const GAP: f32 = 16.0;

/// Ends the camera; empty until it is open.
type Stop = Arc<Mutex<Option<Box<dyn Fn() + Send>>>>;

struct Cam {
    round: bool,
    shown: Option<Arc<RenderImage>>,
    /// The one before, still on the screen while the next is drawn.
    old: Option<Arc<RenderImage>>,
    /// Lets the camera go: when the window closes.
    stop: Stop,
}

impl Drop for Cam {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.lock().unwrap_or_else(|e| e.into_inner()).take() {
            // Off this thread: it waits for the helper to end.
            std::thread::spawn(stop);
        }
    }
}

/// Where a `w`×`h` window goes in `area`, inside the screen's `free` part of it.
fn place_with_margin(area: Bounds<Pixels>, free: Bounds<Pixels>, corner: Corner, (w, h): (f32, f32), gap: f32) -> Bounds<Pixels> {
    let b = area.intersect(&free);
    let b = if b.size.width <= px(0.0) || b.size.height <= px(0.0) { free } else { b };
    let (left, top) = (b.left() + px(gap), b.top() + px(gap));
    let (right, bottom) = (b.right() - px(w + gap), b.bottom() - px(h + gap));
    let (x, y) = match corner {
        Corner::TopLeft => (left, top),
        Corner::TopRight => (right, top),
        Corner::BottomLeft => (left, bottom),
        Corner::BottomRight => (right, bottom),
    };
    // A small area: from its corner on.
    Bounds::new(point(x.max(b.left()), y.max(b.top())), size(px(w), px(h)))
}

#[cfg(test)]
fn place(area: Bounds<Pixels>, free: Bounds<Pixels>, corner: Corner, (w, h): (f32, f32)) -> Bounds<Pixels> {
    place_with_margin(area, free, corner, (w, h), GAP)
}

/// Show the webcam over `area` (the primary monitor when it isn't known), if the settings say
/// so and it isn't blocked.
pub fn open(s: &Settings, area: Option<Rect>, cx: &mut App) -> Option<AnyWindowHandle> {
    if !s.show {
        return None;
    }
    if webcam::blocked() {
        log::info!("the webcam is not shown: it is blocked in the settings");
        return None;
    }
    let layout = crate::ui::window::known_layout();
    let monitor = layout.as_ref().and_then(|l| match area {
        Some(r) => l.monitor_at(r.x + r.w / 2, r.y + r.h / 2),
        None => l.monitors.iter().find(|m| m.primary).or(l.monitors.first()),
    });
    let screen = monitor.map(crate::ui::window::monitor_area).or_else(|| crate::ui::window::primary_area(cx))?;
    let within = match (area, monitor) {
        (Some(r), Some(m)) => crate::ui::window::window_area(m, r),
        _ => screen,
    };
    let w = if s.width_percent > 0 {
        (f32::from(within.size.width) * s.width_percent.clamp(5, 50) as f32 / 100.0).clamp(80.0, 800.0)
    } else {
        s.size.clamp(80, 800) as f32
    };
    let h = if s.round { w } else { w * 0.75 };
    let margin = s.margin.min(200) as f32;
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(place_with_margin(within, screen, s.corner, (w, h), margin))),
        titlebar: None,
        kind: crate::ui::window::tool_kind(),
        focus: false,
        show: true,
        is_resizable: false,
        is_minimizable: false,
        window_min_size: Some(size(px(1.0), px(1.0))),
        app_id: Some(format!("{}.Webcam", captare_core::APP_ID)),
        display_id: monitor.and_then(|m| crate::ui::overlay::match_display(&cx.displays(), m)),
        icon: crate::icon::window_icon(),
        window_decorations: Some(gpui::WindowDecorations::Client),
        #[cfg(windows)]
        windows_window_background: gpui::WindowsWindowBackground::Transparent,
        #[cfg(target_os = "linux")]
        linux_window_background: gpui::LinuxWindowBackground::Transparent,
        ..Default::default()
    };
    let round = s.round;
    let device = s.device.id.clone();
    let made = cx.open_window(opts, move |window, cx| {
        // Enough pixels for the window at its scale, and no more.
        let width = (w * window.scale_factor()).ceil() as u32;
        // A round one is cut from a wider picture.
        let width = if round { width * 4 / 3 } else { width };
        cx.new(|cx| {
            let stop = Arc::new(Mutex::new(None));
            watch(device, width, stop.clone(), cx);
            Cam { round, shown: None, old: None, stop }
        })
    });
    match made {
        Ok(h) => {
            #[cfg(windows)]
            if let Some(hwnd) = h.update(cx, |_, window, _| crate::ui::overlay::win32_handle(window)).ok().flatten() {
                cx.spawn(async move |_| captare_capture::frameless_window(hwnd)).detach();
            }
            Some(h.into())
        }
        Err(e) => {
            log::warn!("no window for the webcam: {e:#}");
            None
        }
    }
}

/// Read the camera on a thread of its own and show its newest picture.
fn watch(device: String, width: u32, stop: Stop, cx: &mut Context<Cam>) {
    // One picture waits at most: when drawing is slower than the camera, some are left out.
    let (tx, rx) = smol::channel::bounded::<anyhow::Result<Arc<RenderImage>>>(1);
    let alive = Arc::downgrade(&stop);
    let read = move || {
        let mut cam = match Webcam::open(&device, width) {
            Ok(c) => c,
            Err(e) => return drop(tx.send_blocking(Err(e))),
        };
        // The window was closed while it opened.
        let Some(slot) = alive.upgrade() else { return };
        *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(cam.stopper()));
        drop(slot);
        loop {
            // (Pictures are BGRA, as the renderer wants them.)
            let picture = cam.picture().and_then(|(w, h, px)| {
                let img = image::RgbaImage::from_raw(w, h, px).ok_or_else(|| anyhow::anyhow!("a broken picture from the webcam"))?;
                Ok(Arc::new(RenderImage::new(vec![image::Frame::new(img)])))
            });
            let failed = picture.is_err();
            match tx.try_send(picture) {
                Err(smol::channel::TrySendError::Full(p)) if failed => return drop(tx.send_blocking(p)),
                Err(smol::channel::TrySendError::Closed(_)) => return,
                _ if failed => return,
                _ => {}
            }
        }
    };
    if let Err(e) = std::thread::Builder::new().name("captare-webcam".into()).spawn(read) {
        log::warn!("the webcam can't be read: {e}");
    }
    cx.spawn(async move |this, cx| {
        while let Ok(p) = rx.recv().await {
            let r = this.update(cx, |c, cx| match p {
                Ok(p) => {
                    let before = c.shown.replace(p);
                    if let Some(o) = std::mem::replace(&mut c.old, before) {
                        cx.drop_image(o, None);
                    }
                    cx.notify();
                }
                Err(e) => {
                    // Blocked meanwhile: that was the wish. The window goes, not a black hole.
                    if webcam::blocked() {
                        log::info!("the webcam was blocked while it was shown");
                    } else {
                        crate::pipeline::error(tr("The webcam can't be shown"), &e, cx);
                    }
                    c.shown = None;
                    cx.notify();
                }
            });
            if r.is_err() {
                break;
            }
        }
    })
    .detach();
}

/// The part of a `w`×`h` picture's rectangle that fills `b`, cut at the sides that are too much.
fn cover(b: Bounds<Pixels>, (w, h): (f32, f32)) -> Bounds<Pixels> {
    let k = (f32::from(b.size.width) / w).max(f32::from(b.size.height) / h);
    Bounds::centered_at(b.center(), size(px(w * k), px(h * k)))
}

impl Render for Cam {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx);
        let (radius, round) = (t.radius, self.round);
        // Nothing to show (yet, or any more): nothing in the video either.
        let Some(img) = self.shown.clone() else { return div().id("webcam").size_full() };
        div().id("webcam").size_full().cursor_move().on_mouse_down(MouseButton::Left, |_, w, _| w.start_window_move()).child(
            canvas(
                |_, _, _| {},
                move |b, _, window, _| {
                    let s = img.size(0);
                    let whole = cover(b, (s.width.0 as f32, s.height.0 as f32));
                    let r = if round { b.size.width.min(b.size.height) / 2.0 } else { px(radius) };
                    let _ = window.paint_image(b, whole, Corners::all(r), 0.0, img.clone(), 0, false);
                },
            )
            .size_full(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
    }

    #[test]
    fn it_sits_in_the_corner_of_what_is_recorded() {
        let screen = b(0.0, 0.0, 1920.0, 1080.0);
        assert_eq!(place(screen, screen, Corner::BottomRight, (200.0, 200.0)), b(1704.0, 864.0, 200.0, 200.0));
        assert_eq!(place(b(100.0, 50.0, 800.0, 600.0), screen, Corner::TopLeft, (200.0, 150.0)), b(116.0, 66.0, 200.0, 150.0));
        // Partly off the screen: in the part that is seen.
        assert_eq!(place(b(-300.0, 0.0, 800.0, 600.0), screen, Corner::BottomLeft, (200.0, 200.0)), b(16.0, 384.0, 200.0, 200.0));
        // Smaller than the webcam, and gone: still on the screen.
        assert_eq!(place(b(500.0, 500.0, 100.0, 100.0), screen, Corner::BottomRight, (200.0, 200.0)).origin, point(px(500.0), px(500.0)));
        assert_eq!(place(b(5000.0, 0.0, 100.0, 100.0), screen, Corner::TopLeft, (200.0, 200.0)).origin, point(px(16.0), px(16.0)));
    }

    #[test]
    fn the_picture_fills_its_window() {
        assert_eq!(cover(b(0.0, 0.0, 300.0, 300.0), (640.0, 480.0)), b(-50.0, 0.0, 400.0, 300.0));
        assert_eq!(cover(b(0.0, 0.0, 400.0, 300.0), (640.0, 480.0)), b(0.0, 0.0, 400.0, 300.0));
    }
}
