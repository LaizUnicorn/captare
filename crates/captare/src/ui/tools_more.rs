//! More ShareX tools: photo editor, pixel editor, background remover, GIF trimmer,
//! video player, image analysis, remote storage browser, window tools, mouse highlighter.
//!
//! Every tool is its own gpui window. File IO, image processing and subprocesses run on
//! the background executor; inputs come from file dialogs and outputs are only written
//! through a save dialog or as a new, uniquely named file next to the input.

mod bgremove;
mod gif;
mod kwin_tools;
mod network;
mod photo;
mod pixel;
mod video;

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{App, Bounds, Context, MouseButton, MouseDownEvent, MouseMoveEvent, Pixels, RenderImage, Rgba, Window, canvas, div, point, prelude::*, px, size};
use image::RgbaImage;

use crate::i18n::tr;
use crate::theme::Theme;
use crate::ui::widgets::fill;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MoreTool {
    PhotoEditor,
    PixelEditor,
    BackgroundRemover,
    AnimatedGifTrimmer,
    VideoPlayer,
    AnalyzeImage,
    RemoteStorageBrowser,
    BorderlessWindow,
    InspectWindow,
    NetworkMonitor,
    MouseHighlighter,
}

pub fn open(tool: MoreTool, cx: &mut App) {
    open_file(tool, None, cx);
}

/// Open `tool`, with `file` loaded when it is one that works on a file.
pub fn open_file(tool: MoreTool, file: Option<PathBuf>, cx: &mut App) {
    // Debug builds only (empty in release): a file for visual checks without dialogs.
    let file = file.or_else(|| crate::debug_hooks::files().into_iter().next());
    match tool {
        MoreTool::RemoteStorageBrowser => crate::ui::tools_remote::open_remote_browser(cx),
        MoreTool::AnalyzeImage => crate::ui::tools_remote::open_analyze(file, cx),
        MoreTool::PhotoEditor => photo::open(file, cx),
        MoreTool::PixelEditor => pixel::open(file, cx),
        MoreTool::BackgroundRemover => bgremove::open(file, cx),
        MoreTool::AnimatedGifTrimmer => gif::open(file, cx),
        MoreTool::VideoPlayer => video::open(file, cx),
        MoreTool::BorderlessWindow => kwin_tools::open_borderless(cx),
        MoreTool::InspectWindow => kwin_tools::open_inspect(cx),
        MoreTool::NetworkMonitor => network::open(cx),
        MoreTool::MouseHighlighter => kwin_tools::open_mouse_highlighter(cx),
    }
}

/// Photo editor as an after-capture step: resolves to the edited image, or `None` if cancelled.
pub fn photo_editor_for(image: image::RgbaImage, cx: &mut App) -> futures::channel::oneshot::Receiver<crate::ui::editor::Edited> {
    photo::open_pipeline(image, cx)
}

pub use crate::ui::tools_remote::analyze_image;
#[cfg(target_os = "linux")]
pub use kwin_tools::activate_own_window;
pub use kwin_tools::{mark_mouse_while_recording, toggle_active_window};

// ---------------------------------------------------------------------------------------
// Shared helpers.

use crate::ui::dialogs::IMAGE_FILTER;

/// Standard tool window options, centred on the primary display.
use crate::ui::window::tool_window_options as window_options;

/// Ask for one file with the portal dialog on a background thread; `then` runs on the
/// view with the chosen path (nothing happens when the dialog is cancelled).
fn pick_file<V: 'static>(
    title: &'static str,
    filters: &'static [(&'static str, &'static [&'static str])],
    cx: &mut Context<V>,
    then: impl FnOnce(&mut V, PathBuf, &mut Context<V>) + 'static,
    on_err: impl FnOnce(&mut V, String) + 'static,
) {
    cx.spawn(async move |this, cx| {
        let r = cx.background_spawn(async move { crate::ui::dialogs::open_file_dialog(title, false, false, filters) }).await;
        let _ = this.update(cx, |v, cx| {
            match r {
                Ok(files) => {
                    if let Some(f) = files.into_iter().next() {
                        then(v, f, cx);
                    }
                }
                Err(e) => {
                    crate::trail::error("file dialog failed", &e);
                    on_err(v, format!("{e:#}"))
                }
            }
            cx.notify();
        });
    })
    .detach();
}

