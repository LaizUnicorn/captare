//! Pixel editor: a zoomed pixel grid for small images (icons, sprites).
//!
//! ShareX has no pixel editor, so this follows what standard pixel editors (Aseprite,
//! Piskel, Paint.NET) offer: pencil, eraser, dither, fill (contiguous or global, with
//! tolerance), eyedropper, line, rectangle and ellipse (outline or filled), rectangle
//! selection with move / copy / cut / paste, brush sizes, mirror drawing, primary and
//! secondary colours, recent and image palettes, pixel and tile grids, canvas resize,
//! scale, flip and rotate, undo / redo, transparency, a live preview and scaled export.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    App, Bounds, Context, ElementId, FocusHandle, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, RenderImage, ScrollWheelEvent, Window, canvas,
    div, point, prelude::*, px, size,
};
use image::RgbaImage;

use super::*;
use crate::i18n::n_;
use crate::theme::with_alpha;
use crate::ui::widgets::*;

mod anim;
mod canvas_view;
mod draw;
pub(super) mod layers;
mod panels;

use anim::{MAX_DELAY_MS, MIN_DELAY_MS, Timeline};
use draw::{Color, FillMode, Px};
use layers::{BlendMode, LayerHistory, LayerStack};

/// Largest side the editor accepts (bigger images are offered a downscale).
const MAX_SIDE: u32 = 512;
const ZOOMS: &[f32] = &[1.0, 2.0, 3.0, 4.0, 6.0, 8.0, 12.0, 16.0, 24.0, 32.0, 48.0, 64.0];
const PALETTE: &[u32] = &[
    0x000000, 0x1d2b53, 0x7e2553, 0x008751, 0xab5236, 0x5f574f, 0xc2c3c7, 0xfff1e8, 0xff004d, 0xffa300, 0xffec27, 0x00e436, 0x29adff, 0x83769c, 0xff77a8, 0xffccaa, 0xffffff,
    0x808080,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tool {
    Pencil,
    Eraser,
    Dither,
    Fill,
    Eyedropper,
    Line,
    Rect,
    Ellipse,
    Select,
}

impl Tool {
    /// (tool, icon, tooltip, key).
    const ALL: &'static [(Tool, &'static str, &'static str, &'static str)] = &[
        (Tool::Pencil, "pen", n_("Pencil (B) · Shift+Click Draws a Line"), "b"),
        (Tool::Eraser, "eraser", n_("Eraser (E)"), "e"),
        (Tool::Dither, "grid", n_("Dither Brush (D)"), "d"),
        (Tool::Fill, "bucket", n_("Fill (G)"), "g"),
        (Tool::Eyedropper, "color", n_("Eyedropper (I) · Alt+Click Picks with Any Tool"), "i"),
        (Tool::Line, "line", n_("Line (L)"), "l"),
        (Tool::Rect, "rect", n_("Rectangle (R)"), "r"),
        (Tool::Ellipse, "ellipse", n_("Ellipse (O)"), "o"),
        (Tool::Select, "select", n_("Select (M) · Drag Inside to Move"), "m"),
    ];

    fn by_key(k: &str) -> Option<Tool> {
        match k {
            "p" => Some(Tool::Pencil),
            "f" => Some(Tool::Fill),
            _ => Tool::ALL.iter().find(|t| t.3 == k).map(|t| t.0),
        }
    }

    fn uses_brush(self) -> bool {
        matches!(self, Tool::Pencil | Tool::Eraser | Tool::Dither | Tool::Line | Tool::Rect | Tool::Ellipse)
    }
}

struct Stroke {
    start: Px,
    last: Px,
    /// Canvas before the stroke; shapes are redrawn on top of it while dragging.
    snapshot: RgbaImage,
    secondary: bool,
}

/// Pixels lifted out of the canvas by a selection move or a paste.
struct Floating {
    img: RgbaImage,
    at: Px,
    /// Canvas without the floating pixels.
    under: RgbaImage,
}

enum SelDrag {
    /// Drawing a new selection rectangle.
    Rect,
    /// Moving the floating pixels; pointer offset from their top-left.
    Move(Px),
}

