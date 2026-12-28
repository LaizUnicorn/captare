//! Photo editor: non-destructive adjustments (exposure, contrast, colour…) plus rotate,
//! flip and crop, with a debounced live preview rendered from a downscaled copy (from the
//! full image when sharpening, see [`render_preview`]). The same edit list is applied at
//! full resolution when saving, copying or finishing.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use captare_core::Rect;
use captare_core::effects::{ImageEffect, Rgba as CRgba};
use futures::channel::oneshot;
use gpui::{
    App, Bounds, Context, CursorStyle, FocusHandle, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, RenderImage, Window, canvas, div, point,
    prelude::*, px,
};
use image::RgbaImage;

use super::pixel::layers::{BlendMode, blend_image};
use super::*;
use crate::theme::with_alpha;
use crate::ui::widgets::*;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Geo {
    RotL,
    RotR,
    FlipH,
    FlipV,
    /// Fractions of the image at this point of the edit list.
    Crop {
        x: f64,
        y: f64,
        w: f64,
        h: f64,
    },
}

#[derive(Clone, Debug, PartialEq)]
struct Adjust {
    exposure: f32,
    brightness: f32,
    contrast: f32,
    saturation: f32,
    vibrance: f32,
    temperature: f32,
    tint: f32,
    hue: f32,
    gamma: f32,
    sharpen: f32,
    vignette: f32,
    grayscale: bool,
}

impl Default for Adjust {
    fn default() -> Self {
        Adjust {
            exposure: 0.0,
            brightness: 0.0,
            contrast: 0.0,
            saturation: 0.0,
            vibrance: 0.0,
            temperature: 0.0,
            tint: 0.0,
            hue: 0.0,
            gamma: 1.0,
            sharpen: 0.0,
            vignette: 0.0,
            grayscale: false,
        }
    }
}

#[derive(Clone, Debug)]
struct PhotoLayer {
    name: String,
    image: Arc<RgbaImage>,
    visible: bool,
    opacity: u8,
    blend: BlendMode,
}

impl PartialEq for PhotoLayer {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
            && Arc::ptr_eq(&self.image, &other.image)
            && self.visible == other.visible
            && self.opacity == other.opacity
            && self.blend == other.blend
    }
}

#[derive(Clone, Debug, PartialEq, Default)]
struct Edits {
    geo: Vec<Geo>,
    adj: Adjust,
    layers: Vec<PhotoLayer>,
}

fn effects(a: &Adjust) -> Vec<ImageEffect> {
    let mut fx = Vec::new();
    if a.exposure != 0.0 {
        fx.push(ImageEffect::Exposure { stops: a.exposure });
    }
    if a.brightness != 0.0 {
        fx.push(ImageEffect::Brightness { value: a.brightness / 100.0 * 0.5 });
    }
    if a.contrast != 0.0 {
        fx.push(ImageEffect::Contrast { value: a.contrast / 100.0 });
    }
    if a.saturation != 0.0 {
        fx.push(ImageEffect::Saturation { value: a.saturation / 100.0 });
    }
    if a.vibrance != 0.0 {
        fx.push(ImageEffect::Vibrance { value: a.vibrance / 100.0 });
    }
    if a.temperature != 0.0 || a.tint != 0.0 {
        fx.push(ImageEffect::TemperatureTint { temperature: a.temperature, tint: a.tint });
    }
    if a.hue != 0.0 {
        fx.push(ImageEffect::Hue { degrees: (a.hue + 360.0) % 360.0 });
    }
    if (a.gamma - 1.0).abs() > 0.001 {
        fx.push(ImageEffect::Gamma { value: a.gamma });
    }
    for _ in 0..(a.sharpen.round() as u32).min(5) {
        fx.push(ImageEffect::Sharpen);
    }
    if a.grayscale {
        fx.push(ImageEffect::Grayscale);
    }
    if a.vignette > 0.0 {
        fx.push(ImageEffect::Vignette { strength: a.vignette / 100.0, size: 0.45, color: CRgba::BLACK });
    }
    fx
}

fn crop_rect(w: u32, h: u32, (x, y, cw, ch): (f64, f64, f64, f64)) -> Rect {
    let x0 = (x * w as f64).round().clamp(0.0, w as f64 - 1.0) as i32;
    let y0 = (y * h as f64).round().clamp(0.0, h as f64 - 1.0) as i32;
    let x1 = ((x + cw) * w as f64).round().clamp(x0 as f64 + 1.0, w as f64) as i32;
    let y1 = ((y + ch) * h as f64).round().clamp(y0 as f64 + 1.0, h as f64) as i32;
    Rect::new(x0, y0, x1 - x0, y1 - y0)
}

fn apply_geo(img: RgbaImage, g: &Geo) -> RgbaImage {
    use captare_image::ops;
    match *g {
        Geo::RotL => ops::rotate_90_ccw(&img),
        Geo::RotR => ops::rotate_90_cw(&img),
        Geo::FlipH => ops::flip_horizontal(&img),
        Geo::FlipV => ops::flip_vertical(&img),
        Geo::Crop { x, y, w, h } => {
            if img.width() == 0 || img.height() == 0 {
                return img;
            }
            ops::crop(&img, crop_rect(img.width(), img.height(), (x, y, w, h)))
        }
    }
}

