//! Zoom and pan for the history preview: mouse wheel, Ctrl + trackpad scroll and
//! trackpad pinch zoom around the pointer; trackpad scroll and dragging pan; `+`/`-`,
//! `0` (fit) and `1` (actual size) from the keyboard.

use super::*;
use gpui::{Bounds, Pixels, Point};
use std::cell::Cell;
use std::rc::Rc;

use captare_core::config::{PreviewQuality, ResolutionFilter};

/// Most zoomed-in scale, in actual-size multiples.
const MAX_ZOOM: f32 = 32.0;
/// Zoom factor of one wheel notch or `+`/`-` key press.
const STEP: f32 = 1.25;
/// Trackpad scroll distance (logical px) that zooms by a factor of e with Ctrl held.
const CTRL_SCROLL_PX: f32 = 220.0;
/// Room kept around a fitted image (horizontal for the arrows, vertical), logical px.
pub(super) const FIT_MARGIN: (f32, f32) = (84.0, 16.0);
/// Pointer travel before a press on the image becomes a drag instead of a click.
const DRAG_SLOP: f32 = 4.0;
/// Most pixels of a copy made for the preview (64 MB).
const FINE_MAX_PIXELS: u64 = 16 * 1024 * 1024;
/// Largest picture shrunk smoothly for the preview (it is decoded for that, 256 MB); larger
/// ones are left to the graphics card.
const DOWN_MAX_SOURCE_PIXELS: u64 = 4 * FINE_MAX_PIXELS;
/// Largest whole enlargement of a zoomed-in copy.
const BLOCKS_MAX_FACTOR: u32 = 8;
/// How long the view stays at one size before a copy for it is made (while the window is
/// resized or the wheel turns, none is).
const FINE_SETTLE: std::time::Duration = std::time::Duration::from_millis(120);

/// A copy of the shown picture made for the size it is shown at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fine {
    /// Shrunk smoothly to exactly these screen pixels: the graphics card skips pixels when it
    /// shrinks a picture, which roughens text and thin lines.
    Down(u32, u32),
    /// Each pixel made a k×k block, so zooming in shows crisp pixels instead of a smear.
    Blocks(u32),
}

/// The copy a picture of `img` pixels needs when it is shown at `ratio` screen pixels per
/// picture pixel; `None` where it is drawn as it is (at its own size, or as the settings say).
fn fine_copy(ratio: f32, img: (f32, f32), quality: PreviewQuality, zoomed: ResolutionFilter) -> Option<Fine> {
    if !ratio.is_finite() || ratio <= 0.0 {
        return None;
    }
    let (w, h) = (img.0.max(1.0) as u64, img.1.max(1.0) as u64);
    if ratio < 0.995 {
        if quality != PreviewQuality::High || w * h > DOWN_MAX_SOURCE_PIXELS {
            return None;
        }
        let side = |v: u64| ((v as f32 * ratio).round() as u32).max(1);
        return Some(Fine::Down(side(w), side(h)));
    }
    if ratio < 2.0 || zoomed != ResolutionFilter::Sharp {
        return None;
    }
    let mut k = (ratio.floor() as u32).min(BLOCKS_MAX_FACTOR);
    while k >= 2 && w * h * u64::from(k * k) > FINE_MAX_PIXELS {
        k -= 1;
    }
    (k >= 2).then_some(Fine::Blocks(k))
}

/// The copy of the shown picture (`image` is `None` while it is made).
pub(super) struct FineCopy {
    path: std::path::PathBuf,
    want: Fine,
    image: Option<std::sync::Arc<gpui::RenderImage>>,
    /// The copy for the previous size, shown until `image` is made.
    shown: Option<std::sync::Arc<gpui::RenderImage>>,
}

/// Pure zoom state: `scale` is logical pixels per image pixel (`None` = fit to the
/// view); `pan` offsets the image centre from the view centre in logical pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Zoom {
    pub scale: Option<f32>,
    pub pan: (f32, f32),
}

impl Zoom {
    /// Scale that fits `img` inside `area`, never above `one` (actual size).
    pub fn fit_scale(area: (f32, f32), img: (f32, f32), one: f32) -> f32 {
        if img.0 <= 0.0 || img.1 <= 0.0 || area.0 <= 0.0 || area.1 <= 0.0 {
            return one;
        }
        (area.0 / img.0).min(area.1 / img.1).min(one)
    }