pub(super) struct PixelEditor {
    /// Cached flattened composite of `layers` (always `Some` iff `layers` is `Some`).
    canvas: Option<RgbaImage>,
    layers: Option<LayerStack>,
    timeline: Option<Timeline>,
    onion_skin: bool,
    onion_img: Option<RgbaImage>,
    playing: bool,
    play_gen: u64,
    /// The canvas as it was opened, created, or last saved or copied: closing asks first
    /// when it has changed since.
    kept: Option<RgbaImage>,
    asking: Rc<Cell<bool>>,
    /// The PNG or other file Save writes to; `None` when the canvas is not that file's
    /// picture (new, pasted, or downscaled from a larger one).
    path: Option<PathBuf>,
    /// Suggested name for exports, without the extension.
    name: String,
    tool: Tool,
    primary: Color,
    secondary: Color,
    recent: Vec<Color>,
    brush: u32,
    filled: bool,
    mirror_x: bool,
    mirror_y: bool,
    fill_mode: FillMode,
    tolerance: u8,
    history: LayerHistory,
    zoom: f32,
    pan: (f32, f32),
    grid: bool,
    /// Tile grid every N pixels (0 = off).
    tile: u32,
    load_gen: u64,
    stroke: Option<Stroke>,
    /// Last pencil point, for Shift+click lines.
    last_point: Option<Px>,
    selection: Option<(Px, Px)>,
    floating: Option<Floating>,
    sel_drag: Option<SelDrag>,
    panning: Option<gpui::Point<Pixels>>,
    hover: Option<Px>,
    area: Bounds<Pixels>,
    fit_pending: bool,
    cache: Option<Arc<RenderImage>>,
    stale: Stale,
    new_w: u32,
    new_h: u32,
    new_transparent: bool,
    show_new: bool,
    show_resize: bool,
    resize_center: bool,
    export_scale: u32,
    image_colors: Option<Vec<Color>>,
    large: Option<(PathBuf, Arc<RgbaImage>)>,
    status: String,
    focus: FocusHandle,
}

pub(super) fn open(file: Option<PathBuf>, cx: &mut App) {
    let opts = window_options(tr("Pixel Editor"), 1080.0, 740.0, (680.0, 480.0), cx);
    let res = crate::ui::window::open(cx, opts, |window, cx| {
        let view = cx.new(|cx| {
            let mut v = PixelEditor::new(cx);
            match file {
                Some(f) => v.load(f, cx),
                #[cfg(debug_assertions)]
                None if crate::debug_hooks::flag(crate::debug_hooks::PIXEL_DEMO) => v.demo(),
                None => {}
            }
            v
        });
        let fh = view.read(cx).focus.clone();
        fh.focus(window, cx);
        let v2 = view.clone();
        crate::ui::csd::has_edits(window, move |cx| v2.read(cx).unsaved());
        let v2 = view.clone();
        crate::ui::csd::on_close(window, cx, move |window, cx| {
            if !v2.read(cx).unsaved() {
                return true;
            }
            let (v3, asking) = (v2.clone(), v2.read(cx).asking.clone());
            ask_discard(&asking, window, cx, move |window, cx| {
                v3.update(cx, |v, _| v.kept = v.canvas.clone());
                crate::ui::csd::request_close(window, cx);
            });
            false
        });
        view
    });
    if let Err(e) = res {
        log::error!("cannot open pixel editor: {e:#}");
    }
}

fn rgba(c: Color) -> gpui::Rgba {
    gpui::Rgba::new(c[0] as f32 / 255.0, c[1] as f32 / 255.0, c[2] as f32 / 255.0, c[3] as f32 / 255.0)
}

impl PixelEditor {
    fn new(cx: &mut Context<Self>) -> Self {
        PixelEditor {
            canvas: None,
            layers: None,
            timeline: None,
            onion_skin: false,
            onion_img: None,
            playing: false,
            play_gen: 0,
            kept: None,
            asking: Rc::default(),
            path: None,
            name: stem_of(None, "pixel-art"),
            tool: Tool::Pencil,
            primary: [0, 0, 0, 255],
            secondary: [0, 0, 0, 0],
            recent: Vec::new(),
            brush: 1,
            filled: false,
            mirror_x: false,
            mirror_y: false,
            fill_mode: FillMode::Contiguous,
            tolerance: 0,
            load_gen: 0,
            history: LayerHistory::default(),
            zoom: 16.0,
            pan: (0.0, 0.0),
            grid: true,
            tile: 0,
            stroke: None,
            last_point: None,
            selection: None,
            floating: None,
            sel_drag: None,
            panning: None,
            hover: None,
            area: Bounds::default(),
            fit_pending: true,
            cache: None,
            stale: Stale::default(),
            new_w: 32,
            new_h: 32,
            new_transparent: true,
            show_new: true,
            show_resize: false,
            resize_center: true,
            export_scale: 1,
            image_colors: None,
            large: None,
            status: String::new(),
            focus: cx.focus_handle(),
        }
    }

