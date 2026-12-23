//! "Pin to screen": a borderless floating image.
//!
//! Drag to move (compositor-driven interactive move, so it feels native), wheel to zoom,
//! Ctrl+wheel for opacity, double-click or Esc to close, right-click for actions.
//! On X11, Windows and macOS the window is kept above others; on Wayland the compositor
//! decides (KWin: "Keep Above Others" in the window's own menu, or a window rule).

use gpui::AppContext as _;
use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    App, Bounds, Context, FocusHandle, KeyDownEvent, MouseButton, MouseDownEvent, RenderImage, ScrollWheelEvent, Window, WindowBounds, WindowOptions, canvas, div,
    point, prelude::*, px, size,
};
use image::RgbaImage;

use crate::i18n::tr;
use crate::theme::{Theme, with_alpha};
use crate::ui::widgets::icon_button;

pub struct Pin {
    image: Arc<RgbaImage>,
    render: Arc<RenderImage>,
    zoom: f32,
    opacity: f32,
    /// The image's size in pixels, and the least and most it can be zoomed.
    pixels: (f32, f32),
    zooms: (f32, f32),
    menu: bool,
    path: Option<PathBuf>,
    focus: FocusHandle,
}

impl Pin {
    fn set_zoom(&mut self, z: f32, window: &mut Window) {
        self.zoom = z.clamp(self.zooms.0, self.zooms.1);
        // By the scale of the monitor it is on now.
        let k = self.zoom / window.scale_factor().max(0.5);
        window.resize(size(px(self.pixels.0 * k), px(self.pixels.1 * k)));
    }

    fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let ctrl = ev.keystroke.modifiers.control || ev.keystroke.modifiers.platform;
        match ev.keystroke.key.as_str() {
            "escape" => window.remove_window(),
            "c" if ctrl => self.copy(cx),
            "s" if ctrl => self.save(cx),
            "e" if ctrl => self.edit(window, cx),
            k if crate::ui::keys::zoom_in(k) => self.set_zoom(self.zoom * 1.1, window),
            k if crate::ui::keys::zoom_out(k) => self.set_zoom(self.zoom / 1.1, window),
            "0" => self.set_zoom(1.0, window),
            _ => return,
        }
        cx.notify();
    }

    fn copy(&self, cx: &mut Context<Self>) {
        let img = self.image.clone();
        cx.spawn(async move |_, cx| {
            if let Err(e) = cx.background_spawn(async move { captare_image::encode::encode_png(&img).and_then(captare_capture::clipboard::set_image_png) }).await {
                cx.update(|cx| crate::pipeline::error(tr("Copy failed"), &e, cx));
            }
        })
        .detach();
    }

    fn save(&self, cx: &mut Context<Self>) {
        let img = (*self.image).clone();
        let mut task = crate::state::AppState::config(cx).task.clone();
        task.after_capture = vec![captare_core::AfterCaptureTask::SaveImageToFileAs];
        cx.spawn(async move |_, cx| {
            if let Err(e) = crate::pipeline::process_image(img, Default::default(), task, cx).await {
                cx.update(|cx| crate::pipeline::error(tr("Save failed"), &e, cx));
            }
        })
        .detach();
    }

    /// Annotate. A pinned file is read again, as it can have changed since: saving puts the
    /// result in its place. A picture that is only in this pin stays pinned until the edited
    /// one is done with, so cancelling the editor doesn't lose it.
    fn edit(&self, window: &mut Window, cx: &mut Context<Self>) {
        use crate::ui::editor::EditorMode;
        let (image, path, pin) = (self.image.clone(), self.path.clone(), window.window_handle());
        let task = crate::state::AppState::config(cx).task.clone();
        cx.spawn(async move |_, cx| {
            if let Some(p) = path {
                let p2 = p.clone();
                match cx.background_spawn(async move { captare_image::encode::open(&p2) }).await {
                    Ok(img) => {
                        cx.update(|cx| {
                            drop(crate::ui::editor::open(img, EditorMode::File(p), cx));
                            let _ = pin.update(cx, |_, w, _| w.remove_window());
                        });
                        return;
                    }
                    Err(e) => log::warn!("the pinned file can't be read again, its picture is edited: {e:#}"),
                }
            }
            let rx = cx.update(|cx| crate::ui::editor::open((*image).clone(), EditorMode::Pipeline, cx));
            // (Copied and closed: the pin still has the picture.)
            if let Ok(crate::ui::editor::Edited::Done(img)) = rx.await {
                let mut t = task;
                t.after_capture.retain(|x| *x != captare_core::AfterCaptureTask::AnnotateImage);
                match crate::pipeline::process_image(img, Default::default(), t, cx).await {
                    Ok(_) => cx.update(|cx| {
                        let _ = pin.update(cx, |_, w, _| w.remove_window());
                    }),
                    Err(e) => cx.update(|cx| crate::pipeline::error(tr("Task failed"), &e, cx)),
                }
            }
        })
        .detach();
    }
}