/// Encode as PNG and ask where to save it. `Ok(None)` when the dialog was cancelled.
fn save_png_dialog(img: &RgbaImage, suggested: &str) -> anyhow::Result<Option<PathBuf>> {
    let png = captare_image::encode::encode_png(img)?;
    let Some(to) = crate::ui::dialogs::save_file_dialog_as(tr("Save Image"), suggested, "PNG", "png")? else {
        return Ok(None);
    };
    to.write(&png).map(Some)
}

fn copy_png(img: &RgbaImage) -> anyhow::Result<()> {
    captare_capture::clipboard::set_image_png(captare_image::encode::encode_png(img)?)
}

/// Ask before edits that were not saved are lost (the editor's question); `discard` runs
/// when the answer is yes. `asking` keeps a second question from opening over the first.
fn ask_discard(asking: &Rc<Cell<bool>>, window: &mut Window, cx: &mut App, discard: impl FnOnce(&mut Window, &mut App) + 'static) {
    if asking.replace(true) {
        return;
    }
    let answer = window.prompt(
        gpui::PromptLevel::Warning,
        tr("Discard your changes?"),
        Some(tr("The edits to this image have not been saved, copied or uploaded.")),
        &[tr("Discard"), tr("Cancel")],
        cx,
    );
    let (asking, handle) = (asking.clone(), window.window_handle());
    cx.spawn(async move |cx| {
        let yes = answer.await.ok() == Some(0);
        asking.set(false);
        if yes {
            let _ = handle.update(cx, |_, window, cx| discard(window, cx));
        }
    })
    .detach();
}

/// `stem` of a path for suggested output names.
fn stem_of(p: Option<&PathBuf>, fallback: &str) -> String {
    p.and_then(|p| p.file_stem()).map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| fallback.to_string())
}

/// Fit an `iw`×`ih` image into `b` (never enlarging unless `grow`).
fn fit(b: Bounds<Pixels>, iw: f32, ih: f32, grow: bool) -> Bounds<Pixels> {
    if iw <= 0.0 || ih <= 0.0 {
        return b;
    }
    let mut s = (f32::from(b.size.width) / iw).min(f32::from(b.size.height) / ih);
    if !grow {
        s = s.min(1.0);
    }
    Bounds::centered_at(b.center(), size(px(iw * s), px(ih * s)))
}

fn checker_colors(t: &Theme) -> (Rgba, Rgba) {
    if t.dark { (gpui::rgb(0x2a2d31), gpui::rgb(0x34383d)) } else { (gpui::rgb(0xe6e6e6), gpui::rgb(0xf8f8f8)) }
}

/// Checkerboard behind transparent content, clipped to `r`.
fn paint_checker(w: &mut Window, r: Bounds<Pixels>, cell: f32, (c1, c2): (Rgba, Rgba)) {
    w.paint_quad(fill(r, c1));
    let (rw, rh) = (f32::from(r.size.width), f32::from(r.size.height));
    let mut y = 0.0;
    let mut row = 0;
    while y < rh {
        let mut x = if row % 2 == 0 { 0.0 } else { cell };
        while x < rw {
            let q = Bounds::new(point(r.origin.x + px(x), r.origin.y + px(y)), size(px(cell), px(cell))).intersect(&r);
            w.paint_quad(fill(q, c2));
            x += cell * 2.0;
        }
        y += cell;
        row += 1;
    }
}

fn render_size(img: &RenderImage) -> (f32, f32) {
    let s = img.size(0);
    (s.width.0 as f32, s.height.0 as f32)
}

/// Collects replaced render images so their atlas textures are freed on the next frame.
#[derive(Default)]
pub(crate) struct Stale(Vec<Arc<RenderImage>>);

impl Stale {
    pub(crate) fn push(&mut self, old: Option<Arc<RenderImage>>) {
        if let Some(o) = old {
            self.0.push(o);
        }
    }
    pub(crate) fn drain(&mut self, window: &mut Window) {
        for img in self.0.drain(..) {
            let _ = window.drop_image(img);
        }
    }
}