/// Output dimensions of the geometric part of the edit list, without processing pixels.
fn geo_dims(mut w: u32, mut h: u32, geo: &[Geo]) -> (u32, u32) {
    for g in geo {
        match *g {
            Geo::RotL | Geo::RotR => (w, h) = (h, w),
            Geo::FlipH | Geo::FlipV => {}
            Geo::Crop { x, y, w: cw, h: ch } => {
                if w > 0 && h > 0 {
                    let r = crop_rect(w, h, (x, y, cw, ch));
                    (w, h) = (r.w as u32, r.h as u32);
                }
            }
        }
    }
    (w, h)
}

fn render_edits(img: &RgbaImage, e: &Edits) -> RgbaImage {
    let mut out = img.clone();
    let (bw, bh) = out.dimensions();
    for layer in &e.layers {
        if !layer.visible || layer.opacity == 0 {
            continue;
        }
        if layer.image.dimensions() == (bw, bh) {
            blend_image(&mut out, &layer.image, layer.opacity, layer.blend);
        } else {
            let scaled = captare_image::ops::resize(&layer.image, bw.max(1), bh.max(1), image::imageops::FilterType::Triangle);
            blend_image(&mut out, &scaled, layer.opacity, layer.blend);
        }
    }
    for g in &e.geo {
        out = apply_geo(out, g);
    }
    captare_image::effects::apply(out, &effects(&e.adj))
}

/// The preview picture. Sharpen works on neighbouring pixels, so on a downscaled copy it
/// would look far stronger than in the saved file: with sharpening the edits run on the
/// full image and only the result shrinks to the preview size.
fn render_preview(source: &RgbaImage, base: &RgbaImage, e: &Edits) -> RgbaImage {
    if e.adj.sharpen.round() < 1.0 || source.dimensions() == base.dimensions() {
        return render_edits(base, e);
    }
    let full = render_edits(source, e);
    let (w, h) = geo_dims(base.width(), base.height(), &e.geo);
    captare_image::ops::resize(&full, w.max(1), h.max(1), image::imageops::FilterType::Triangle)
}