    pub fn current(&self, fit: f32) -> f32 {
        self.scale.unwrap_or(fit)
    }

    /// Zoomed beyond the fitted view (so dragging pans instead of closing).
    pub fn is_zoomed_in(&self, fit: f32) -> bool {
        self.current(fit) > fit * 1.001
    }

    /// Zoom to `target`, keeping the image point under `at` (relative to the view
    /// centre) fixed. Landing near the fitted scale snaps back to "fit".
    pub fn zoom_to(&mut self, target: f32, at: (f32, f32), fit: f32, one: f32) {
        let old = self.current(fit);
        let min = fit.min(one) * 0.5;
        let new = target.clamp(min, one * MAX_ZOOM);
        if (new / fit - 1.0).abs() < 0.02 {
            *self = Zoom::default();
            return;
        }
        let k = new / old;
        self.pan = (at.0 - (at.0 - self.pan.0) * k, at.1 - (at.1 - self.pan.1) * k);
        self.scale = Some(new);
    }

    /// Keep the image on screen: centred on an axis where it fits, otherwise with no
    /// gap between its edge and the view's edge.
    pub fn clamp(&mut self, area: (f32, f32), img: (f32, f32), fit: f32) {
        let s = self.current(fit);
        let lim = |a: f32, i: f32| ((i * s - a) / 2.0).max(0.0);
        let (lx, ly) = (lim(area.0, img.0), lim(area.1, img.1));
        self.pan = (self.pan.0.clamp(-lx, lx), self.pan.1.clamp(-ly, ly));
    }

    /// Image rectangle in view coordinates (origin at the view's top-left).
    pub fn image_rect(&self, area: (f32, f32), img: (f32, f32), fit: f32) -> (f32, f32, f32, f32) {
        let s = self.current(fit);
        let (w, h) = (img.0 * s, img.1 * s);
        (area.0 / 2.0 + self.pan.0 - w / 2.0, area.1 / 2.0 + self.pan.1 - h / 2.0, w, h)
    }
}

/// Per-preview view state kept by the main window.
#[derive(Default)]
pub(super) struct PreviewView {
    pub zoom: Zoom,
    /// The view area (window coordinates), measured while painting.
    pub area: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// Image size of the shown entry, read from the file header once.
    pub dims: Option<(std::path::PathBuf, (f32, f32))>,
    /// Display scale factor of the window showing the preview.
    pub sf: f32,
    /// Left button held on the image: press position and pan at that moment.
    pub drag: Option<(Point<Pixels>, (f32, f32))>,
    /// The last press moved far enough to be a drag (suppresses the closing click).
    pub dragged: bool,
    /// The picture made for the size it is shown at (see [`Fine`]).
    pub fine: Option<FineCopy>,
    /// Enlarged copies no longer shown, whose textures the next paint frees.
    pub stale: Vec<std::sync::Arc<gpui::RenderImage>>,
}

/// View area size, image size, fit scale, actual-size scale and view centre.
type Geometry = ((f32, f32), (f32, f32), f32, f32, Point<Pixels>);

impl PreviewView {
    fn geometry(&self) -> Option<Geometry> {
        let b = self.area.get()?;
        let area = (f32::from(b.size.width), f32::from(b.size.height));
        let (_, img) = self.dims.as_ref()?;
        let one = 1.0 / self.sf.max(0.1);
        let room = ((area.0 - 2.0 * FIT_MARGIN.0).max(1.0), (area.1 - 2.0 * FIT_MARGIN.1).max(1.0));
        Some((area, *img, Zoom::fit_scale(room, *img, one), one, b.center()))
    }

    /// Zoom by `factor` around `at` (window coordinates; `None` = view centre).
    pub fn zoom_by(&mut self, factor: f32, at: Option<Point<Pixels>>) {
        if let Some((area, img, fit, one, c)) = self.geometry() {
            let rel = at.map(|p| (f32::from(p.x - c.x), f32::from(p.y - c.y))).unwrap_or((0.0, 0.0));
            let target = self.zoom.current(fit) * factor;
            self.zoom.zoom_to(target, rel, fit, one);
            self.zoom.clamp(area, img, fit);
        }
    }

    /// Show the image at actual size (1 image pixel = 1 screen pixel).
    pub fn actual_size(&mut self) {
        if let Some((area, img, fit, one, _)) = self.geometry() {
            self.zoom.zoom_to(one, (0.0, 0.0), fit, one);
            self.zoom.clamp(area, img, fit);
        }
    }