/// A horizontal slider. `on_change` receives the new value (snapped to `step`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn slider<V: 'static>(
    id: &str,
    value: f32,
    min: f32,
    max: f32,
    step: f32,
    t: &Theme,
    cx: &mut Context<V>,
    on_change: impl Fn(&mut V, f32, &mut Context<V>) + 'static,
) -> gpui::Stateful<gpui::Div> {
    let track_bounds: Rc<Cell<Bounds<Pixels>>> = Rc::new(Cell::new(Bounds::default()));
    let frac = if max > min { ((value - min) / (max - min)).clamp(0.0, 1.0) } else { 0.0 };
    let on_change = Rc::new(on_change);
    let value_at = {
        let tb = track_bounds.clone();
        move |x: Pixels| {
            let b = tb.get();
            let w = f32::from(b.size.width).max(1.0);
            let f = (f32::from(x - b.origin.x) / w).clamp(0.0, 1.0);
            let v = min + f * (max - min);
            let v = if step > 0.0 { (v / step).round() * step } else { v };
            v.clamp(min, max)
        }
    };
    let (accent, track, knob) = (t.accent, t.border, gpui::rgb(0xffffff));
    let tb = track_bounds.clone();
    let (oc1, va1) = (on_change.clone(), value_at.clone());
    let (oc2, va2) = (on_change, value_at);
    div()
        .id(gpui::ElementId::Name(format!("slider-{id}").into()))
        .h(px(20.0))
        .w_full()
        .min_w(px(80.0))
        .cursor_pointer()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |v, ev: &MouseDownEvent, _, cx| {
                oc1(v, va1(ev.position.x), cx);
                cx.notify();
            }),
        )
        .on_mouse_move(cx.listener(move |v, ev: &MouseMoveEvent, _, cx| {
            if ev.pressed_button == Some(MouseButton::Left) {
                oc2(v, va2(ev.position.x), cx);
                cx.notify();
            }
        }))
        .child(
            canvas(
                move |b, _, _| tb.set(b),
                move |b, _, w, _| {
                    let cy = b.origin.y + b.size.height / 2.0;
                    let track_r = Bounds::new(point(b.origin.x, cy - px(2.0)), size(b.size.width, px(4.0)));
                    w.paint_quad(fill(track_r, track).corner_radii(px(2.0)));
                    let filled = Bounds::new(track_r.origin, size(b.size.width * frac, px(4.0)));
                    w.paint_quad(fill(filled, accent).corner_radii(px(2.0)));
                    let kx = b.origin.x + b.size.width * frac;
                    let k = Bounds::centered_at(point(kx, cy), size(px(14.0), px(14.0)));
                    w.paint_quad(fill(k, knob).corner_radii(px(7.0)).border_widths(px(2.0)).border_color(accent));
                },
            )
            .size_full(),
        )
}

/// Labelled slider row with the formatted value on the right.
#[allow(clippy::too_many_arguments)]
fn slider_row<V: 'static>(
    id: &str,
    label: &'static str,
    value: f32,
    shown: String,
    (min, max, step): (f32, f32, f32),
    t: &Theme,
    cx: &mut Context<V>,
    on_change: impl Fn(&mut V, f32, &mut Context<V>) + 'static,
) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .gap_0p5()
        .py_1()
        .child(div().flex().justify_between().gap_2().text_sm().child(div().min_w_0().truncate().text_color(t.text).child(label)).child(div().flex_none().text_color(t.text_muted).font_family(crate::theme::mono_font()).child(shown)))
        .child(slider(id, value, min, max, step, t, cx, on_change))
}

/// A thin status line at the bottom of a tool window.
fn status_bar(text: &str, busy: bool, t: &Theme) -> Option<gpui::Div> {
    if text.is_empty() {
        return None;
    }
    Some(
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .px_4()
            .py_2()
            .border_t_1()
            .border_color(t.border)
            .text_xs()
            .text_color(t.text_muted)
            .when(busy, |d| d.child(div().flex_none().size(px(8.0)).rounded_full().bg(t.accent)))
            // Wrap (up to three lines) so long paths and errors stay readable in the box.
            .child(div().flex_1().min_w_0().line_clamp(3).child(crate::ui::tools::breakable(text))),
    )
}

/// Root container styled like every other Captare window.
/// Side panel for the image tools.
fn side_panel(t: &Theme, width: f32) -> gpui::Stateful<gpui::Div> {
    div().id("side").w(px(width)).flex_none().h_full().p_3().flex().flex_col().gap_3().bg(t.bg_alt).border_l_1().border_color(t.border)
}
