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

use captare_core::config::{Corner, PinSettings};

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
    look: PinSettings,
}

/// Room around the border for the shadow, in points.
const SHADOW: f32 = 16.0;

/// What is around the picture on each side, in points: the shadow's room and the border.
/// Whole pixels, so the picture stays sharp.
fn frame(look: &PinSettings, scale: f32) -> (f32, f32) {
    let scale = scale.max(0.5);
    let whole = |v: f32| (v * scale).round() / scale;
    (if look.shadow { whole(SHADOW) } else { 0.0 }, whole(look.border.min(20) as f32))
}

/// The top left of a pin of `size` in the area `b`: in `corner`, else the middle.
fn place(b: Bounds<gpui::Pixels>, size: gpui::Size<gpui::Pixels>, corner: Option<Corner>, shadow: bool) -> gpui::Point<gpui::Pixels> {
    let gap = px(if shadow { 0.0 } else { 10.0 });
    let (left, top) = (b.origin.x + gap, b.origin.y + gap);
    let (right, bottom) = (b.right() - size.width - gap, b.bottom() - size.height - gap);
    match corner {
        None => Bounds::centered_at(b.center(), size).origin,
        Some(Corner::TopLeft) => point(left, top),
        Some(Corner::TopRight) => point(right, top),
        Some(Corner::BottomLeft) => point(left, bottom),
        Some(Corner::BottomRight) => point(right, bottom),
    }
}

impl Pin {
    fn set_zoom(&mut self, z: f32, window: &mut Window) {
        let old_b = window.bounds();
        self.zoom = z.clamp(self.zooms.0, self.zooms.1);
        // By the scale of the monitor it is on now.
        let scale = window.scale_factor();
        let k = self.zoom / scale.max(0.5);
        let (room, border) = frame(&self.look, scale);
        let more = 2.0 * (room + border);
        let new_size = size(px(self.pixels.0 * k + more), px(self.pixels.1 * k + more));
        window.resize(new_size);
        let _ = (old_b, self.look.keep_center_location);
    }

    fn zoom_factor(&self) -> f32 {
        1.0 + self.look.scale_step.clamp(1, 100) as f32 / 100.0
    }

    fn opacity_delta(&self) -> f32 {
        self.look.opacity_step.clamp(1, 50) as f32 / 100.0
    }

    fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let ctrl = ev.keystroke.modifiers.control || ev.keystroke.modifiers.platform;
        match ev.keystroke.key.as_str() {
            "escape" => window.remove_window(),
            "c" if ctrl => self.copy(cx),
            "s" if ctrl => self.save(cx),
            "e" if ctrl => self.edit(window, cx),
            k if crate::ui::keys::zoom_in(k) => self.set_zoom(self.zoom * self.zoom_factor(), window),
            k if crate::ui::keys::zoom_out(k) => self.set_zoom(self.zoom / self.zoom_factor(), window),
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
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let img = self.render.clone();
        let opacity = self.opacity;
        let accent = theme.accent;
        let (room, border) = frame(&self.look, window.scale_factor());
        let mut root = div()
            .id("pin")
            .track_focus(&self.focus)
            .size_full()
            .relative()
            .opacity(opacity)
            .p(px(room))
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
                // Sideways or empty scrolls change nothing.
                if dy == 0.0 {
                    return;
                }
                // Ctrl (Cmd on macOS), as for the keys.
                if ev.modifiers.control || ev.modifiers.platform {
                    let step = p.opacity_delta();
                    p.opacity = (p.opacity + if dy > 0.0 { step } else { -step }).clamp(0.15, 1.0);
                } else {
                    let f = if dy > 0.0 { p.zoom_factor() } else { 1.0 / p.zoom_factor() };
                    p.set_zoom(p.zoom * f, w);
                }
                cx.notify();
            }))
            .child(
                div()
                    .size_full()
                    .when_some(self.look.background_color, |d, bg| d.bg(gpui::rgba(u32::from_be_bytes(bg.0))))
                    .when(border > 0.0, |d| {
                        let bc = self.look.border_color.map(|c| gpui::rgba(u32::from_be_bytes(c.0))).unwrap_or_else(|| with_alpha(accent, 0.8));
                        d.border(px(border)).border_color(bc)
                    })
                    .when(room > 0.0, |d| {
                        d.shadow(vec![gpui::BoxShadow { color: gpui::hsla(0.0, 0.0, 0.0, 0.5).into(), offset: point(px(0.0), px(2.0)), blur_radius: px(10.0), spread_radius: px(0.0), inset: false }])
                    })
                    .child(
                        canvas(
                            |_, _, _| {},
                            move |b, _, window, _| {
                                let _ = window.paint_image(b, b, Default::default(), 0.0, img.clone(), 0, false);
                            },
                        )
                        .size_full(),
                    ),
            );
        if self.menu {
            root = root.child(
                div()
                    .absolute()
                    .top(px(6.0 + room))
                    .right(px(6.0 + room))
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
    let look = crate::state::AppState::config(cx).pin.clone();
    let wanted = look.scale.clamp(10, 800) as f32 / 100.0;
    // Sized for the primary monitor's scale before it opens: a window can only be resized
    // from its top-left corner, which left pins off-centre above 100 %.
    let guess = crate::ui::window::known_layout()
        .and_then(|l| l.monitors.iter().find(|m| m.primary).or(l.monitors.first()).map(|m| m.scale as f32))
        .filter(|s| s.is_finite() && *s > 0.0)
        .unwrap_or(1.0);
    let (base0, fit0) = pin_size((iw, ih), guess, (maxw, maxh));
    let shape = look.clone();
    let outer = move |base: (f32, f32), zoom: f32, scale: f32| {
        let (room, border) = frame(&shape, scale);
        size(px(base.0 * zoom + 2.0 * (room + border)), px(base.1 * zoom + 2.0 * (room + border)))
    };
    let start = |fit: f32, base: (f32, f32)| wanted.min((maxw / base.0).min(maxh / base.1).max(fit));
    let whole = outer(base0, start(fit0, base0), guess);
    let bounds = match display {
        Some(b) => Bounds::new(place(b, whole, look.corner, look.shadow), whole),
        None => Bounds::centered_at(point(px(400.0), px(300.0)), whole),
    };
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
        let zoom = start(fit, base);
        if (scale.max(0.5) - guess.max(0.5)).abs() > 0.01 {
            log::debug!("pin opened at scale {scale}, not {guess}: resized");
            window.resize(outer(base, zoom, scale));
        }
        let opacity = look.opacity.clamp(15, 100) as f32 / 100.0;
        cx.new(|_| Pin { image: Arc::new(image), render, zoom, opacity, pixels: (iw, ih), zooms: zoom_limits((iw, ih), fit), menu: false, path, focus, look })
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

/// Pin a stored copy (from an archive or backup) without linking back to the file path, so
/// Annotate never overwrites a mirror backup or saves edits into Captare's scratch directory.
pub fn open_copy(path: PathBuf, cx: &mut App) {
    cx.spawn(async move |cx| {
        let p = path.clone();
        let r = cx.background_spawn(async move { captare_image::encode::open(&p) }).await;
        cx.update(|cx| match r {
            Ok(img) => open(img, None, cx),
            Err(e) => crate::pipeline::error(tr("Cannot open image"), &e, cx),
        });
    })
    .detach();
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
    fn pins_open_in_a_corner() {
        let b = Bounds::new(point(px(100.0), px(0.0)), size(px(1000.0), px(600.0)));
        let s = size(px(200.0), px(100.0));
        assert_eq!(place(b, s, None, false), point(px(500.0), px(250.0)));
        assert_eq!(place(b, s, Some(Corner::TopLeft), false), point(px(110.0), px(10.0)));
        assert_eq!(place(b, s, Some(Corner::BottomRight), true), point(px(900.0), px(500.0)));
        // The frame is whole pixels at any scale.
        let look = PinSettings { border: 1, shadow: true, ..Default::default() };
        for scale in [1.0, 1.25, 1.5, 1.75, 2.0] {
            let (room, border) = frame(&look, scale);
            assert!(((room * scale).fract()).abs() < 1e-3 && ((border * scale).fract()).abs() < 1e-3 && border > 0.0, "{scale}");
        }
        assert_eq!(frame(&PinSettings { border: 0, ..Default::default() }, 1.25), (0.0, 0.0));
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
