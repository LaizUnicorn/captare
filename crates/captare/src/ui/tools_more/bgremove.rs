//! Background remover: flood-fills the background from the image border with a colour
//! tolerance (optionally feathered / inverted), or runs `rembg` when it is installed.

use std::cell::Cell;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui::{App, Bounds, Context, CursorStyle, MouseButton, MouseDownEvent, Pixels, RenderImage, Window, canvas, div, prelude::*, px};
use image::RgbaImage;

use super::*;
use crate::ui::widgets::*;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Params {
    /// 0-100 (percent of the RGB cube diagonal).
    tolerance: f32,
    /// Edge feather radius in pixels (scaled down for previews).
    feather: u32,
    invert: bool,
    /// Background colour; `None` = estimated from the border.
    color: Option<[u8; 4]>,
}

/// Most common (quantised) colour along the image border, averaged within its bucket.
fn estimate_bg(img: &RgbaImage) -> [u8; 4] {
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return [255, 255, 255, 255];
    }
    let mut buckets: std::collections::HashMap<u32, (u64, [u64; 4])> = std::collections::HashMap::new();
    let mut add = |x: u32, y: u32| {
        let p = img.get_pixel(x, y).0;
        let key = ((p[0] as u32 >> 4) << 12) | ((p[1] as u32 >> 4) << 8) | ((p[2] as u32 >> 4) << 4) | (p[3] as u32 >> 4);
        let e = buckets.entry(key).or_insert((0, [0; 4]));
        e.0 += 1;
        for i in 0..4 {
            e.1[i] += p[i] as u64;
        }
    };
    for x in 0..w {
        add(x, 0);
        add(x, h - 1);
    }
    for y in 0..h {
        add(0, y);
        add(w - 1, y);
    }
    let (n, sum) = buckets.into_values().max_by_key(|(n, _)| *n).unwrap_or((1, [255; 4]));
    [(sum[0] / n) as u8, (sum[1] / n) as u8, (sum[2] / n) as u8, (sum[3] / n) as u8]
}

fn distance(p: [u8; 4], bg: [u8; 4]) -> f32 {
    if p[3] == 0 && bg[3] == 0 {
        return 0.0;
    }
    let d = |i: usize| (p[i] as f32 - bg[i] as f32).powi(2);
    let alpha = (p[3] as f32 - bg[3] as f32).abs() / 255.0 * 100.0;
    ((d(0) + d(1) + d(2)).sqrt() / (3f32.sqrt() * 255.0) * 100.0).max(alpha)
}

/// `true` for background pixels: those connected to the border whose colour is within
/// `tolerance` of `bg` (already transparent pixels always count as background).
fn background_mask(img: &RgbaImage, bg: [u8; 4], tolerance: f32) -> Vec<bool> {
    let (w, h) = (img.width() as usize, img.height() as usize);
    let mut mask = vec![false; w * h];
    if w == 0 || h == 0 {
        return mask;
    }
    let matches = |x: usize, y: usize| {
        let p = img.get_pixel(x as u32, y as u32).0;
        p[3] == 0 || distance(p, bg) <= tolerance
    };
    let mut q = VecDeque::new();
    let seed = |x: usize, y: usize, mask: &mut Vec<bool>, q: &mut VecDeque<(usize, usize)>| {
        if !mask[y * w + x] && matches(x, y) {
            mask[y * w + x] = true;
            q.push_back((x, y));
        }
    };
    for x in 0..w {
        seed(x, 0, &mut mask, &mut q);
        seed(x, h - 1, &mut mask, &mut q);
    }
    for y in 0..h {
        seed(0, y, &mut mask, &mut q);
        seed(w - 1, y, &mut mask, &mut q);
    }
    while let Some((x, y)) = q.pop_front() {
        let mut visit = |nx: usize, ny: usize| {
            let i = ny * w + nx;
            if !mask[i] && matches(nx, ny) {
                mask[i] = true;
                q.push_back((nx, ny));
            }
        };
        if x > 0 {
            visit(x - 1, y);
        }
        if x + 1 < w {
            visit(x + 1, y);
        }
        if y > 0 {
            visit(x, y - 1);
        }
        if y + 1 < h {
            visit(x, y + 1);
        }
    }
    mask
}