    #[cfg(debug_assertions)]
    fn demo(&mut self) {
        use draw::*;
        let mut img = RgbaImage::new(16, 16);
        plot(&mut img, &rect_points((1, 1), (14, 14), false), [41, 173, 255, 255]);
        plot(&mut img, &line_points((1, 14), (14, 1)), [255, 0, 77, 255]);
        flood_fill(&mut img, 3, 10, [255, 236, 39, 255], FillMode::Contiguous, 0);
        plot(&mut img, &ellipse_points((8, 3), (12, 7), true), [0, 228, 54, 255]);
        self.set_canvas(img, None);
        self.selection = Some(((2, 9), (6, 12)));
        self.mirror_x = true;
        self.tile = 8;
        self.recent = vec![[255, 0, 77, 255], [41, 173, 255, 255]];
    }

    /// The canvas has changes that would be lost (pixels being moved are drawn on it).
    fn unsaved(&self) -> bool {
        self.canvas != self.kept
    }

    /// Do something that replaces the canvas, asking first when that would lose changes.
    fn replacing(&mut self, window: &mut Window, cx: &mut Context<Self>, f: impl FnOnce(&mut Self, &mut Context<Self>) + 'static) {
        if !self.unsaved() {
            return f(self, cx);
        }
        let this = cx.entity();
        ask_discard(&self.asking.clone(), window, cx, move |_, cx| this.update(cx, |v, cx| f(v, cx)));
    }

    fn set_canvas(&mut self, img: RgbaImage, path: Option<PathBuf>) {
        self.stop_playback();
        let initial = LayerStack::single("Layer 1", img.clone());
        self.kept = Some(img.clone());
        self.timeline = Some(Timeline::single(initial.clone()));
        self.layers = Some(initial);
        self.canvas = Some(img);
        self.onion_img = None;
        self.name = stem_of(path.as_ref(), "pixel-art");
        self.path = path;
        self.history = LayerHistory::default();
        self.stroke = None;
        self.sel_drag = None;
        self.pan = (0.0, 0.0);
        self.fit_pending = true;
        self.show_new = false;
        self.large = None;
        self.selection = None;
        self.floating = None;
        self.last_point = None;
        self.invalidate();
    }

    fn active_image(&self) -> Option<&RgbaImage> {
        self.layers.as_ref().map(LayerStack::active_image)
    }

    fn active_image_mut(&mut self) -> Option<&mut RgbaImage> {
        self.layers.as_mut().map(LayerStack::active_image_mut)
    }

    fn recomposite(&mut self) {
        self.canvas = self.layers.as_ref().map(LayerStack::composite);
        self.invalidate();
    }

    fn refresh_onion(&mut self) {
        self.onion_img = if self.onion_skin && !self.playing {
            self.timeline.as_ref().and_then(Timeline::onion_image)
        } else {
            None
        };
    }

    fn apply_switched_frame(&mut self, next: LayerStack) {
        self.layers = Some(next);
        self.history = LayerHistory::default();
        self.stroke = None;
        self.sel_drag = None;
        self.selection = None;
        self.floating = None;
        self.refresh_onion();
        self.recomposite();
    }

    fn switch_frame(&mut self, idx: usize) {
        self.commit_floating();
        let (Some(cur), Some(tl)) = (self.layers.clone(), self.timeline.as_mut()) else {
            return;
        };
        if let Some(next) = tl.switch_to(idx, cur) {
            self.apply_switched_frame(next);
        }
    }

    fn add_frame_blank(&mut self) {
        self.stop_playback();
        self.commit_floating();
        let (Some(cur), Some(tl)) = (self.layers.clone(), self.timeline.as_mut()) else {
            return;
        };
        let next = tl.add_blank(cur);
        self.apply_switched_frame(next);
    }

    fn duplicate_frame(&mut self) {
        self.stop_playback();
        self.commit_floating();
        let (Some(cur), Some(tl)) = (self.layers.clone(), self.timeline.as_mut()) else {
            return;
        };
        let next = tl.duplicate_current(cur);
        self.apply_switched_frame(next);
    }

    fn delete_frame(&mut self) {
        self.stop_playback();
        self.commit_floating();
        if let Some(next) = self.timeline.as_mut().and_then(Timeline::delete_current) {
            self.apply_switched_frame(next);
        }
    }

    fn move_frame(&mut self, next: bool) {
        self.stop_playback();
        self.commit_floating();
        let (Some(cur), Some(tl)) = (self.layers.clone(), self.timeline.as_mut()) else {
            return;
        };
        let moved = if next { tl.move_next(cur) } else { tl.move_prev(cur) };
        if moved {
            self.refresh_onion();
            self.invalidate();
        }
    }

    fn stop_playback(&mut self) {
        if self.playing {
            self.playing = false;
            self.play_gen = self.play_gen.wrapping_add(1);
            self.refresh_onion();
        }
    }