impl Render for Pin {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let img = self.render.clone();
        let opacity = self.opacity;
        let accent = theme.accent;
        let mut root = div()
            .id("pin")
            .track_focus(&self.focus)
            .size_full()
            .relative()
            .opacity(opacity)
            .border_1()
            .border_color(with_alpha(accent, 0.8))
            .on_key_down(cx.listener(|p, ev: &KeyDownEvent, w, cx| p.on_key(ev, w, cx)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|p, ev: &MouseDownEvent, w, cx| {
                    if ev.click_count >= 2 {
                        w.remove_window();
                        return;
                    }
                    p.menu = false;
                    w.start_window_move();
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|p, _, _, cx| {
                    p.menu = !p.menu;
                    cx.notify();
                }),
            )
            .on_scroll_wheel(cx.listener(|p, ev: &ScrollWheelEvent, w, cx| {
                let dy = f32::from(ev.delta.pixel_delta(px(20.0)).y);
                // Ctrl (Cmd on macOS), as for the keys.
                if ev.modifiers.control || ev.modifiers.platform {
                    p.opacity = (p.opacity + if dy > 0.0 { 0.05 } else { -0.05 }).clamp(0.15, 1.0);
                } else {
                    let f = if dy > 0.0 { 1.08 } else { 1.0 / 1.08 };
                    p.set_zoom(p.zoom * f, w);
                }
                cx.notify();
            }))
            .child(
                canvas(
                    |_, _, _| {},
                    move |b, _, window, _| {
                        let _ = window.paint_image(b, b, Default::default(), 0.0, img.clone(), 0, false);
                    },
                )
                .size_full(),
            );
        if self.menu {
            root = root.child(
                div()
                    .absolute()
                    .top(px(6.0))
                    .right(px(6.0))
                    .flex()
                    .gap_0p5()
                    .p_1()
                    .rounded_lg()
                    .bg(with_alpha(theme.bg, 0.95))
                    .border_1()
                    .border_color(theme.border)
                    .shadow_lg()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(icon_button("copy", tr("Copy (Ctrl+C)"), &theme).on_click(cx.listener(|p, _, _, cx| p.copy(cx))))
                    .child(icon_button("save", tr("Save As… (Ctrl+S)"), &theme).on_click(cx.listener(|p, _, _, cx| p.save(cx))))
                    .child(icon_button("edit", tr("Annotate (Ctrl+E)"), &theme).on_click(cx.listener(|p, _, w, cx| p.edit(w, cx))))
                    .child(icon_button("fit", tr("Original Size (0)"), &theme).on_click(cx.listener(|p, _, w, cx| {
                        p.set_zoom(1.0, w);
                        cx.notify();
                    })))
                    .child(icon_button("close", tr("Close (Esc)"), &theme).on_click(cx.listener(|_, _, w, _| w.remove_window()))),
            );
        }
        root
    }
}

/// The image as shown: within the largest texture the GPU takes (16384 pixels a side), as a
/// long scrolling capture is larger. Copy, save and edit use the full image.
fn shown(image: &RgbaImage) -> Arc<RenderImage> {
    crate::images::into_render(captare_image::encode::thumbnail(image, 16000, 16000))
}

/// The window size of an `iw`×`ih` image shown at 1:1 physical pixels at `scale` (HiDPI),
/// shrunk to fit `max`: the size at zoom 1 and the zoom that fits.
fn pin_size((iw, ih): (f32, f32), scale: f32, (maxw, maxh): (f32, f32)) -> ((f32, f32), f32) {
    let scale = scale.max(0.5);
    let base = (iw / scale, ih / scale);
    let fit = (maxw / base.0).min(maxh / base.1).min(1.0);
    (base, fit)
}

/// The least and most a pin of a `w`×`h` image can be zoomed: down to a tenth (or to what
/// fits the screen), up to eight times (or the largest window the GPU takes).
fn zoom_limits((w, h): (f32, f32), fit: f32) -> (f32, f32) {
    (fit.min(0.1), (16000.0 / w.max(h).max(1.0)).clamp(fit, 8.0))
}