/// Separable box blur of an 8-bit mask.
fn blur_mask(m: &[u8], w: usize, h: usize, r: usize) -> Vec<u8> {
    if r == 0 {
        return m.to_vec();
    }
    let pass = |src: &[u8], horizontal: bool| -> Vec<u8> {
        let mut out = vec![0u8; src.len()];
        let (len, lines) = if horizontal { (w, h) } else { (h, w) };
        let idx = |line: usize, i: usize| {
            if horizontal { line * w + i } else { i * w + line }
        };
        for line in 0..lines {
            let mut acc: u32 = 0;
            let mut cnt: u32 = 0;
            for i in 0..=r.min(len - 1) {
                acc += src[idx(line, i)] as u32;
                cnt += 1;
            }
            for i in 0..len {
                out[idx(line, i)] = (acc / cnt.max(1)) as u8;
                if i + r + 1 < len {
                    acc += src[idx(line, i + r + 1)] as u32;
                    cnt += 1;
                }
                if i >= r {
                    acc -= src[idx(line, i - r)] as u32;
                    cnt -= 1;
                }
            }
        }
        out
    };
    let a = pass(m, true);
    pass(&a, false)
}

fn remove_background(img: &RgbaImage, p: &Params) -> RgbaImage {
    let (w, h) = (img.width() as usize, img.height() as usize);
    let bg = p.color.unwrap_or_else(|| estimate_bg(img));
    let mask = background_mask(img, bg, p.tolerance);
    // 255 = keep, 0 = remove.
    let mut keep: Vec<u8> = mask.iter().map(|&b| if b != p.invert { 0 } else { 255 }).collect();
    if p.feather > 0 && w > 0 && h > 0 {
        let blurred = blur_mask(&keep, w, h, p.feather as usize);
        // Only soften kept pixels; removed ones stay fully transparent.
        for (k, b) in keep.iter_mut().zip(blurred) {
            if *k > 0 {
                *k = b;
            }
        }
    }
    let mut out = img.clone();
    for (px, k) in out.pixels_mut().zip(keep) {
        px.0[3] = ((px.0[3] as u16 * k as u16) / 255) as u8;
    }
    clear_removed(&mut out);
    out
}

/// Take the colour out of fully transparent pixels: programs that ignore the alpha channel
/// would show the removed background again.
fn clear_removed(img: &mut RgbaImage) {
    for px in img.pixels_mut().filter(|p| p[3] == 0) {
        px.0 = [0; 4];
    }
}

/// Run `rembg i <in> <out>` in a private scratch directory.
fn run_rembg(img: &RgbaImage, cancel: &AtomicBool) -> anyhow::Result<RgbaImage> {
    let exe = captare_tools::proc::find_executable("rembg").ok_or_else(|| anyhow::anyhow!(tr("rembg is not installed")))?;
    let dir = captare_tools::proc::private_scratch_dir()?;
    let result = (|| {
        let input = dir.join("input.png");
        let output = dir.join("output.png");
        captare_core::fsutil::atomic_write(&input, &captare_image::encode::encode_png(img)?, 0o600)?;
        let mut c = captare_tools::proc::tool_command(exe);
        c.arg("i").arg(&input).arg(&output);
        let out = captare_tools::proc::run(c, None, Duration::from_secs(900), Some(cancel), None)?;
        if !out.status.success() {
            anyhow::bail!(trf!("rembg failed: {error}", error = out.stderr_tail()));
        }
        let mut img = captare_image::encode::open(&output)?;
        clear_removed(&mut img);
        Ok(img)
    })();
    let _ = std::fs::remove_dir_all(&dir);
    result
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Flood,
    Ai,
}