    pub fn reset(&mut self) {
        self.zoom = Zoom::default();
        self.drag = None;
        self.dragged = false;
        self.drop_fine();
    }

    /// Stop showing the copy; its texture is freed on the next paint.
    fn drop_fine(&mut self) {
        if let Some(c) = self.fine.take() {
            self.stale.extend(c.image.into_iter().chain(c.shown));
        }
    }

    /// Free the textures of the copies no longer shown.
    pub fn free_stale(&mut self, cx: &mut gpui::App) {
        for i in self.stale.drain(..) {
            cx.drop_image(i, None);
        }
    }

    /// Pan by a screen-space delta (only when zoomed in).
    pub fn pan_by(&mut self, dx: f32, dy: f32) -> bool {
        let Some((area, img, fit, _, _)) = self.geometry() else {
            return false;
        };
        if !self.zoom.is_zoomed_in(fit) {
            return false;
        }
        self.zoom.pan = (self.zoom.pan.0 + dx, self.zoom.pan.1 + dy);
        self.zoom.clamp(area, img, fit);
        true
    }

    pub fn is_zoomed_in(&self) -> bool {
        self.geometry().is_some_and(|(_, _, fit, _, _)| self.zoom.is_zoomed_in(fit))
    }

    /// Zoom level as a percentage of actual size, for the toolbar.
    pub fn percent(&self) -> Option<u32> {
        let (_, _, fit, one, _) = self.geometry()?;
        Some((self.zoom.current(fit) / one * 100.0).round() as u32)
    }

    /// Whether `p` (window coordinates) is on the image.
    pub fn hits_image(&self, p: Point<Pixels>) -> bool {
        let (Some(b), Some((area, img, fit, _, _))) = (self.area.get(), self.geometry()) else {
            return false;
        };
        let (x, y, w, h) = self.zoom.image_rect(area, img, fit);
        let (px_, py_) = (f32::from(p.x - b.origin.x), f32::from(p.y - b.origin.y));
        px_ >= x && px_ <= x + w && py_ >= y && py_ <= y + h
    }
}