/// Whether a change of `key` goes on with the last one (a slider being dragged). Clicks, such
/// as turning the picture, are always steps of their own.
fn same_step(last: Option<(&'static str, Instant)>, key: &'static str) -> bool {
    !matches!(key, "geo" | "grayscale" | "reset" | "layer") && matches!(last, Some((k, at)) if k == key && at.elapsed() < Duration::from_millis(800))
}

pub(super) struct PhotoEditor {
    path: Option<PathBuf>,
    /// Counts the files opened, to tell a late one from the one chosen last.
    load_gen: u64,
    source: Option<Arc<RgbaImage>>,
    base: Option<Arc<RgbaImage>>,
    edits: Edits,
    /// The edits last saved or copied (none for a new image): others are lost on closing.
    kept: Edits,
    /// The edits the output being written is made with.
    writing: Edits,
    asking: Rc<Cell<bool>>,
    undo: Vec<Edits>,
    active_layer: Option<usize>,
    last_change: Option<(&'static str, Instant)>,
    preview: Option<Arc<RenderImage>>,
    preview_gen: u64,
    stale: Stale,
    crop_mode: bool,
    crop_drag: Option<((f32, f32), (f32, f32))>,
    dragging: bool,
    img_rect: Rc<Cell<Bounds<Pixels>>>,
    status: String,
    busy: bool,
    done: Option<oneshot::Sender<crate::ui::editor::Edited>>,
    /// The picture of a capture as it was last copied.
    copied: Option<RgbaImage>,
    pipeline: bool,
    close: bool,
    focus: FocusHandle,
}

pub(super) fn open(file: Option<PathBuf>, cx: &mut App) {
    let opts = window_options(tr("Photo Editor"), 1120.0, 760.0, (720.0, 480.0), cx);
    let res = crate::ui::window::open(cx, opts, |window, cx| {
        let view = cx.new(|cx| {
            let mut v = PhotoEditor::new(None, cx);
            if let Some(f) = file {
                v.load_path(f, cx);
                return v;
            }
            v.pick(cx);
            v
        });
        let fh = view.read(cx).focus.clone();
        fh.focus(window, cx);
        ask_on_close(&view, window, cx);
        view
    });
    if let Err(e) = res {
        log::error!("cannot open photo editor: {e:#}");
    }
}

pub(super) fn open_pipeline(image: RgbaImage, cx: &mut App) -> oneshot::Receiver<crate::ui::editor::Edited> {
    let (tx, rx) = oneshot::channel();
    let opts = window_options(tr("Photo Editor"), 1120.0, 760.0, (720.0, 480.0), cx);
    let res = crate::ui::window::open(cx, opts, move |window, cx| {
        let view = cx.new(|cx| {
            let mut v = PhotoEditor::new(Some(tx), cx);
            v.set_source(image, cx);
            v
        });
        let fh = view.read(cx).focus.clone();
        fh.focus(window, cx);
        ask_on_close(&view, window, cx);
        view
    });
    if let Err(e) = res {
        log::error!("cannot open photo editor: {e:#}");
    }
    rx
}

/// Closing asks first when there are unsaved edits. Closing without "Done" cancels the
/// capture the window belongs to, if any.
fn ask_on_close(view: &gpui::Entity<PhotoEditor>, window: &mut Window, cx: &mut App) {
    let view = view.clone();
    let v2 = view.clone();
    crate::ui::csd::has_edits(window, move |cx| v2.read(cx).unsaved());
    crate::ui::csd::on_close(window, cx, move |window, cx| {
        if view.read(cx).unsaved() {
            let (v2, asking) = (view.clone(), view.read(cx).asking.clone());
            ask_discard(&asking, window, cx, move |window, cx| {
                v2.update(cx, |v, _| v.kept = v.edits.clone());
                crate::ui::csd::request_close(window, cx);
            });
            return false;
        }
        view.update(cx, |v, _| {
            if let Some(tx) = v.done.take() {
                let _ = tx.send(v.copied.take().map_or(crate::ui::editor::Edited::Cancelled, |img| crate::ui::editor::Edited::Copied(Box::new(captare_image::annotate::Document::new(img)))));
            }
        });
        true
    });
}

impl PhotoEditor {
    fn unsaved(&self) -> bool {
        self.source.is_some() && self.edits != self.kept
    }

    /// Open another image, asking first when that would lose edits.
    fn pick_other(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.unsaved() {
            return self.pick(cx);
        }
        let this = cx.entity();
        ask_discard(&self.asking.clone(), window, cx, move |_, cx| this.update(cx, |v, cx| v.pick(cx)));
    }

    fn new(done: Option<oneshot::Sender<crate::ui::editor::Edited>>, cx: &mut Context<Self>) -> Self {
        PhotoEditor {
            path: None,
            load_gen: 0,
            source: None,
            base: None,
            edits: Edits::default(),
            kept: Edits::default(),
            writing: Edits::default(),
            asking: Rc::default(),
            undo: Vec::new(),
            active_layer: None,
            last_change: None,
            preview: None,
            preview_gen: 0,
            stale: Stale::default(),
            crop_mode: false,
            crop_drag: None,
            dragging: false,
            img_rect: Rc::new(Cell::new(Bounds::default())),
            status: String::new(),
            busy: false,
            pipeline: done.is_some(),
            done,
            copied: None,
            close: false,
            focus: cx.focus_handle(),
        }
    }

    fn pick(&mut self, cx: &mut Context<Self>) {
        pick_file(tr("Open Image"), IMAGE_FILTER, cx, |v, p, cx| v.load_path(p, cx), |v, e| v.status = e);
    }

    fn load_path(&mut self, p: PathBuf, cx: &mut Context<Self>) {
        self.status = tr("Loading…").into();
        self.load_gen += 1;
        let generation = self.load_gen;
        cx.spawn(async move |this, cx| {
            let p2 = p.clone();
            let r = cx.background_spawn(async move { captare_image::encode::open(&p2) }).await;
            let _ = this.update(cx, |v, cx| {
                if v.load_gen != generation {
                    return;
                }
                match r {
                    Ok(img) => {
                        v.path = Some(p);
                        v.status.clear();
                        v.set_source(img, cx);
                        // Debug builds only: show some edits for visual checks.
                        #[cfg(debug_assertions)]
                        if crate::debug_hooks::flag(crate::debug_hooks::PHOTO_FX) {
                            v.change(
                                "test",
                                |e| {
                                    e.geo.push(Geo::RotR);
                                    e.adj.saturation = -60.0;
                                    e.adj.vignette = 70.0;
                                    e.adj.exposure = 0.4;
                                },
                                cx,
                            );
                            v.crop_mode = true;
                            v.crop_drag = Some(((0.1, 0.1), (0.7, 0.55)));
                        }
                    }
                    Err(e) => {
                        crate::trail::error("photo editor: cannot open the image", &e);
                        v.status = trf!("Cannot open image: {error}", error = format!("{e:#}"))
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn set_source(&mut self, img: RgbaImage, cx: &mut Context<Self>) {
        let base = captare_image::encode::thumbnail(&img, 1400, 1000);
        self.source = Some(Arc::new(img));
        self.base = Some(Arc::new(base));
        self.edits = Edits::default();
        self.kept = Edits::default();
        self.undo.clear();
        self.active_layer = None;
        self.crop_mode = false;
        self.crop_drag = None;
        self.refresh(0, cx);
    }

    fn pick_layer(&mut self, cx: &mut Context<Self>) {
        pick_file(
            tr("Add Layer Image"),
            IMAGE_FILTER,
            cx,
            |v, p, cx| {
                let p2 = p.clone();
                let name = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "Layer".into());
                v.status = tr("Loading…").into();
                cx.spawn(async move |this, cx| {
                    let r = cx.background_spawn(async move { captare_image::encode::open(&p2) }).await;
                    let _ = this.update(cx, |v, cx| {
                        match r {
                            Ok(img) => {
                                v.status.clear();
                                let layer = PhotoLayer { name, image: Arc::new(img), visible: true, opacity: 100, blend: BlendMode::Normal };
                                v.change(
                                    "layer",
                                    |e| {
                                        e.layers.push(layer);
                                    },
                                    cx,
                                );
                                v.active_layer = v.edits.layers.len().checked_sub(1);
                            }
                            Err(e) => {
                                crate::trail::error("photo editor: cannot open layer image", &e);
                                v.status = trf!("Cannot open image: {error}", error = format!("{e:#}"));
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
            },
            |v, e| v.status = e,
        );
    }

    /// Re-render the preview after `delay_ms` unless another change supersedes it.
    fn refresh(&mut self, delay_ms: u64, cx: &mut Context<Self>) {
        let (Some(source), Some(base)) = (self.source.clone(), self.base.clone()) else {
            return;
        };
        self.preview_gen += 1;
        let generation = self.preview_gen;
        let edits = self.edits.clone();
        cx.spawn(async move |this, cx| {
            if delay_ms > 0 {
                cx.background_executor().timer(Duration::from_millis(delay_ms)).await;
                if this.update(cx, |v, _| v.preview_gen != generation).unwrap_or(true) {
                    return;
                }
            }
            let img = cx.background_spawn(async move { crate::images::into_render(render_preview(&source, &base, &edits)) }).await;
            let _ = this.update(cx, |v, cx| {
                if v.preview_gen == generation {
                    let old = v.preview.replace(img);
                    v.stale.push(old);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Apply a change, recording an undo step. Consecutive changes of the same control
    /// within a short time (a slider drag) share one undo step.
    fn change(&mut self, key: &'static str, f: impl FnOnce(&mut Edits), cx: &mut Context<Self>) {
        if self.source.is_none() {
            return;
        }
        let before = self.edits.clone();
        f(&mut self.edits);
        if self.edits == before {
            return;
        }
        if !same_step(self.last_change, key) {
            self.undo.push(before);
            if self.undo.len() > 200 {
                self.undo.remove(0);
            }
        }
        self.last_change = Some((key, Instant::now()));
        self.refresh(60, cx);
        cx.notify();
    }

    fn do_undo(&mut self, cx: &mut Context<Self>) {
        if let Some(prev) = self.undo.pop() {
            self.edits = prev;
            self.last_change = None;
            self.refresh(0, cx);
            cx.notify();
        }
    }

    fn geo(&mut self, g: Geo, cx: &mut Context<Self>) {
        self.crop_mode = false;
        self.crop_drag = None;
        self.change("geo", |e| e.geo.push(g), cx);
    }

    fn apply_crop(&mut self, cx: &mut Context<Self>) {
        let Some((a, b)) = self.crop_drag.take() else {
            return;
        };
        self.crop_mode = false;
        let (x0, y0) = (a.0.min(b.0) as f64, a.1.min(b.1) as f64);
        let (w, h) = ((a.0 - b.0).abs() as f64, (a.1 - b.1).abs() as f64);
        if w < 0.005 || h < 0.005 {
            return;
        }
        self.change("geo", |e| e.geo.push(Geo::Crop { x: x0, y: y0, w, h }), cx);
    }

    fn frac_at(&self, p: gpui::Point<Pixels>) -> (f32, f32) {
        let r = self.img_rect.get();
        let w = f32::from(r.size.width).max(1.0);
        let h = f32::from(r.size.height).max(1.0);
        (((f32::from(p.x - r.origin.x)) / w).clamp(0.0, 1.0), ((f32::from(p.y - r.origin.y)) / h).clamp(0.0, 1.0))
    }

    fn full_res(&mut self, cx: &mut Context<Self>, label: &str, then: impl FnOnce(&mut Self, RgbaImage, &mut Context<Self>) -> anyhow::Result<()> + 'static) {
        let Some(src) = self.source.clone() else {
            return;
        };
        if self.busy {
            return;
        }
        self.busy = true;
        self.status = label.to_string();
        let edits = self.edits.clone();
        self.writing = edits.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let img = cx.background_spawn(async move { render_edits(&src, &edits) }).await;
            let _ = this.update(cx, |v, cx| {
                v.busy = false;
                v.status.clear();
                if let Err(e) = then(v, img, cx) {
                    crate::trail::error("photo editor", &e);
                    v.status = trf!("Failed: {error}", error = format!("{e:#}"));
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Run IO for a finished image on the background executor and report in the status line
    /// (`None`: cancelled, nothing was written).
    fn io(&mut self, img: RgbaImage, cx: &mut Context<Self>, work: impl FnOnce(RgbaImage) -> anyhow::Result<Option<String>> + Send + 'static) {
        self.io_then(img, cx, work, |_, _| {});
    }

    fn io_then(&mut self, img: RgbaImage, cx: &mut Context<Self>, work: impl FnOnce(RgbaImage) -> anyhow::Result<Option<String>> + Send + 'static, ok: impl FnOnce(&mut Self, &mut Context<Self>) + 'static) {
        self.busy = true;
        let (edits, source) = (self.writing.clone(), self.source.clone());
        cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async move { work(img) }).await;
            let _ = this.update(cx, |v, cx| {
                v.busy = false;
                v.status = match r {
                    Ok(Some(s)) => {
                        // Unless another image was opened meanwhile.
                        if v.source.as_ref().map(Arc::as_ptr) == source.as_ref().map(Arc::as_ptr) {
                            v.kept = edits;
                        }
                        ok(v, cx);
                        s
                    }
                    Ok(None) => String::new(),
                    Err(e) => {
                        crate::trail::error("photo editor: cannot write the image", &e);
                        trf!("Failed: {error}", error = format!("{e:#}"))
                    }
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn save_next_to_original(&mut self, cx: &mut Context<Self>) {
        let Some(orig) = self.path.clone() else {
            return self.save_as(cx);
        };
        self.full_res(cx, tr("Rendering…"), move |v, img, cx| {
            v.io(img, cx, move |img| {
                let png = captare_image::encode::encode_png(&img)?;
                let stem = orig.file_stem().unwrap_or_default().to_string_lossy().into_owned();
                let target = orig.with_file_name(captare_core::fsutil::sanitize_file_name(&format!("{stem}_edited.png")));
                let out = captare_core::fsutil::write_unique(&target, &png)?;
                Ok(Some(trf!("Saved {path}", path = out.display())))
            });
            Ok(())
        });
    }

    fn save_as(&mut self, cx: &mut Context<Self>) {
        let name = format!("{}_edited.png", stem_of(self.path.as_ref(), "photo"));
        self.full_res(cx, tr("Rendering…"), move |v, img, cx| {
            v.io(img, cx, move |img| {
                Ok(save_png_dialog(&img, &name)?.map(|p| trf!("Saved {path}", path = p.display())))
            });
            Ok(())
        });
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        self.full_res(cx, tr("Rendering…"), |v, img, cx| {
            let copied = v.done.is_some().then(|| img.clone());
            v.io_then(img, cx, |img| copy_png(&img).map(|_| Some(tr("Copied to clipboard").to_string())), move |v, _| {
                if copied.is_some() {
                    v.copied = copied;
                }
            });
            Ok(())
        });
    }

    fn finish(&mut self, cx: &mut Context<Self>) {
        self.full_res(cx, tr("Applying…"), |v, img, cx| {
            if let Some(tx) = v.done.take() {
                let _ = tx.send(crate::ui::editor::Edited::Done(img));
            }
            v.close = true;
            cx.notify();
            Ok(())
        });
    }

    /// The same way as the close button.
    fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.defer(cx, crate::ui::csd::request_close);
    }

    fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let m = &ev.keystroke.modifiers;
        let ctrl = m.control || m.platform;
        match ev.keystroke.key.as_str() {
            "z" if ctrl => self.do_undo(cx),
            "enter" if self.crop_mode => self.apply_crop(cx),
            "escape" if self.crop_mode => {
                self.crop_mode = false;
                self.crop_drag = None;
                cx.notify();
            }
            "escape" if self.pipeline => self.cancel(window, cx),
            _ => {}
        }
    }

    fn toolbar(&self, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let has = self.source.is_some();
        let dims = self.source.as_ref().map(|s| {
            let (w, h) = geo_dims(s.width(), s.height(), &self.edits.geo);
            format!("{w} × {h}")
        });
        div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap_1()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(t.border)
            .when(!self.pipeline, |d| {
                d.child(icon_text_button("open", "folder", tr("Open…"), ButtonKind::Normal, t).on_click(cx.listener(|v, _, w, cx| v.pick_other(w, cx)))).child(div().w(px(8.0)))
            })
            .when(has, |d| {
                d.child(icon_button("undo", tr("Undo (Ctrl+Z)"), t).on_click(cx.listener(|v, _, _, cx| v.do_undo(cx))))
                    .child(icon_button("rotate-left", tr("Rotate Left"), t).on_click(cx.listener(|v, _, _, cx| v.geo(Geo::RotL, cx))))
                    .child(icon_button("rotate-right", tr("Rotate Right"), t).on_click(cx.listener(|v, _, _, cx| v.geo(Geo::RotR, cx))))
                    .child(icon_button("flip-h", tr("Flip Horizontally"), t).on_click(cx.listener(|v, _, _, cx| v.geo(Geo::FlipH, cx))))
                    .child(icon_button("flip-v", tr("Flip Vertically"), t).on_click(cx.listener(|v, _, _, cx| v.geo(Geo::FlipV, cx))))
                    .child(tool_button("crop", tr("Crop (Drag on the Image)"), self.crop_mode, t).on_click(cx.listener(|v, _, _, cx| {
                        v.crop_mode = !v.crop_mode;
                        v.crop_drag = None;
                        cx.notify();
                    })))
                    .when(self.crop_mode && self.crop_drag.is_some(), |d| {
                        d.child(button("apply-crop", tr("Apply Crop"), ButtonKind::Primary, t).on_click(cx.listener(|v, _, _, cx| v.apply_crop(cx))))
                    })
                    .child(button("reset", tr("Reset"), ButtonKind::Ghost, t).on_click(cx.listener(|v, _, _, cx| v.change("reset", |e| *e = Edits::default(), cx))))
            })
            .child(div().flex_1())
            .children(dims.map(|d| muted(d, t)))
    }

    fn layers_card(&self, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let layers = &self.edits.layers;
        let sel = self.active_layer.filter(|&i| i < layers.len());
        let mut header = div().flex().items_center().gap_1().child(icon_text_button("ly-add", "plus", tr("Add Layer…"), ButtonKind::Normal, t).on_click(cx.listener(|v, _, _, cx| v.pick_layer(cx))));
        if let Some(idx) = sel {
            header = header
                .child(icon_button("copy", tr("Duplicate Layer"), t).id("ply-dup").on_click(cx.listener(move |v, _, _, cx| {
                    v.change(
                        "layer",
                        |e| {
                            if let Some(src) = e.layers.get(idx).cloned() {
                                let at = (idx + 1).min(e.layers.len());
                                e.layers.insert(at, PhotoLayer { name: format!("{} copy", src.name), ..src });
                            }
                        },
                        cx,
                    );
                    v.active_layer = Some((idx + 1).min(v.edits.layers.len().saturating_sub(1)));
                })))
                .child(icon_button("trash", tr("Delete Layer"), t).id("ply-del").on_click(cx.listener(move |v, _, _, cx| {
                    v.change(
                        "layer",
                        |e| {
                            if idx < e.layers.len() {
                                e.layers.remove(idx);
                            }
                        },
                        cx,
                    );
                    v.active_layer = if v.edits.layers.is_empty() { None } else { Some(idx.min(v.edits.layers.len() - 1)) };
                })))
                .when(idx + 1 < layers.len(), |d| {
                    d.child(icon_button("chevron-up", tr("Move Layer Up"), t).id("ply-up").on_click(cx.listener(move |v, _, _, cx| {
                        v.change(
                            "layer",
                            |e| {
                                if idx + 1 < e.layers.len() {
                                    e.layers.swap(idx, idx + 1);
                                }
                            },
                            cx,
                        );
                        v.active_layer = Some((idx + 1).min(v.edits.layers.len().saturating_sub(1)));
                    })))
                })
                .when(idx > 0, |d| {
                    d.child(icon_button("chevron-down", tr("Move Layer Down"), t).id("ply-dn").on_click(cx.listener(move |v, _, _, cx| {
                        v.change(
                            "layer",
                            |e| {
                                if idx > 0 && idx < e.layers.len() {
                                    e.layers.swap(idx, idx - 1);
                                }
                            },
                            cx,
                        );
                        v.active_layer = Some(idx - 1);
                    })))
                });
        }
        let mut c = card(Some(tr("Layers")), t).child(header);
        if !layers.is_empty() {
            let mut list = div().flex().flex_col().gap_1().pt_2();
            for i in (0..layers.len()).rev() {
                let l = &layers[i];
                let is_active = sel == Some(i);
                list = list.child(
                    div()
                        .id(gpui::ElementId::Name(format!("ply-row-{i}").into()))
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .px_1p5()
                        .py_1()
                        .rounded_sm()
                        .border_1()
                        .border_color(if is_active { t.accent } else { t.border })
                        .bg(if is_active { with_alpha(t.accent, 0.14) } else { t.surface })
                        .cursor_pointer()
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.active_layer = Some(i);
                            cx.notify();
                        }))
                        .child(
                            div()
                                .id(gpui::ElementId::Name(format!("ply-vis-{i}").into()))
                                .size(px(18.0))
                                .flex_none()
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded_sm()
                                .border_1()
                                .border_color(if l.visible { t.accent } else { t.border })
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    cx.stop_propagation();
                                    v.change(
                                        "layer",
                                        |e| {
                                            if let Some(layer) = e.layers.get_mut(i) {
                                                layer.visible = !layer.visible;
                                            }
                                        },
                                        cx,
                                    );
                                }))
                                .when(l.visible, |d| d.child(icon("check", t.accent, 12.0))),
                        )
                        .child(div().flex_1().min_w_0().truncate().text_xs().child(l.name.clone()))
                        .child(div().flex_none().text_xs().text_color(t.text_muted).child(format!("{}%", l.opacity))),
                );
            }
            c = c.child(list);
        }
        if let Some(idx) = sel
            && let Some(active) = layers.get(idx)
        {
            let mut blends = div().flex().flex_wrap().gap_1().pt_2();
            for &mode in BlendMode::ALL {
                let on = active.blend == mode;
                blends = blends.child(button(gpui::ElementId::Name(format!("ply-b-{}", mode.label()).into()), tr(mode.label()), if on { ButtonKind::Primary } else { ButtonKind::Normal }, t).on_click(
                    cx.listener(move |v, _, _, cx| {
                        v.change(
                            "layer",
                            |e| {
                                if let Some(l) = e.layers.get_mut(idx) {
                                    l.blend = mode;
                                }
                            },
                            cx,
                        );
                    }),
                ));
            }
            c = c
                .child(
                    div().flex().items_center().justify_between().pt_2().child(div().text_xs().text_color(t.text_muted).child(tr("Opacity"))).child(stepper(
                        "ply-op",
                        format!("{}%", active.opacity),
                        44.0,
                        true,
                        t,
                        cx,
                        move |v: &mut PhotoEditor, d, shift, cx| {
                            let step = if shift { 25 } else { 5 };
                            v.change(
                                "layer",
                                |e| {
                                    if let Some(l) = e.layers.get_mut(idx) {
                                        l.opacity = (l.opacity as i64 + d * step).clamp(0, 100) as u8;
                                    }
                                },
                                cx,
                            );
                        },
                    )),
                )
                .child(blends);
        }
        c
    }

    fn adjustments(&self, t: &Theme, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let a = &self.edits.adj;
        macro_rules! s {
            ($id:literal, $label:expr, $field:ident, $range:expr, $fmt:expr) => {
                slider_row($id, $label, a.$field, $fmt(a.$field), $range, t, cx, |v: &mut PhotoEditor, n, cx| v.change($id, |e| e.adj.$field = n, cx))
            };
        }
        let signed = |v: f32| format!("{v:+.0}");
        let grayscale = a.grayscale;
        side_panel(t, 300.0)
            .child(self.layers_card(t, cx))
            .child(
                card(Some(tr("Light")), t)
                    .child(s!("exposure", tr("Exposure"), exposure, (-3.0, 3.0, 0.05), |v: f32| format!("{v:+.2} EV")))
                    .child(s!("brightness", tr("Brightness"), brightness, (-100.0, 100.0, 1.0), signed))
                    .child(s!("contrast", tr("Contrast"), contrast, (-100.0, 100.0, 1.0), signed))
                    .child(s!("gamma", tr("Gamma"), gamma, (0.2, 3.0, 0.05), |v: f32| format!("{v:.2}"))),
            )
            .child(
                card(Some(tr("Color")), t)
                    .child(s!("saturation", tr("Saturation"), saturation, (-100.0, 100.0, 1.0), signed))
                    .child(s!("vibrance", tr("Vibrance"), vibrance, (-100.0, 100.0, 1.0), signed))
                    .child(s!("temperature", tr("Temperature"), temperature, (-100.0, 100.0, 1.0), signed))
                    .child(s!("tint", tr("Tint"), tint, (-100.0, 100.0, 1.0), signed))
                    .child(s!("hue", tr("Hue"), hue, (-180.0, 180.0, 1.0), |v: f32| format!("{v:+.0}°")))
                    .child(row(
                        tr("Grayscale"),
                        None,
                        switch("grayscale", grayscale, t).on_click(cx.listener(move |v, _, _, cx| v.change("grayscale", |e| e.adj.grayscale = !grayscale, cx))),
                        t,
                    )),
            )
            .child(card(Some(tr("Detail")), t).child(s!("sharpen", tr("Sharpen"), sharpen, (0.0, 3.0, 1.0), |v: f32| format!("{v:.0}×"))).child(s!(
                "vignette",
                tr("Vignette"),
                vignette,
                (0.0, 100.0, 1.0),
                |v: f32| format!("{v:.0}%")
            )))
    }

    fn preview_area(&self, t: &Theme, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let img = self.preview.clone();
        let rect_cell = self.img_rect.clone();
        let checker = checker_colors(t);
        let crop = if self.crop_mode { self.crop_drag } else { None };
        let crop_mode = self.crop_mode;
        let accent = t.accent;
        let has_source = self.source.is_some();
        div()
            .id("photo-preview")
            .flex_1()
            .min_w_0()
            .h_full()
            .p_3()
            .relative()
            .when(crop_mode, |d| d.cursor(CursorStyle::Crosshair))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|v, ev: &MouseDownEvent, _, cx| {
                    if v.crop_mode {
                        let p = v.frac_at(ev.position);
                        v.crop_drag = Some((p, p));
                        v.dragging = true;
                        cx.notify();
                    }
                }),
            )
            .on_mouse_move(cx.listener(|v, ev: &MouseMoveEvent, _, cx| {
                if v.dragging && ev.pressed_button == Some(MouseButton::Left) {
                    let p = v.frac_at(ev.position);
                    if let Some((a, _)) = v.crop_drag {
                        v.crop_drag = Some((a, p));
                        cx.notify();
                    }
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|v, _: &MouseUpEvent, _, cx| {
                    v.dragging = false;
                    cx.notify();
                }),
            )
            .child(match img {
                Some(img) => canvas(
                    |_, _, _| {},
                    move |b, _, w, _| {
                        let (iw, ih) = render_size(&img);
                        let r = fit(b, iw, ih, false);
                        rect_cell.set(r);
                        paint_checker(w, r, 10.0, checker);
                        let _ = w.paint_image(r, r, Default::default(), 0.0, img.clone(), 0, false);
                        if let Some((a, c)) = crop {
                            let (rw, rh) = (f32::from(r.size.width), f32::from(r.size.height));
                            let sel = Bounds::from_corners(
                                point(r.origin.x + px(a.0.min(c.0) * rw), r.origin.y + px(a.1.min(c.1) * rh)),
                                point(r.origin.x + px(a.0.max(c.0) * rw), r.origin.y + px(a.1.max(c.1) * rh)),
                            );
                            let dim = with_alpha(gpui::rgb(0x000000), 0.5);
                            let (l, tp, rt, bt) = (sel.origin.x, sel.origin.y, sel.origin.x + sel.size.width, sel.origin.y + sel.size.height);
                            let (rl, rtp, rr, rb) = (r.origin.x, r.origin.y, r.origin.x + r.size.width, r.origin.y + r.size.height);
                            w.paint_quad(fill(Bounds::from_corners(point(rl, rtp), point(rr, tp)), dim));
                            w.paint_quad(fill(Bounds::from_corners(point(rl, bt), point(rr, rb)), dim));
                            w.paint_quad(fill(Bounds::from_corners(point(rl, tp), point(l, bt)), dim));
                            w.paint_quad(fill(Bounds::from_corners(point(rt, tp), point(rr, bt)), dim));
                            w.paint_quad(outline(sel, accent, gpui::BorderStyle::Solid));
                        } else if crop_mode {
                            w.paint_quad(outline(r, accent, gpui::BorderStyle::Dashed));
                        }
                    },
                )
                .size_full()
                .into_any_element(),
                None => div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_sm()
                    .text_color(t.text_muted)
                    .child(if has_source { tr("Rendering…") } else { tr("Open an Image to Start Editing") })
                    .into_any_element(),
            })
            .when(crop_mode, |d| {
                d.child(
                    div()
                        .absolute()
                        .top(px(16.0))
                        .left(px(16.0))
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(with_alpha(t.bg, 0.9))
                        .text_xs()
                        .child(tr("Drag to choose the area · Enter applies · Esc cancels")),
                )
            })
    }

    fn actions(&self, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let has = self.source.is_some();
        div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .justify_end()
            .gap_2()
            .px_3()
            .py_2()
            .border_t_1()
            .border_color(t.border)
            .when(has, |d| {
                d.child(icon_text_button("copy", "copy", tr("Copy"), ButtonKind::Normal, t).on_click(cx.listener(|v, _, _, cx| v.copy(cx))))
                    .child(icon_text_button("save-as", "save", tr("Save As…"), ButtonKind::Normal, t).on_click(cx.listener(|v, _, _, cx| v.save_as(cx))))
            })
            .when(has && !self.pipeline && self.path.is_some(), |d| {
                d.child(
                    icon_text_button("save", "save", tr("Save Copy"), ButtonKind::Primary, t)
                        .tooltip(tooltip_text(tr("Saves <name>_edited.png next to the original")))
                        .on_click(cx.listener(|v, _, _, cx| v.save_next_to_original(cx))),
                )
            })
            .when(self.pipeline, |d| {
                d.child(button("cancel", tr("Cancel"), ButtonKind::Normal, t).on_click(cx.listener(|v, _, w, cx| v.cancel(w, cx))))
                    .child(icon_text_button("done", "check", tr("Done"), ButtonKind::Primary, t).on_click(cx.listener(|v, _, _, cx| v.finish(cx))))
            })
    }
}

impl Render for PhotoEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = self.render_root(window, cx);
        crate::ui::csd::frame(root, window, cx)
    }
}

impl PhotoEditor {
    fn render_root(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + gpui::Styled + use<> {
        self.stale.drain(window);
        if self.close {
            window.remove_window();
        }
        let t = Theme::get(cx).clone();
        let has = self.source.is_some();
        window_root(&t)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|v, ev: &KeyDownEvent, w, cx| v.on_key(ev, w, cx)))
            .child(self.toolbar(&t, cx))
            .child(div().flex_1().min_h_0().flex().child(self.preview_area(&t, cx)).when(has, |d| d.child(crate::ui::scroll::scrolls("side-bar", self.adjustments(&t, cx)))))
            .child(self.actions(&t, cx))
            .children(status_bar(&self.status, self.busy, &t))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_slider_drags_are_one_step() {
        let now = Some(("contrast", Instant::now()));
        assert!(same_step(now, "contrast"));
        assert!(!same_step(now, "brightness") && !same_step(None, "contrast"));
        for click in ["geo", "grayscale", "reset"] {
            assert!(!same_step(Some((click, Instant::now())), click), "{click}");
        }
    }

    #[test]
    fn geometry_and_dims() {
        let mut img = RgbaImage::from_pixel(40, 20, image::Rgba([10, 20, 30, 255]));
        img.put_pixel(0, 0, image::Rgba([255, 0, 0, 255]));
        let e = Edits { geo: vec![Geo::RotR], adj: Adjust::default(), layers: vec![] };
        let out = render_edits(&img, &e);
        assert_eq!(out.dimensions(), (20, 40));
        // Rotating clockwise moves the top-left pixel to the top-right.
        assert_eq!(out.get_pixel(19, 0).0, [255, 0, 0, 255]);
        let e = Edits { geo: vec![Geo::Crop { x: 0.25, y: 0.5, w: 0.5, h: 0.5 }, Geo::RotL], adj: Adjust::default(), layers: vec![] };
        assert_eq!(render_edits(&img, &e).dimensions(), (10, 20));
        assert_eq!(geo_dims(40, 20, &e.geo), (10, 20));
        // The same crop fractions give proportional results at preview size.
        assert_eq!(geo_dims(400, 200, &e.geo), (100, 200));
    }

    #[test]
    fn sharpen_preview_matches_the_output() {
        // A soft 1-px-scale texture: sharpening the shrunk copy would exaggerate it.
        let src = RgbaImage::from_fn(400, 200, |x, y| {
            let v = if (x / 2 + y / 2) % 2 == 0 { 120 } else { 136 };
            image::Rgba([v, v, v, 255])
        });
        let base = captare_image::encode::thumbnail(&src, 100, 100);
        let e = Edits { geo: vec![Geo::RotR], adj: Adjust { sharpen: 3.0, ..Default::default() }, layers: vec![] };
        let shown = render_preview(&src, &base, &e);
        assert_eq!(shown.dimensions(), geo_dims(base.width(), base.height(), &e.geo));
        let expected = captare_image::ops::resize(&render_edits(&src, &e), shown.width(), shown.height(), image::imageops::FilterType::Triangle);
        assert_eq!(shown, expected);
        // Without sharpening the small copy is used as before.
        let plain = Edits { geo: vec![], adj: Adjust { exposure: 0.3, ..Default::default() }, layers: vec![] };
        assert_eq!(render_preview(&src, &base, &plain), render_edits(&base, &plain));
    }

    #[test]
    fn neutral_adjustments_are_identity() {
        assert!(effects(&Adjust::default()).is_empty());
        let a = Adjust { exposure: 0.5, grayscale: true, sharpen: 2.0, ..Default::default() };
        assert_eq!(effects(&a).len(), 4);
        let img = RgbaImage::from_pixel(4, 4, image::Rgba([200, 100, 50, 255]));
        let gray = render_edits(&img, &Edits { geo: vec![], adj: Adjust { grayscale: true, ..Default::default() }, layers: vec![] });
        let p = gray.get_pixel(1, 1).0;
        assert!(p[0] == p[1] && p[1] == p[2]);
    }

    #[test]
    fn overlay_layers_composite_with_blend_and_opacity() {
        let base = RgbaImage::from_pixel(4, 4, image::Rgba([200, 100, 50, 255]));
        let overlay = Arc::new(RgbaImage::from_pixel(2, 2, image::Rgba([100, 200, 50, 255])));
        let e = Edits {
            geo: vec![],
            adj: Adjust::default(),
            layers: vec![PhotoLayer { name: "Tint".into(), image: overlay.clone(), visible: true, opacity: 100, blend: BlendMode::Multiply }],
        };
        let out = render_edits(&base, &e);
        assert_eq!(out.dimensions(), (4, 4));
        assert!((out.get_pixel(1, 1).0[0] as i32 - 78).abs() <= 1);
        let hidden = Edits {
            layers: vec![PhotoLayer { name: "Tint".into(), image: overlay, visible: false, opacity: 100, blend: BlendMode::Multiply }],
            ..Edits::default()
        };
        assert_eq!(render_edits(&base, &hidden), base);
    }
}