pub(super) struct BgRemover {
    path: Option<PathBuf>,
    source: Option<Arc<RgbaImage>>,
    base: Option<Arc<RgbaImage>>,
    params: Params,
    mode: Mode,
    rembg: bool,
    ai_result: Option<Arc<RgbaImage>>,
    /// Cancels the running AI job.
    ai_job: Option<Arc<AtomicBool>>,
    /// Counts the pictures opened, to tell a late one from the current one.
    load_gen: u64,
    picking: bool,
    preview: Option<Arc<RenderImage>>,
    preview_gen: u64,
    stale: Stale,
    img_rect: Rc<Cell<Bounds<Pixels>>>,
    status: String,
    busy: bool,
}

pub(super) fn open(file: Option<PathBuf>, cx: &mut App) {
    let opts = window_options(tr("Background Remover"), 1040.0, 700.0, (720.0, 480.0), cx);
    let res = crate::ui::window::open(cx, opts, |_, cx| {
        cx.new(|cx| {
            let mut v = BgRemover::new(captare_tools::proc::has("rembg"));
            if let Some(f) = file {
                v.load(f, cx);
                return v;
            }
            v.pick(cx);
            v
        })
    });
    if let Err(e) = res {
        log::error!("cannot open background remover: {e:#}");
    }
}

impl Drop for BgRemover {
    fn drop(&mut self) {
        self.cancel_ai();
    }
}

impl BgRemover {
    fn new(rembg: bool) -> Self {
        BgRemover {
            path: None,
            source: None,
            base: None,
            params: Params { tolerance: 12.0, feather: 1, invert: false, color: None },
            mode: Mode::Flood,
            rembg,
            ai_result: None,
            ai_job: None,
            load_gen: 0,
            picking: false,
            preview: None,
            preview_gen: 0,
            stale: Stale::default(),
            img_rect: Rc::new(Cell::new(Bounds::default())),
            status: String::new(),
            busy: false,
        }
    }

    fn cancel_ai(&mut self) -> bool {
        self.ai_job.take().map(|c| c.store(true, Ordering::Relaxed)).is_some()
    }

    /// Back to Flood Fill: an AI run that is still going is given up, or Save, Copy and Pin
    /// would wait for it.
    fn use_flood(&mut self) {
        self.mode = Mode::Flood;
        if self.cancel_ai() {
            self.busy = false;
            self.status.clear();
        }
    }

    /// Let go of the picture shown and what was made from it: the next one takes its place.
    fn begin_load(&mut self, p: PathBuf) -> u64 {
        if self.cancel_ai() {
            self.busy = false;
        }
        (self.source, self.base, self.ai_result) = (None, None, None);
        self.mode = Mode::Flood;
        // The background colour picked on the last picture is not this one's: back to Auto.
        self.params.color = None;
        self.stale.push(self.preview.take());
        self.preview_gen += 1;
        self.status = tr("Loading…").into();
        self.path = Some(p);
        self.load_gen += 1;
        self.load_gen
    }

    /// Whether the AI job that ended is the current picture's.
    fn ai_ended(&mut self, job: &Arc<AtomicBool>) -> bool {
        let current = self.ai_job.as_ref().is_some_and(|c| Arc::ptr_eq(c, job));
        if current {
            self.ai_job = None;
            self.busy = false;
        }
        current
    }

    fn pick(&mut self, cx: &mut Context<Self>) {
        pick_file(tr("Open Image"), IMAGE_FILTER, cx, |v, p, cx| v.load(p, cx), |v, e| v.status = e);
    }