pub fn open(image: RgbaImage, path: Option<PathBuf>, cx: &mut App) {
    let (iw, ih) = (image.width() as f32, image.height() as f32);
    let display = crate::ui::window::primary_area(cx);
    let (maxw, maxh) = display.map(|b| (f32::from(b.size.width) * 0.8, f32::from(b.size.height) * 0.8)).unwrap_or((1200.0, 800.0));
    let origin = display.map(|b| b.center()).unwrap_or(point(px(400.0), px(300.0)));
    // Sized for the primary monitor's scale before it opens: a window can only be resized
    // from its top-left corner, which left pins off-centre above 100 %.
    let guess = crate::ui::window::known_layout()
        .and_then(|l| l.monitors.iter().find(|m| m.primary).or(l.monitors.first()).map(|m| m.scale as f32))
        .filter(|s| s.is_finite() && *s > 0.0)
        .unwrap_or(1.0);
    let (base0, fit0) = pin_size((iw, ih), guess, (maxw, maxh));
    let bounds = Bounds::centered_at(origin, size(px(base0.0 * fit0), px(base0.1 * fit0)));
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: None,
        kind: crate::ui::window::tool_kind(),
        is_resizable: false,
        // Tiny pictures too: Windows makes no window narrower than a title bar otherwise.
        window_min_size: Some(size(px(1.0), px(1.0))),
        is_minimizable: false,
        focus: true,
        show: true,
        app_id: Some(format!("{}.Pin", captare_core::APP_ID)),
        icon: crate::icon::window_icon(),
        window_decorations: Some(gpui::WindowDecorations::Client),
        // Ctrl+wheel makes the pin see-through: the desktop shows behind it, not the
        // window's own (opaque) background.
        #[cfg(windows)]
        windows_window_background: gpui::WindowsWindowBackground::Transparent,
        #[cfg(target_os = "linux")]
        linux_window_background: gpui::LinuxWindowBackground::Transparent,
        ..Default::default()
    };
    let render = shown(&image);
    log::debug!("{}pinning an image of {iw}×{ih}", crate::trail::current());
    let res = cx.open_window(opts, move |window, cx| {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        // Show at 1:1 physical pixels on HiDPI outputs; resized (from the top-left) only
        // when the window's scale isn't the one guessed.
        let scale = window.scale_factor();
        let (base, fit) = pin_size((iw, ih), scale, (maxw, maxh));
        if (scale.max(0.5) - guess.max(0.5)).abs() > 0.01 {
            log::debug!("pin opened at scale {scale}, not {guess}: resized");
            window.resize(size(px(base.0 * fit), px(base.1 * fit)));
        }
        cx.new(|_| Pin { image: Arc::new(image), render, zoom: fit, opacity: 1.0, pixels: (iw, ih), zooms: zoom_limits((iw, ih), fit), menu: false, path, focus })
    });
    match res {
        Ok(h) => {
            // Forget the pins closed since (each one's own Esc or Close).
            let mut pins = PINS.with(|p| std::mem::take(&mut *p.borrow_mut()));
            pins.retain(|p| p.update(cx, |_, _, _| ()).is_ok());
            pins.push(h.into());
            PINS.with(|p| p.borrow_mut().extend(pins));
        }
        Err(e) => crate::pipeline::error(tr("Cannot open the window"), &e, cx),
    }
}

thread_local! {
    static PINS: std::cell::RefCell<Vec<gpui::AnyWindowHandle>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Close every pinned image.
pub fn close_all(cx: &mut App) {
    let pins = PINS.with(|p| std::mem::take(&mut *p.borrow_mut()));
    log::debug!("closing every pinned image");
    for h in pins {
        let _ = h.update(cx, |_, w, _| w.remove_window());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins_show_physical_pixels_and_fit_the_screen() {
        // 100 %: as it is.
        assert_eq!(pin_size((800.0, 600.0), 1.0, (1536.0, 864.0)), ((800.0, 600.0), 1.0));
        // 200 %: half the window size, still 1:1 on the screen.
        assert_eq!(pin_size((800.0, 600.0), 2.0, (1536.0, 864.0)), ((400.0, 300.0), 1.0));
        // Too big: shrunk to fit.
        let ((w, h), fit) = pin_size((4000.0, 1000.0), 1.0, (2000.0, 800.0));
        assert_eq!((w, h, fit), (4000.0, 1000.0, 0.5));
    }

    #[test]
    fn zooming_never_jumps_or_outgrows_the_gpu() {
        assert_eq!(zoom_limits((800.0, 600.0), 1.0), (0.1, 8.0));
        // A long scrolling capture that fits only at 5 %: zooming out doesn't enlarge it.
        let (min, max) = zoom_limits((1000.0, 16000.0), 0.05);
        assert_eq!((min, max), (0.05, 1.0));
        assert!(zoom_limits((1000.0, 60000.0), 0.3).1 >= 0.3);
    }

    #[test]
    fn long_images_fit_a_texture() {
        let s = shown(&RgbaImage::new(40, 20000)).size(0);
        assert_eq!((s.width.0, s.height.0), (32, 16000));
        let s = shown(&RgbaImage::new(300, 200)).size(0);
        assert_eq!((s.width.0, s.height.0), (300, 200));
    }
}