    fn toggle_playback(&mut self, cx: &mut Context<Self>) {
        if self.playing {
            self.stop_playback();
            return;
        }
        let len = self.timeline.as_ref().map_or(0, Timeline::len);
        if len <= 1 {
            return;
        }
        self.commit_floating();
        self.playing = true;
        self.refresh_onion();
        self.play_gen = self.play_gen.wrapping_add(1);
        let gen_id = self.play_gen;
        cx.spawn(async move |this, cx| {
            loop {
                let wait_ms = this
                    .update(cx, |v, _| {
                        if !v.playing || v.play_gen != gen_id {
                            return None;
                        }
                        let len = v.timeline.as_ref().map_or(0, Timeline::len);
                        if len <= 1 {
                            v.stop_playback();
                            return None;
                        }
                        Some(v.timeline.as_ref().map_or(100, Timeline::current_delay_ms))
                    })
                    .ok()
                    .flatten();
                let Some(wait_ms) = wait_ms else {
                    break;
                };
                cx.background_executor().timer(std::time::Duration::from_millis(u64::from(wait_ms))).await;
                let keep_going = this
                    .update(cx, |v, cx| {
                        if !v.playing || v.play_gen != gen_id {
                            return false;
                        }
                        let (cur_idx, len) = v.timeline.as_ref().map_or((0, 0), |t| (t.current, t.len()));
                        if len <= 1 {
                            v.stop_playback();
                            return false;
                        }
                        let next_idx = (cur_idx + 1) % len;
                        v.switch_frame(next_idx);
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        })
        .detach();
    }

    fn export_gif(&mut self, cx: &mut Context<Self>) {
        self.stop_playback();
        self.commit_floating();
        let (Some(cur), Some(tl)) = (self.layers.as_ref(), self.timeline.as_ref()) else {
            return;
        };
        let scale = self.export_scale;
        let frames: Vec<(RgbaImage, u32)> = tl
            .export_frames(cur)
            .into_iter()
            .map(|(img, ms)| (if scale > 1 { draw::scale(&img, scale, 1) } else { img }, ms))
            .collect();
        let (w, h) = self.size();
        let actual = draw::scale_up(w, h, scale);
        let suffix = if actual > 1 { format!("@{actual}x") } else { String::new() };
        let name = format!("{}{suffix}.gif", self.name);
        cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async move {
                let bytes = anim::encode_gif(&frames)?;
                let Some(to) = crate::ui::dialogs::save_file_dialog_as(tr("Export GIF"), &name, "GIF", "gif")? else {
                    return Ok(None);
                };
                to.write(&bytes).map(Some)
            })
            .await;
            let _ = this.update(cx, |v, cx| {
                match r {
                    Ok(Some(p)) => v.status = trf!("Saved {path}", path = p.display()),
                    Ok(None) => {}
                    Err(e) => {
                        crate::trail::error("pixel editor: cannot export GIF", &e);
                        v.status = trf!("Failed: {error}", error = format!("{e:#}"))
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn edit_layers(&mut self, f: impl FnOnce(&mut LayerStack)) {
        self.commit_floating();
        if self.layers.is_some() {
            self.push_undo();
            if let Some(s) = self.layers.as_mut() {
                f(s);
            }
            self.recomposite();
        }
    }

    fn clear_active_layer(&mut self) {
        self.commit_floating();
        let (w, h) = self.size();
        if w == 0 || h == 0 {
            return;
        }
        self.push_undo();
        if let Some(img) = self.active_image_mut() {
            *img = RgbaImage::new(w, h);
        }
        self.selection = None;
        self.recomposite();
    }

    fn invalidate(&mut self) {
        let old = self.cache.take();
        self.stale.push(old);
        // The canvas may have become smaller under the pointer.
        self.hover = self.hover.filter(|p| self.in_canvas(*p));
        self.image_colors = None;
    }

    fn size(&self) -> (u32, u32) {
        self.canvas.as_ref().map(|c| c.dimensions()).unwrap_or((0, 0))
    }

    fn create(&mut self) {
        let (w, h) = (self.new_w, self.new_h);
        let bg = if self.new_transparent { [0, 0, 0, 0] } else { [255, 255, 255, 255] };
        self.set_canvas(RgbaImage::from_pixel(w, h, image::Rgba(bg)), None);
        self.status = trf!("New {w} × {h} canvas", w, h);
    }

    fn pick(&mut self, cx: &mut Context<Self>) {
        pick_file(tr("Open Image"), IMAGE_FILTER, cx, |v, p, cx| v.load(p, cx), |v, e| v.status = e);
    }

    fn load(&mut self, p: PathBuf, cx: &mut Context<Self>) {
        self.load_gen = self.load_gen.wrapping_add(1);
        let generation = self.load_gen;
        self.status = tr("Loading…").into();
        cx.spawn(async move |this, cx| {
            let p2 = p.clone();
            let r = cx.background_spawn(async move { captare_image::encode::open(&p2) }).await;
            let _ = this.update(cx, |v, cx| {
                if v.load_gen != generation {
                    return;
                }
                match r {
                    Ok(img) if img.width() <= MAX_SIDE && img.height() <= MAX_SIDE => {
                        v.status = format!("{} × {}", img.width(), img.height());
                        v.set_canvas(img, Some(p));
                    }
                    Ok(img) => {
                        v.status.clear();
                        v.large = Some((p, Arc::new(img)));
                    }
                    Err(e) => {
                        crate::trail::error("pixel editor: cannot open the image", &e);
                        v.status = trf!("Cannot open image: {error}", error = format!("{e:#}"))
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn downscale_large(&mut self, side: u32, cx: &mut Context<Self>) {
        let Some((p, img)) = self.large.take() else {
            return;
        };
        self.load_gen = self.load_gen.wrapping_add(1);
        let generation = self.load_gen;
        cx.spawn(async move |this, cx| {
            let out = cx.background_spawn(async move { captare_image::encode::thumbnail(&img, side, side) }).await;
            let _ = this.update(cx, |v, cx| {
                if v.load_gen != generation {
                    return;
                }
                v.status = trf!("Downscaled to {w} × {h}", w = out.width(), h = out.height());
                // Not the file's picture any more: Save must not shrink the original.
                let name = format!("{}_{}x{}", stem_of(Some(&p), "pixel-art"), out.width(), out.height());
                v.set_canvas(out, None);
                v.name = name;
                cx.notify();
            });
        })
        .detach();
    }

    fn push_undo(&mut self) {
        if let Some(s) = &self.layers {
            self.history.push(s.clone());
        }
    }

    fn do_undo(&mut self) {
        self.step_history(LayerHistory::undo);
    }

    fn do_redo(&mut self) {
        self.step_history(LayerHistory::redo);
    }

    fn step_history(&mut self, step: fn(&mut LayerHistory, &mut LayerStack) -> bool) {
        // Not while the mouse is drawing or selecting: that stroke's undo step is still open.
        if self.stroke.is_some() || self.sel_drag.is_some() {
            return;
        }
        self.commit_floating();
        if self.layers.as_mut().is_some_and(|s| step(&mut self.history, s)) {
            self.selection = None;
            self.recomposite();
        }
    }

    /// Replace all layers across all frames with an undo step (transforms, resizes).
    fn transform(&mut self, f: fn(&RgbaImage) -> RgbaImage) {
        self.commit_floating();
        let Some(before) = self.layers.clone() else {
            return;
        };
        let mut after = before.clone();
        after.transform_all(f);
        if let Some(tl) = self.timeline.as_mut() {
            tl.transform_inactive(f);
        }
        if after == before {
            return;
        }
        self.history.push(before);
        self.layers = Some(after);
        self.selection = None;
        self.refresh_onion();
        self.recomposite();
    }

    fn transform_with(&mut self, f: impl Fn(&RgbaImage) -> RgbaImage) {
        self.commit_floating();
        let Some(before) = self.layers.clone() else {
            return;
        };
        let mut after = before.clone();
        after.transform_all(&f);
        if let Some(tl) = self.timeline.as_mut() {
            tl.transform_inactive(&f);
        }
        if after == before {
            return;
        }
        self.history.push(before);
        self.layers = Some(after);
        self.selection = None;
        self.refresh_onion();
        self.recomposite();
    }

    fn use_color(&mut self, c: Color) {
        if c[3] > 0 {
            self.recent.retain(|r| *r != c);
            self.recent.insert(0, c);
            self.recent.truncate(12);
        }
    }

    fn set_primary(&mut self, c: Color) {
        self.primary = c;
        if matches!(self.tool, Tool::Eraser | Tool::Eyedropper) {
            self.tool = Tool::Pencil;
        }
    }

    // ---- selection ---------------------------------------------------------------------

    /// Stamp the floating pixels back into the active layer.
    fn commit_floating(&mut self) {
        let Some(f) = self.floating.take() else {
            return;
        };
        let mut img = f.under;
        draw::stamp(&mut img, &f.img, f.at);
        if let Some(active) = self.active_image_mut() {
            *active = img;
        }
        self.recomposite();
    }

    /// Lift the selected pixels from the active layer into a floating buffer (for moving).
    fn lift_selection(&mut self) -> bool {
        if self.floating.is_some() {
            return true;
        }
        let (Some((a, b)), Some(c)) = (self.selection, self.active_image()) else {
            return false;
        };
        let Some((at, img)) = draw::copy_rect(c, a, b) else {
            return false;
        };
        let mut under = c.clone();
        self.push_undo();
        draw::plot(&mut under, &draw::rect_points(at, (at.0 + img.width() as i32 - 1, at.1 + img.height() as i32 - 1), true), [0, 0, 0, 0]);
        self.floating = Some(Floating { img, at, under });
        true
    }

    /// Move the floating pixels to `at` on the active layer and refresh the composite.
    fn place_floating(&mut self, at: Px) {
        let Some(f) = self.floating.as_mut() else {
            return;
        };
        f.at = at;
        let mut img = f.under.clone();
        draw::stamp(&mut img, &f.img, at);
        let (w, h) = (f.img.width() as i32, f.img.height() as i32);
        self.selection = Some((at, (at.0 + w - 1, at.1 + h - 1)));
        if let Some(active) = self.active_image_mut() {
            *active = img;
        }
        self.recomposite();
    }

    fn selection_image(&self) -> Option<RgbaImage> {
        if let Some(f) = &self.floating {
            return Some(f.img.clone());
        }
        match self.selection {
            Some((a, b)) => self.active_image().and_then(|c| draw::copy_rect(c, a, b)).map(|(_, i)| i),
            None => self.canvas.clone(),
        }
    }

    fn delete_selection(&mut self) {
        if let Some(f) = self.floating.take() {
            // Drop the lifted pixels (their undo step was taken when lifting).
            if let Some(active) = self.active_image_mut() {
                *active = f.under;
            }
            self.selection = None;
            self.recomposite();
            return;
        }
        let (Some((a, b)), Some(_)) = (self.selection, self.active_image()) else {
            return;
        };
        self.push_undo();
        if let Some(c) = self.active_image_mut() {
            draw::plot(c, &draw::rect_points(a, b, true), [0, 0, 0, 0]);
        }
        self.recomposite();
    }

    fn paste(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let img = cx
                .background_spawn(async {
                    use captare_capture::clipboard::ClipboardContent as C;
                    match captare_capture::clipboard::get()? {
                        C::Image { data, .. } => captare_image::encode::decode(&data),
                        C::Files(f) if !f.is_empty() => captare_image::encode::open(&f[0]),
                        _ => anyhow::bail!(tr("the clipboard has no image")),
                    }
                })
                .await;
            let _ = this.update(cx, |v, cx| {
                match img {
                    Ok(img) if v.canvas.is_none() && img.width() <= MAX_SIDE && img.height() <= MAX_SIDE => v.set_canvas(img, None),
                    Ok(img) if img.width() <= MAX_SIDE && img.height() <= MAX_SIDE => {
                        v.commit_floating();
                        v.push_undo();
                        let under = v.active_image().cloned().unwrap_or_default();
                        let at = v.hover.unwrap_or((0, 0));
                        v.floating = Some(Floating { img, at, under });
                        v.place_floating(at);
                        v.tool = Tool::Select;
                        v.status = tr("Pasted · drag to move, Enter to apply").into();
                    }
                    Ok(_) => v.status = trf!("The pasted image is larger than {max} px", max = MAX_SIDE),
                    Err(e) => {
                        crate::trail::error("pixel editor: cannot paste", &e);
                        v.status = trf!("Cannot paste: {error}", error = format!("{e:#}"))
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    // ---- zoom --------------------------------------------------------------------------

    fn origin(&self) -> (f32, f32) {
        let Some(c) = &self.canvas else {
            return (0.0, 0.0);
        };
        let cx = f32::from(self.area.origin.x) + f32::from(self.area.size.width) / 2.0;
        let cy = f32::from(self.area.origin.y) + f32::from(self.area.size.height) / 2.0;
        ((cx - c.width() as f32 * self.zoom / 2.0 + self.pan.0).round(), (cy - c.height() as f32 * self.zoom / 2.0 + self.pan.1).round())
    }

    fn pixel_at(&self, p: gpui::Point<Pixels>) -> Px {
        let (ox, oy) = self.origin();
        (((f32::from(p.x) - ox) / self.zoom).floor() as i32, ((f32::from(p.y) - oy) / self.zoom).floor() as i32)
    }

    fn in_canvas(&self, (x, y): Px) -> bool {
        self.canvas.as_ref().is_some_and(|c| x >= 0 && y >= 0 && (x as u32) < c.width() && (y as u32) < c.height())
    }

    fn set_zoom(&mut self, z: f32) {
        self.zoom = z.clamp(ZOOMS[0], ZOOMS[ZOOMS.len() - 1]);
        self.invalidate();
    }

    fn zoom_step(&mut self, up: bool) {
        let z = if up { ZOOMS.iter().copied().find(|&z| z > self.zoom) } else { ZOOMS.iter().rev().copied().find(|&z| z < self.zoom) };
        if let Some(z) = z {
            self.set_zoom(z);
        }
    }

    fn fit_zoom(&mut self) {
        let Some(c) = &self.canvas else { return };
        let (aw, ah) = (f32::from(self.area.size.width) - 32.0, f32::from(self.area.size.height) - 32.0);
        if aw <= 0.0 || ah <= 0.0 {
            return;
        }
        let best = ZOOMS.iter().copied().rfind(|&z| c.width() as f32 * z <= aw && c.height() as f32 * z <= ah).unwrap_or(1.0);
        self.pan = (0.0, 0.0);
        self.set_zoom(best);
    }

    // ---- keyboard ----------------------------------------------------------------------

    fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let m = &ev.keystroke.modifiers;
        let ctrl = m.control || m.platform;
        let k = ev.keystroke.key.as_str();
        // Typing in the colour field: the keys are its own, not shortcuts.
        if !self.focus.is_focused(window) && !(ctrl && matches!(k, "s" | "n" | "o")) {
            if matches!(k, "enter" | "escape") {
                self.focus.focus(window, cx);
                cx.notify();
            }
            return;
        }
        // "#" and the brackets by what the key types: Shift+3 is "3" with Shift, and AltGr
        // layouts type the brackets with Ctrl+Alt held.
        let k = match ev.keystroke.key_char.as_deref() {
            Some(c @ ("#" | "[" | "]")) => c,
            _ => k,
        };
        match k {
            "z" if ctrl && m.shift => self.do_redo(),
            "z" if ctrl => self.do_undo(),
            "y" if ctrl => self.do_redo(),
            "c" if ctrl => self.copy(cx),
            "x" if ctrl => {
                self.copy(cx);
                self.delete_selection();
            }
            "v" if ctrl => self.paste(cx),
            "a" if ctrl => {
                self.commit_floating();
                let (w, h) = self.size();
                self.selection = (w > 0).then(|| ((0, 0), (w as i32 - 1, h as i32 - 1)));
            }
            "s" if ctrl => self.save(cx),
            "n" if ctrl => self.show_new = true,
            "o" if ctrl => self.replacing(window, cx, |v, cx| v.pick(cx)),
            "delete" | "backspace" => self.delete_selection(),
            "escape" => {
                self.commit_floating();
                self.selection = None;
                self.show_new = self.show_new && self.canvas.is_none();
                self.show_resize = false;
            }
            "enter" => {
                self.commit_floating();
            }
            "left" | "right" | "up" | "down" if self.floating.is_some() => {
                let d = if m.shift { 8 } else { 1 };
                let (dx, dy) = match k {
                    "left" => (-d, 0),
                    "right" => (d, 0),
                    "up" => (0, -d),
                    _ => (0, d),
                };
                if let Some(at) = self.floating.as_ref().map(|f| f.at) {
                    self.place_floating((at.0 + dx, at.1 + dy));
                }
            }
            "left" | "right" | "up" | "down" if ctrl => {
                let (dx, dy) = match k {
                    "left" => (-1, 0),
                    "right" => (1, 0),
                    "up" => (0, -1),
                    _ => (0, 1),
                };
                self.transform_with(|c| draw::shift_wrap(c, dx, dy));
            }
            "x" => std::mem::swap(&mut self.primary, &mut self.secondary),
            "[" => self.brush = (self.brush - 1).max(1),
            "]" => self.brush = (self.brush + 1).min(16),
            k if crate::ui::keys::zoom_in(k) => self.zoom_step(true),
            k if crate::ui::keys::zoom_out(k) => self.zoom_step(false),
            "0" => self.fit_zoom(),
            "#" => self.grid = !self.grid,
            key if !ctrl => match Tool::by_key(key) {
                Some(t) => self.set_tool(t),
                None => return,
            },
            _ => return,
        }
        cx.notify();
    }

    fn set_tool(&mut self, t: Tool) {
        if t != Tool::Select {
            self.commit_floating();
            self.selection = None;
        }
        self.tool = t;
    }

    // ---- output ------------------------------------------------------------------------

    fn export_image(&self) -> Option<RgbaImage> {
        let img = self.canvas.clone()?;
        Some(if self.export_scale > 1 { draw::scale(&img, self.export_scale, 1) } else { img })
    }

    fn export(&mut self, cx: &mut Context<Self>) {
        let Some(img) = self.export_image() else {
            return;
        };
        let (w, h) = self.size();
        let scale = draw::scale_up(w, h, self.export_scale);
        let suffix = if scale > 1 { format!("@{scale}x") } else { String::new() };
        let name = format!("{}{suffix}.png", self.name);
        let canvas = self.canvas.clone();
        cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async move { save_png_dialog(&img, &name) }).await;
            let _ = this.update(cx, |v, cx| {
                match r {
                    Ok(Some(p)) => {
                        v.kept = canvas;
                        v.status = trf!("Saved {path}", path = p.display());
                    }
                    Ok(None) => {}
                    Err(e) => {
                        crate::trail::error("pixel editor: cannot export", &e);
                        v.status = trf!("Failed: {error}", error = format!("{e:#}"))
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Save over the opened PNG (at 1×); other files go through Export.
    fn save(&mut self, cx: &mut Context<Self>) {
        let is_png = self.path.as_ref().and_then(|p| p.extension()).is_some_and(|e| e.eq_ignore_ascii_case("png"));
        let (Some(path), true) = (self.path.clone(), is_png) else {
            return self.export(cx);
        };
        self.commit_floating();
        let Some(img) = self.canvas.clone() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let (canvas, from) = (img.clone(), path.clone());
            let opts = captare_image::encode::EncodeOptions { png_compression: captare_core::config::PngCompression::Fast, ..Default::default() };
            let r = cx.background_spawn(async move { crate::ui::editor::replace_file(&path, &img, opts) }).await;
            let _ = this.update(cx, |v, cx| {
                v.status = match r {
                    Ok(out) => {
                        let s = trf!("Saved {path}", path = out.display());
                        // Unless another image was opened meanwhile.
                        if v.path.as_ref() == Some(&from) {
                            v.kept = Some(canvas);
                            v.path = Some(out);
                        }
                        s
                    }
                    Err(e) => {
                        crate::trail::error("pixel editor: cannot save", &e);
                        trf!("Failed: {error}", error = format!("{e:#}"))
                    }
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        let Some(img) = self.selection_image() else {
            return;
        };
        // The whole picture, not a part of it.
        let canvas = (self.selection.is_none() && self.floating.is_none()).then(|| img.clone());
        cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async move { copy_png(&img) }).await;
            let _ = this.update(cx, |v, cx| {
                v.status = match r {
                    Ok(()) => {
                        if canvas.is_some() {
                            v.kept = canvas;
                        }
                        tr("Copied to clipboard").into()
                    }
                    Err(e) => {
                        crate::trail::error("pixel editor: cannot copy", &e);
                        trf!("Failed: {error}", error = format!("{e:#}"))
                    }
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// Continue in the image editor (annotations, effects, upload).
    fn open_in_editor(&mut self, cx: &mut Context<Self>) {
        let Some(img) = self.export_image() else {
            return;
        };
        // Enlarged for export, it is no longer the file's picture: the editor asks where to save.
        match self.path.clone().filter(|_| self.export_scale <= 1) {
            Some(p) => drop(crate::ui::editor::open(img, crate::ui::editor::EditorMode::File(p), cx)),
            None => drop(crate::ui::editor::open(img, crate::ui::editor::EditorMode::Untitled, cx)),
        }
    }
}

impl Render for PixelEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = self.render_root(window, cx);
        crate::ui::csd::frame(root, window, cx)
    }
}

impl PixelEditor {
    fn render_root(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + gpui::Styled + use<> {
        self.stale.drain(window);
        if self.cache.is_none() {
            self.cache = self.canvas.as_ref().map(crate::images::to_render);
        }
        let t = Theme::get(cx).clone();
        let overlay = if let Some(c) = self.large_card(&t, cx) {
            Some(c)
        } else if self.show_new || self.canvas.is_none() {
            Some(self.new_card(&t, cx))
        } else if self.show_resize {
            Some(self.resize_card(&t, cx))
        } else {
            None
        };
        let has = self.canvas.is_some();
        let canvas_area = self.canvas_area(&t, cx);
        let side = has.then(|| crate::ui::scroll::scrolls("side-bar", self.side_panel(&t, window, cx)));
        window_root(&t)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|v, ev: &KeyDownEvent, w, cx| v.on_key(ev, w, cx)))
            .child(self.tools_bar(&t, cx))
            .children(has.then(|| self.options_bar(&t, cx)))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .relative()
                    .child(canvas_area)
                    .children(side)
                    .children(overlay.map(|c| div().absolute().top_0().left_0().size_full().flex().items_center().justify_center().bg(with_alpha(t.bg, 0.6)).child(c.shadow_lg()))),
            )
            .children(has.then(|| self.timeline_bar(&t, cx)))
            .children(status_bar(&self.status, false, &t))
    }
}