    fn load(&mut self, p: PathBuf, cx: &mut Context<Self>) {
        let generation = self.begin_load(p.clone());
        cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async move { captare_image::encode::open(&p).map(|img| (captare_image::encode::thumbnail(&img, 900, 700), img)) }).await;
            let _ = this.update(cx, |v, cx| {
                if v.load_gen != generation {
                    return;
                }
                match r {
                    Ok((base, img)) => {
                        v.status.clear();
                        v.source = Some(Arc::new(img));
                        v.base = Some(Arc::new(base));
                        v.refresh(cx);
                    }
                    Err(e) => {
                        crate::trail::error("background removal: cannot open the image", &e);
                        v.status = trf!("Cannot open image: {error}", error = format!("{e:#}"))
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn preview_params(&self) -> Params {
        // Scale the feather radius to the preview size so it looks like the final output.
        let k = match (&self.source, &self.base) {
            (Some(s), Some(b)) if s.width() > 0 => b.width() as f32 / s.width() as f32,
            _ => 1.0,
        };
        Params { feather: (self.params.feather as f32 * k).round() as u32, ..self.params }
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.preview_gen += 1;
        let generation = self.preview_gen;
        let job: Box<dyn FnOnce() -> RgbaImage + Send> = match self.mode {
            Mode::Ai => {
                let Some(r) = self.ai_result.clone() else {
                    return;
                };
                Box::new(move || captare_image::encode::thumbnail(&r, 900, 700))
            }
            Mode::Flood => {
                let Some(base) = self.base.clone() else {
                    return;
                };
                let p = self.preview_params();
                Box::new(move || remove_background(&base, &p))
            }
        };
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(60)).await;
            if this.update(cx, |v, _| v.preview_gen != generation).unwrap_or(true) {
                return;
            }
            let img = cx.background_spawn(async move { crate::images::into_render(job()) }).await;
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

    fn run_ai(&mut self, cx: &mut Context<Self>) {
        let Some(src) = self.source.clone() else {
            return;
        };
        if self.busy {
            return;
        }
        self.mode = Mode::Ai;
        if self.ai_result.is_some() {
            self.refresh(cx);
            return;
        }
        self.busy = true;
        self.status = tr("Running rembg (the first run downloads its model)…").into();
        let job = Arc::new(AtomicBool::new(false));
        self.ai_job = Some(job.clone());
        cx.spawn(async move |this, cx| {
            let cancel = job.clone();
            let r = cx.background_spawn(async move { run_rembg(&src, &cancel) }).await;
            let _ = this.update(cx, |v, cx| {
                if !v.ai_ended(&job) {
                    return;
                }
                match r {
                    Ok(img) => {
                        v.status = tr("AI background removal done").into();
                        v.ai_result = Some(Arc::new(img));
                        v.refresh(cx);
                    }
                    Err(e) => {
                        crate::trail::error("background removal: rembg failed", &e);
                        v.status = trf!("rembg failed: {error}", error = format!("{e:#}"));
                        v.mode = Mode::Flood;
                        v.refresh(cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Full-resolution result on a background thread, then `then` on the view.
    fn with_result(&mut self, cx: &mut Context<Self>, then: impl FnOnce(&mut Self, RgbaImage, &mut Context<Self>) + 'static) {
        if self.busy {
            return;
        }
        let job: Box<dyn FnOnce() -> RgbaImage + Send> = match (self.mode, self.ai_result.clone(), self.source.clone()) {
            (Mode::Ai, Some(r), _) => Box::new(move || (*r).clone()),
            (_, _, Some(src)) => {
                let p = self.params;
                Box::new(move || remove_background(&src, &p))
            }
            _ => return,
        };
        self.busy = true;
        self.status = tr("Rendering…").into();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let img = cx.background_spawn(async move { job() }).await;
            let _ = this.update(cx, |v, cx| {
                v.busy = false;
                v.status.clear();
                then(v, img, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn background_io(&mut self, img: RgbaImage, cx: &mut Context<Self>, work: impl FnOnce(RgbaImage) -> anyhow::Result<String> + Send + 'static) {
        cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async move { work(img) }).await;
            let _ = this.update(cx, |v, cx| {
                v.status = r.unwrap_or_else(|e| {
                    crate::trail::error("background removal: cannot write the image", &e);
                    trf!("Failed: {error}", error = format!("{e:#}"))
                });
                cx.notify();
            });
        })
        .detach();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let name = format!("{}_nobg.png", stem_of(self.path.as_ref(), "image"));
        self.with_result(cx, move |v, img, cx| {
            v.background_io(img, cx, move |img| Ok(save_png_dialog(&img, &name)?.map(|p| trf!("Saved {path}", path = p.display())).unwrap_or_default()))
        });
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        self.with_result(cx, |v, img, cx| v.background_io(img, cx, |img| copy_png(&img).map(|_| tr("Copied to clipboard").to_string())));
    }

    fn pin(&mut self, cx: &mut Context<Self>) {
        self.with_result(cx, |_, img, cx| crate::ui::pin::open(img, None, cx));
    }

    fn pick_color_at(&mut self, ev: &MouseDownEvent, cx: &mut Context<Self>) {
        let Some(src) = self.source.clone() else {
            return;
        };
        let r = self.img_rect.get();
        let (rw, rh) = (f32::from(r.size.width), f32::from(r.size.height));
        if rw <= 0.0 || rh <= 0.0 {
            return;
        }
        let fx = f32::from(ev.position.x - r.origin.x) / rw;
        let fy = f32::from(ev.position.y - r.origin.y) / rh;
        if !(0.0..1.0).contains(&fx) || !(0.0..1.0).contains(&fy) {
            return;
        }
        let x = ((fx * src.width() as f32) as u32).min(src.width() - 1);
        let y = ((fy * src.height() as f32) as u32).min(src.height() - 1);
        self.params.color = Some(src.get_pixel(x, y).0);
        self.picking = false;
        self.use_flood();
        self.refresh(cx);
        cx.notify();
    }

    fn set(&mut self, f: impl FnOnce(&mut Params), cx: &mut Context<Self>) {
        f(&mut self.params);
        self.use_flood();
        self.refresh(cx);
        cx.notify();
    }

    fn side(&self, t: &Theme, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let ent = cx.entity();
        let p = self.params;
        let has = self.source.is_some();
        let color = p.color.or_else(|| self.base.as_ref().map(|b| estimate_bg(b)));
        let swatch = color.map(|c| gpui::Rgba::new(c[0] as f32 / 255.0, c[1] as f32 / 255.0, c[2] as f32 / 255.0, 1.0));
        let mode_opts: Vec<(Mode, &'static str)> = if self.rembg { vec![(Mode::Flood, tr("Flood Fill")), (Mode::Ai, tr("AI (rembg)"))] } else { vec![(Mode::Flood, tr("Flood Fill"))] };
        side_panel(t, 300.0).child(icon_text_button("open", "folder", tr("Open Image…"), ButtonKind::Normal, t).on_click(cx.listener(|v, _, _, cx| v.pick(cx)))).when(has, |d| {
            d.child(
                card(Some(tr("Method")), t)
                    .child(segmented(
                        "mode",
                        &mode_opts,
                        &self.mode,
                        move |m, cx| {
                            ent.update(cx, |v, cx| {
                                match m {
                                    Mode::Ai => v.run_ai(cx),
                                    Mode::Flood => {
                                        v.use_flood();
                                        v.refresh(cx);
                                    }
                                }
                                cx.notify();
                            })
                        },
                        t,
                    ))
                    .when(!self.rembg, |d| d.child(muted(tr("Install rembg for AI-based removal."), t))),
            )
            .when(self.mode == Mode::Flood, |d| {
                d.child(
                    card(Some(tr("Flood Fill From Edges")), t)
                        .child(slider_row("tol", tr("Tolerance"), p.tolerance, format!("{:.0}%", p.tolerance), (0.0, 100.0, 1.0), t, cx, |v: &mut BgRemover, n, cx| {
                            v.set(|p| p.tolerance = n, cx)
                        }))
                        .child(slider_row("feather", tr("Edge Feather"), p.feather as f32, format!("{} px", p.feather), (0.0, 12.0, 1.0), t, cx, |v: &mut BgRemover, n, cx| {
                            v.set(|p| p.feather = n as u32, cx)
                        }))
                        .child(row(
                            tr("Invert (Keep Background)"),
                            None,
                            switch("invert", p.invert, t).on_click(cx.listener(move |v, _, _, cx| v.set(|p| p.invert = !p.invert, cx))),
                            t,
                        ))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap_2()
                                .py_1()
                                .child(div().size(px(24.0)).rounded_md().border_1().border_color(t.border).when_some(swatch, |d, c| d.bg(c)))
                                .child(div().text_sm().child(if p.color.is_some() { tr("Background Color") } else { tr("Background (Auto)") }))
                                .child(div().flex_1())
                                .child(tool_button("color", tr("Pick background color from the image"), self.picking, t).on_click(cx.listener(|v, _, _, cx| {
                                    v.picking = !v.picking;
                                    cx.notify();
                                })))
                                .when(p.color.is_some(), |d| {
                                    d.child(button("auto-bg", tr("Auto"), ButtonKind::Ghost, t).on_click(cx.listener(|v, _, _, cx| v.set(|p| p.color = None, cx))))
                                }),
                        ),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(icon_text_button("pin", "pin", tr("Pin"), ButtonKind::Normal, t).on_click(cx.listener(|v, _, _, cx| v.pin(cx))))
                    .child(icon_text_button("copy", "copy", tr("Copy"), ButtonKind::Normal, t).on_click(cx.listener(|v, _, _, cx| v.copy(cx))))
                    .child(icon_text_button("save", "save", tr("Save PNG…"), ButtonKind::Primary, t).on_click(cx.listener(|v, _, _, cx| v.save(cx)))),
            )
        })
    }
}

impl Render for BgRemover {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = self.render_root(window, cx);
        crate::ui::csd::frame(root, window, cx)
    }
}

impl BgRemover {
    fn render_root(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + gpui::Styled + use<> {
        self.stale.drain(window);
        let t = Theme::get(cx).clone();
        let checker = checker_colors(&t);
        let rect_cell = self.img_rect.clone();
        let img = self.preview.clone();
        let picking = self.picking;
        let preview = div()
            .id("bg-preview")
            .flex_1()
            .min_w_0()
            .h_full()
            .p_3()
            .when(picking, |d| d.cursor(CursorStyle::Crosshair))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|v, ev: &MouseDownEvent, _, cx| {
                    if v.picking {
                        v.pick_color_at(ev, cx);
                    }
                }),
            )
            .child(match img {
                Some(img) => canvas(
                    |_, _, _| {},
                    move |b, _, w, _| {
                        let (iw, ih) = render_size(&img);
                        let r = fit(b, iw, ih, true);
                        rect_cell.set(r);
                        paint_checker(w, r, 10.0, checker);
                        let _ = w.paint_image(r, r, Default::default(), 0.0, img.clone(), 0, false);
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
                    .child(if self.source.is_some() { tr("Working…") } else { tr("Open an image to remove its background") })
                    .into_any_element(),
            });
        window_root(&t).child(div().flex_1().min_h_0().flex().child(preview).child(crate::ui::scroll::scrolls("side-bar", self.side(&t, cx)))).children(status_bar(&self.status, self.busy, &t))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> RgbaImage {
        // White background with a red square, plus an enclosed white "hole" inside it.
        let mut img = RgbaImage::from_pixel(20, 20, image::Rgba([255, 255, 255, 255]));
        for y in 5..15 {
            for x in 5..15 {
                img.put_pixel(x, y, image::Rgba([220, 20, 20, 255]));
            }
        }
        img.put_pixel(10, 10, image::Rgba([255, 255, 255, 255]));
        // Slight noise in the background within tolerance.
        img.put_pixel(1, 1, image::Rgba([250, 252, 255, 255]));
        img
    }

    #[test]
    fn flood_removes_only_connected_background() {
        let img = sample();
        assert_eq!(estimate_bg(&img), [255, 255, 255, 255]);
        let out = remove_background(&img, &Params { tolerance: 10.0, feather: 0, invert: false, color: None });
        assert_eq!(out.get_pixel(0, 0)[3], 0);
        assert_eq!(out.get_pixel(1, 1)[3], 0, "near-white noise is within tolerance");
        assert_eq!(out.get_pixel(7, 7)[3], 255, "subject is kept");
        assert_eq!(out.get_pixel(10, 10)[3], 255, "enclosed hole is not connected to the border");
        // Invert keeps only the background.
        let inv = remove_background(&img, &Params { tolerance: 10.0, feather: 0, invert: true, color: None });
        assert_eq!(inv.get_pixel(0, 0)[3], 255);
        assert_eq!(inv.get_pixel(7, 7)[3], 0);
        // Zero tolerance with an explicit colour leaves the noisy pixel.
        let strict = remove_background(&img, &Params { tolerance: 0.0, feather: 0, invert: false, color: Some([255, 255, 255, 255]) });
        assert_eq!(strict.get_pixel(1, 1)[3], 255);
    }

    #[test]
    fn a_new_picture_drops_the_one_before() {
        let mut v = BgRemover::new(true);
        let first = v.begin_load("a.png".into());
        (v.source, v.base, v.ai_result) = (Some(Arc::new(sample())), Some(Arc::new(sample())), Some(Arc::new(sample())));
        let job = Arc::new(AtomicBool::new(false));
        (v.ai_job, v.busy, v.mode) = (Some(job.clone()), true, Mode::Ai);
        assert!(v.begin_load("b.png".into()) != first, "a late load of the first is told apart");
        assert!(v.source.is_none() && v.base.is_none() && v.ai_result.is_none() && !v.busy);
        assert!(job.load(Ordering::Relaxed), "its AI job is stopped");
        assert!(!v.ai_ended(&job), "and what that still gives is not used");
        let next = Arc::new(AtomicBool::new(false));
        (v.ai_job, v.busy) = (Some(next.clone()), true);
        assert!(!v.ai_ended(&job) && v.busy);
        assert!(v.ai_ended(&next) && !v.busy);
    }

    #[test]
    fn removed_pixels_keep_no_colour() {
        let out = remove_background(&sample(), &Params { tolerance: 10.0, feather: 2, invert: false, color: None });
        let back = captare_image::encode::decode(&captare_image::encode::encode_png(&out).unwrap()).unwrap();
        assert_eq!(back.get_pixel(0, 0).0, [0, 0, 0, 0]);
        assert!(back.pixels().all(|p| p[3] != 0 || p.0 == [0; 4]));
        assert_eq!(back.get_pixel(9, 9).0, [220, 20, 20, 255]);
    }

    #[test]
    fn feather_softens_edges_only_inside() {
        let img = sample();
        let out = remove_background(&img, &Params { tolerance: 10.0, feather: 2, invert: false, color: None });
        assert_eq!(out.get_pixel(0, 0)[3], 0, "removed pixels stay transparent");
        let edge = out.get_pixel(5, 9)[3];
        assert!(edge > 0 && edge < 255, "edge alpha {edge}");
        assert_eq!(out.get_pixel(9, 9)[3], 255, "interior stays opaque");
    }

    #[test]
    fn blur_mask_preserves_constant() {
        let m = vec![200u8; 30];
        assert_eq!(blur_mask(&m, 6, 5, 2), m);
        assert_eq!(blur_mask(&[], 0, 0, 0), Vec::<u8>::new());
    }
}