impl MainWindow {
    /// Preview keyboard shortcuts shared by the in-window and full-screen preview.
    /// Returns false for keys it doesn't handle.
    pub(super) fn preview_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        // Space and the other player keys, while something plays.
        if self.player.clone().is_some_and(|p| p.update(cx, |p, cx| p.key(key, cx))) {
            return true;
        }
        match key {
            "escape" | "space" | "q" => self.close_preview(),
            "left" | "up" | "pageup" => self.step_preview(-1),
            "right" | "down" | "pagedown" => self.step_preview(1),
            k if crate::ui::keys::zoom_in(k) => self.view.zoom_by(STEP, None),
            k if crate::ui::keys::zoom_out(k) => self.view.zoom_by(1.0 / STEP, None),
            "0" => self.view.reset(),
            "1" => self.view.actual_size(),
            _ => return false,
        }
        true
    }

    pub(super) fn close_preview(&mut self) {
        self.preview = None;
        self.player = None;
        self.view.reset();
    }

    /// The copy `want` of the picture at `path`, once it is made (in the background, after the
    /// view has settled; the copy for the previous size, or the plain picture, shows until
    /// then). `None` drops the copy.
    fn fine_image(&mut self, path: &std::path::Path, want: Option<Fine>, cx: &mut Context<Self>) -> Option<std::sync::Arc<gpui::RenderImage>> {
        let Some(want) = want else {
            self.view.drop_fine();
            return None;
        };
        if let Some(c) = &self.view.fine
            && c.path == path
            && c.want == want
        {
            return c.image.clone().or_else(|| c.shown.clone());
        }
        // Another size of the same picture: the copy shown so far stays until the new one
        // is made. Another picture's copies go.
        let shown = match self.view.fine.take() {
            Some(c) if c.path == path => {
                let (newest, older) = match c.image {
                    Some(i) => (Some(i), c.shown),
                    None => (c.shown, None),
                };
                self.view.stale.extend(older);
                newest
            }
            Some(c) => {
                self.view.stale.extend(c.image.into_iter().chain(c.shown));
                None
            }
            None => None,
        };
        self.view.fine = Some(FineCopy { path: path.to_path_buf(), want, image: None, shown: shown.clone() });
        let p = path.to_path_buf();
        cx.spawn(async move |this, cx| {
            let wanted = |mw: &MainWindow, p: &std::path::Path| mw.view.fine.as_ref().is_some_and(|c| c.path == p && c.want == want);
            cx.background_executor().timer(FINE_SETTLE).await;
            if !this.read_with(cx, |mw, _| wanted(mw, &p)).unwrap_or(false) {
                return;
            }
            let made = cx
                .background_spawn(async move {
                    use captare_image::ops::resize;
                    use image::imageops::FilterType;
                    let img = image::open(&p).map_err(|e| log::debug!("no preview copy of {}: {e}", p.display())).ok()?.to_rgba8();
                    let (w, h) = img.dimensions();
                    let copy = match want {
                        Fine::Down(dw, dh) => resize(&img, dw, dh, FilterType::Lanczos3),
                        Fine::Blocks(k) => resize(&img, w * k, h * k, FilterType::Nearest),
                    };
                    Some((p, crate::images::into_render(copy)))
                })
                .await;
            let Some((p, image)) = made else { return };
            let _ = this.update(cx, |mw, cx| {
                if !wanted(mw, &p) {
                    return mw.view.stale.push(image);
                }
                if let Some(c) = mw.view.fine.as_mut() {
                    c.image = Some(image);
                    if let Some(old) = c.shown.take() {
                        mw.view.stale.push(old);
                    }
                    cx.notify();
                }
            });
        })
        .detach();
        shown
    }

    /// The zoomable image of the preview: wheel/pinch zoom, scroll/drag pan. `playing` is the
    /// picture to draw instead of the file `path`, and `size` its full size.
    pub(super) fn zoomable_image(&mut self, path: std::path::PathBuf, playing: Option<std::sync::Arc<gpui::RenderImage>>, size: Option<(f32, f32)>, sf: f32, cx: &mut Context<Self>) -> gpui::AnyElement {
        self.view.sf = sf;
        if let Some(size) = size {
            self.view.dims = Some((path.clone(), size));
        } else if self.view.dims.as_ref().is_none_or(|(p, _)| *p != path) {
            let dims = image::image_dimensions(&path).ok().map(|(w, h)| (w as f32, h as f32));
            self.view.dims = dims.map(|d| (path.clone(), d));
        }
        let area_cell = self.view.area.clone();
        let measure = gpui::canvas(
            move |bounds, window, _| {
                if area_cell.get() != Some(bounds) {
                    area_cell.set(Some(bounds));
                    window.refresh();
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full();
        #[cfg(debug_assertions)]
        {
            static APPLIED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if self.view.geometry().is_some()
                && let Some(f) = crate::debug_hooks::parse::<f32>(crate::debug_hooks::PREVIEW_ZOOM)
                && !APPLIED.swap(true, std::sync::atomic::Ordering::Relaxed)
            {
                self.view.zoom_by(f, None);
            }
        }
        let h = &AppState::config(cx).history;
        let (quality, zoomed) = (h.preview_quality, h.preview_zoom_pixels);
        let want = match (&playing, self.view.geometry()) {
            (None, Some((_, size, fit, one, _))) => fine_copy(self.view.zoom.current(fit) / one, size, quality, zoomed),
            _ => None,
        };
        let fine = self.fine_image(&path, want, cx);
        let source: gpui::ImageSource = match (playing, fine) {
            (Some(p), _) => p.into(),
            (None, Some(c)) => c.into(),
            (None, None) => path.into(),
        };
        let img_el = match self.view.geometry() {
            Some((area, size, fit, _, _)) => {
                let (x, y, w, h) = self.view.zoom.image_rect(area, size, fit);
                // On whole screen pixels, so a copy made for this size is drawn pixel for pixel.
                let snap = |v: f32| (v * sf).round() / sf;
                let (x, y) = (snap(x), snap(y));
                img(source).absolute().left(px(x)).top(px(y)).w(px(w)).h(px(h)).into_any_element()
            }
            // Not measured yet (first frame) or unreadable header: plain fitted image.
            None => div().size_full().flex().items_center().justify_center().child(img(source).max_w_full().max_h_full()).into_any_element(),
        };
        let zoomed = self.view.is_zoomed_in();
        let dragging = self.view.drag.is_some() && self.view.dragged;
        div()
            .id("lb-zoom")
            .relative()
            .size_full()
            .overflow_hidden()
            .when(zoomed, |d| d.cursor(if dragging { gpui::CursorStyle::ClosedHand } else { gpui::CursorStyle::OpenHand }))
            .child(measure)
            .child(img_el)
            .on_scroll_wheel(cx.listener(|mw, ev: &gpui::ScrollWheelEvent, _, cx| {
                match ev.delta {
                    // Mouse wheel: zoom around the pointer.
                    gpui::ScrollDelta::Lines(l) => mw.view.zoom_by(STEP.powf(l.y), Some(ev.position)),
                    // Trackpad: Ctrl zooms, otherwise two-finger scrolling pans.
                    gpui::ScrollDelta::Pixels(p) => {
                        if ev.modifiers.control || ev.modifiers.platform {
                            mw.view.zoom_by((f32::from(p.y) / CTRL_SCROLL_PX).exp(), Some(ev.position));
                        } else if !mw.view.pan_by(f32::from(p.x), f32::from(p.y)) {
                            return;
                        }
                    }
                }
                cx.stop_propagation();
                cx.notify();
            }))
            .on_pinch(cx.listener(|mw, ev: &gpui::PinchEvent, _, cx| {
                mw.view.zoom_by((1.0 + ev.delta).max(0.05), Some(ev.position));
                cx.stop_propagation();
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|mw, ev: &gpui::MouseDownEvent, _, _| {
                    mw.view.dragged = false;
                    mw.view.drag = mw.view.is_zoomed_in().then_some((ev.position, mw.view.zoom.pan));
                }),
            )
            .on_mouse_move(cx.listener(|mw, ev: &gpui::MouseMoveEvent, _, cx| {
                let Some((start, pan)) = mw.view.drag else {
                    return;
                };
                if ev.pressed_button != Some(MouseButton::Left) {
                    mw.view.drag = None;
                    return;
                }
                let (dx, dy) = (f32::from(ev.position.x - start.x), f32::from(ev.position.y - start.y));
                if !mw.view.dragged && dx.hypot(dy) < DRAG_SLOP {
                    return;
                }
                mw.view.dragged = true;
                mw.view.zoom.pan = pan;
                mw.view.pan_by(dx, dy);
                cx.notify();
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|mw, _, _, cx| {
                    if mw.view.drag.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .into_any_element()
    }

    /// Zoom controls for the preview's bottom bar (white on the dark bar).
    pub(super) fn zoom_controls(&self, cx: &mut Context<Self>) -> gpui::Div {
        let white = gpui::rgb(0xeeeeee);
        let btn = |id: &'static str, ic: &'static str, tip: &'static str| {
            div()
                .id(id)
                .size(px(30.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.0))
                .cursor_pointer()
                .hover(|s| s.bg(with_alpha(gpui::rgb(0xffffff), 0.12)))
                .tooltip(tooltip_text(tip))
                .child(icon(ic, white, 18.0))
        };
        let pct = self.view.percent().map(|p| format!("{p}%")).unwrap_or_else(|| tr("Fit").into());
        let fitted = self.view.zoom.scale.is_none();
        div()
            .flex()
            .items_center()
            .gap_1()
            .child(btn("lb-zoom-out", "zoom-out", tr("Zoom Out (-)")).on_click(cx.listener(|mw, _, _, cx| {
                mw.view.zoom_by(1.0 / STEP, None);
                cx.notify();
            })))
            .child(
                div()
                    .id("lb-zoom-pct")
                    .min_w(px(52.0))
                    .h(px(30.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(6.0))
                    .text_sm()
                    .cursor_pointer()
                    .hover(|s| s.bg(with_alpha(gpui::rgb(0xffffff), 0.12)))
                    .tooltip(tooltip_text(tr("Actual Size (1) / Fit to Screen (0)")))
                    .child(pct)
                    .on_click(cx.listener(move |mw, _, _, cx| {
                        if fitted {
                            mw.view.actual_size();
                        } else {
                            mw.view.reset();
                        }
                        cx.notify();
                    })),
            )
            .child(btn("lb-zoom-in", "zoom-in", tr("Zoom In (+)")).on_click(cx.listener(|mw, _, _, cx| {
                mw.view.zoom_by(STEP, None);
                cx.notify();
            })))
            .child(btn("lb-zoom-fit", "fit", tr("Fit to Screen (0)")).on_click(cx.listener(|mw, _, _, cx| {
                mw.view.reset();
                cx.notify();
            })))
    }
}

#[cfg(test)]
mod tests {
    use super::{BLOCKS_MAX_FACTOR, Fine, PreviewQuality, ResolutionFilter, Zoom, fine_copy};

    #[test]
    fn fit_never_upscales_past_actual_size() {
        assert_eq!(Zoom::fit_scale((1000.0, 800.0), (100.0, 50.0), 1.0), 1.0);
        assert_eq!(Zoom::fit_scale((1000.0, 800.0), (2000.0, 1000.0), 1.0), 0.5);
        assert_eq!(Zoom::fit_scale((1000.0, 800.0), (100.0, 50.0), 0.8), 0.8);
    }

    #[test]
    fn zoom_keeps_the_point_under_the_pointer() {
        let mut z = Zoom::default();
        let fit = 0.5;
        // Image point under (100, 50) relative to the centre, before and after.
        let before = (100.0 / fit, 50.0 / fit);
        z.zoom_to(2.0, (100.0, 50.0), fit, 1.0);
        let s = z.current(fit);
        let after = ((100.0 - z.pan.0) / s, (50.0 - z.pan.1) / s);
        assert!((before.0 - after.0).abs() < 1e-3 && (before.1 - after.1).abs() < 1e-3);
    }

    #[test]
    fn zooming_back_to_fit_snaps_and_limits_apply() {
        let mut z = Zoom::default();
        z.zoom_to(1.0, (0.0, 0.0), 0.5, 1.0);
        z.zoom_to(0.505, (0.0, 0.0), 0.5, 1.0);
        assert_eq!(z, Zoom::default());
        z.zoom_to(1000.0, (0.0, 0.0), 0.5, 1.0);
        assert_eq!(z.scale, Some(32.0));
        z.zoom_to(0.0001, (0.0, 0.0), 0.5, 1.0);
        assert_eq!(z.scale, Some(0.25));
    }

    #[test]
    fn clamp_keeps_the_image_in_view() {
        let mut z = Zoom { scale: Some(2.0), pan: (10_000.0, -10_000.0) };
        z.clamp((800.0, 600.0), (1000.0, 1000.0), 0.6);
        // Image is 2000x2000: may move at most (2000-800)/2 and (2000-600)/2.
        assert_eq!(z.pan, (600.0, -700.0));
        let mut small = Zoom { scale: Some(0.3), pan: (50.0, 50.0) };
        small.clamp((800.0, 600.0), (1000.0, 1000.0), 0.6);
        assert_eq!(small.pan, (0.0, 0.0));
    }

    #[test]
    fn the_preview_copy_fits_the_size_shown() {
        use PreviewQuality::{Fast, High};
        use ResolutionFilter::{Sharp, Smooth};
        let f = |r: f32, img: (f32, f32)| fine_copy(r, img, High, Sharp);
        // At its own size: drawn as it is.
        assert_eq!(f(1.0, (300.0, 200.0)), None);
        assert_eq!(f(1.99, (300.0, 200.0)), None);
        // Shrunk to fit: a copy of exactly the screen pixels it covers.
        assert_eq!(f(0.5, (3840.0, 2160.0)), Some(Fine::Down(1920, 1080)));
        assert_eq!(f(0.4, (969.0, 725.0)), Some(Fine::Down(388, 290)));
        assert_eq!(fine_copy(0.5, (3840.0, 2160.0), Fast, Sharp), None);
        assert_eq!(f(0.1, (20_000.0, 20_000.0)), None, "too big to decode for the preview");
        // Zoomed in: blocks.
        assert_eq!(f(2.0, (300.0, 200.0)), Some(Fine::Blocks(2)));
        assert_eq!(f(5.7, (300.0, 200.0)), Some(Fine::Blocks(5)));
        assert_eq!(f(40.0, (300.0, 200.0)), Some(Fine::Blocks(BLOCKS_MAX_FACTOR)));
        assert_eq!(fine_copy(4.0, (300.0, 200.0), High, Smooth), None);
        assert_eq!(f(f32::NAN, (300.0, 200.0)), None);
        // A large picture gets a smaller copy, or none.
        assert_eq!(f(8.0, (1920.0, 1080.0)), Some(Fine::Blocks(2)));
        assert_eq!(f(8.0, (4000.0, 3000.0)), None);
    }
}
