//! Animated GIF trimmer: choose start/end frames, optionally change the speed or reverse,
//! and save a new looping GIF.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui::{App, Context, ElementId, RenderImage, Window, div, prelude::*, px};
use image::RgbaImage;

use super::*;
use crate::ui::widgets::*;

/// Refuse GIFs whose decoded frames would need more than this many bytes.
const MAX_DECODED: u64 = 1536 << 20;
/// Browsers show shorter delays as 100 ms; 20 ms is the shortest that plays reliably.
const MIN_DELAY_MS: u32 = 20;

struct GifFrame {
    image: RgbaImage,
    delay_ms: u32,
}

fn decode_gif(bytes: &[u8]) -> anyhow::Result<Vec<GifFrame>> {
    use image::{AnimationDecoder, ImageDecoder};
    let mut dec = image::codecs::gif::GifDecoder::new(std::io::Cursor::new(bytes))?;
    // The logical screen size drives the per-frame compositing buffer: check it before
    // decoding anything so a tiny file cannot claim a 65535×65535 canvas.
    let (w, h) = dec.dimensions();
    if !captare_image::size_ok(w, h) {
        anyhow::bail!(trf!("GIF is too large to edit ({w}×{h})", w, h));
    }
    dec.set_limits(captare_image::encode::limits())?;
    let mut out = Vec::new();
    let mut total: u64 = 0;
    for f in dec.into_frames() {
        let f = f?;
        let (n, d) = f.delay().numer_denom_ms();
        // Browsers show frames with no delay, or 10 ms, for 100 ms.
        let delay_ms = n.checked_div(d).filter(|v| *v > 10).unwrap_or(100);
        let image = f.into_buffer();
        total += image.as_raw().len() as u64;
        if total > MAX_DECODED {
            anyhow::bail!(trf!("GIF is too large to edit ({size} MiB decoded)", size = total >> 20));
        }
        out.push(GifFrame { image, delay_ms });
    }
    if out.is_empty() {
        anyhow::bail!(tr("GIF has no frames"));
    }
    Ok(out)
}

/// Delays of frames `start..=end` after applying `speed` and `reverse`, in output order.
fn plan(delays: &[u32], start: usize, end: usize, speed: f32, reverse: bool) -> Vec<(usize, u32)> {
    if delays.is_empty() {
        return vec![];
    }
    let end = end.min(delays.len() - 1);
    let start = start.min(end);
    let speed = if speed.is_finite() && speed > 0.0 { speed } else { 1.0 };
    let mut v: Vec<(usize, u32)> = (start..=end).map(|i| (i, ((delays[i] as f32 / speed).round() as u32).max(MIN_DELAY_MS))).collect();
    if reverse {
        v.reverse();
    }
    v
}

/// What is kept of every frame, and how large it is saved.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Shape {
    /// Pixels cut off: left, top, right, bottom.
    cut: [u32; 4],
    /// In percent.
    scale: u32,
}

impl Shape {
    const WHOLE: Shape = Shape { cut: [0; 4], scale: 100 };

    /// The part kept of a `w`×`h` frame (x, y, width, height), at least one pixel.
    fn area(self, w: u32, h: u32) -> (u32, u32, u32, u32) {
        let [l, t, r, b] = self.cut;
        let (x, y) = (l.min(w.saturating_sub(1)), t.min(h.saturating_sub(1)));
        (x, y, (w - x).saturating_sub(r).max(1), (h - y).saturating_sub(b).max(1))
    }

    fn size(self, w: u32, h: u32) -> (u32, u32) {
        let (_, _, w, h) = self.area(w, h);
        let k = |n: u32| ((n as f64 * self.scale as f64 / 100.0).round() as u32).max(1);
        (k(w), k(h))
    }

    fn cropped(self, img: &RgbaImage) -> RgbaImage {
        let (x, y, w, h) = self.area(img.width(), img.height());
        image::imageops::crop_imm(img, x, y, w, h).to_image()
    }

    fn apply(self, img: &RgbaImage) -> RgbaImage {
        if self == Shape::WHOLE {
            return img.clone();
        }
        let (w, h) = self.size(img.width(), img.height());
        captare_image::ops::resize(&self.cropped(img), w, h, image::imageops::FilterType::Lanczos3)
    }
}

fn encode_gif(frames: &[GifFrame], order: &[(usize, u32)], shape: Shape) -> anyhow::Result<Vec<u8>> {
    use image::codecs::gif::{GifEncoder, Repeat};
    use image::{Delay, Frame};
    let (w, h) = frames.first().map_or((1, 1), |f| shape.size(f.image.width(), f.image.height()));
    if !captare_image::size_ok(w, h) || w.max(h) > 65_535 {
        anyhow::bail!(trf!("{width} × {height} pixels is too large for a GIF. Choose a smaller scale.", width = w, height = h));
    }
    let mut out = Vec::new();
    {
        let mut enc = GifEncoder::new_with_speed(&mut out, 10);
        enc.set_repeat(Repeat::Infinite)?;
        for &(i, d) in order {
            enc.encode_frame(Frame::from_parts(shape.apply(&frames[i].image), 0, 0, Delay::from_numer_denom_ms(d, 1)))?;
        }
    }
    Ok(out)
}

fn fmt_ms(ms: u64) -> String {
    format!("{}.{:02} s", ms / 1000, (ms % 1000) / 10)
}

pub(super) struct GifTrimmer {
    path: Option<PathBuf>,
    frames: Option<Arc<Vec<GifFrame>>>,
    start: usize,
    end: usize,
    speed: f32,
    reverse: bool,
    shape: Shape,
    previews: [Option<Arc<RenderImage>>; 2],
    preview_gen: u64,
    /// Counts the files opened, to tell a late one from the current one.
    load_gen: u64,
    stale: Stale,
    status: String,
    busy: bool,
}

pub(super) fn open(file: Option<PathBuf>, cx: &mut App) {
    let opts = window_options(tr("Animated GIF Trimmer"), 820.0, 700.0, (600.0, 480.0), cx);
    let res = crate::ui::window::open(cx, opts, |_, cx| {
        cx.new(|cx| {
            let mut v = GifTrimmer::new();
            if let Some(f) = file {
                v.load(f, cx);
                return v;
            }
            v.pick(cx);
            v
        })
    });
    if let Err(e) = res {
        log::error!("cannot open GIF trimmer: {e:#}");
    }
}

impl GifTrimmer {
    fn new() -> Self {
        GifTrimmer {
            path: None,
            frames: None,
            start: 0,
            end: 0,
            speed: 1.0,
            reverse: false,
            shape: Shape::WHOLE,
            previews: [None, None],
            preview_gen: 0,
            load_gen: 0,
            stale: Stale::default(),
            status: String::new(),
            busy: false,
        }
    }

    /// Let go of the GIF shown: the next one takes its place.
    fn begin_load(&mut self, p: PathBuf) -> u64 {
        self.frames = None;
        (self.start, self.end) = (0, 0);
        // The next GIF has other edges.
        self.shape.cut = [0; 4];
        for o in std::mem::take(&mut self.previews) {
            self.stale.push(o);
        }
        self.preview_gen += 1;
        self.status = tr("Decoding…").into();
        self.busy = true;
        self.path = Some(p);
        self.load_gen += 1;
        self.load_gen
    }

    fn pick(&mut self, cx: &mut Context<Self>) {
        pick_file(tr("Open GIF"), crate::ui::dialogs::GIF_FILTER, cx, |v, p, cx| v.load(p, cx), |v, e| v.status = e);
    }

    fn load(&mut self, p: PathBuf, cx: &mut Context<Self>) {
        let generation = self.begin_load(p.clone());
        cx.spawn(async move |this, cx| {
            let r = cx
                .background_spawn(async move {
                    captare_tools::proc::require_file(&p)?;
                    anyhow::ensure!(std::fs::metadata(&p)?.len() <= 256 << 20, tr("GIF file is too large to edit"));
                    let bytes = std::fs::read(&p)?;
                    decode_gif(&bytes)
                })
                .await;
            let _ = this.update(cx, |v, cx| {
                if v.load_gen != generation {
                    return;
                }
                v.busy = false;
                match r {
                    Ok(frames) => {
                        v.status.clear();
                        v.start = 0;
                        v.end = frames.len() - 1;
                        v.frames = Some(Arc::new(frames));
                        v.refresh(cx);
                    }
                    Err(e) => {
                        crate::trail::error("cannot open the GIF", &e);
                        v.status = trf!("Cannot open GIF: {error}", error = format!("{e:#}"))
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(frames) = self.frames.clone() else {
            return;
        };
        self.preview_gen += 1;
        let generation = self.preview_gen;
        let (s, e, shape) = (self.start, self.end, self.shape);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(40)).await;
            if this.update(cx, |v, _| v.preview_gen != generation).unwrap_or(true) {
                return;
            }
            let imgs = cx
                .background_spawn(async move {
                    let r = |i: usize| crate::images::into_render(captare_image::encode::thumbnail(&shape.cropped(&frames[i].image), 480, 360));
                    [r(s), r(e)]
                })
                .await;
            let _ = this.update(cx, |v, cx| {
                if v.preview_gen == generation {
                    let [a, b] = imgs;
                    let old = std::mem::replace(&mut v.previews, [Some(a), Some(b)]);
                    for o in old {
                        v.stale.push(o);
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let Some(frames) = self.frames.clone() else {
            return;
        };
        if self.busy {
            return;
        }
        let delays: Vec<u32> = frames.iter().map(|f| f.delay_ms).collect();
        let order = plan(&delays, self.start, self.end, self.speed, self.reverse);
        let shape = self.shape;
        let name = format!("{}_trimmed.gif", stem_of(self.path.as_ref(), "animation"));
        self.busy = true;
        self.status = tr("Encoding GIF…").into();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let r = cx
                .background_spawn(async move {
                    let bytes = encode_gif(&frames, &order, shape)?;
                    let Some(to) = crate::ui::dialogs::save_file_dialog_as(tr("Save GIF"), &name, "GIF", "gif")? else {
                        return Ok(None);
                    };
                    Ok::<_, anyhow::Error>(Some((to.write(&bytes)?, bytes.len())))
                })
                .await;
            let _ = this.update(cx, |v, cx| {
                v.busy = false;
                v.status = match r {
                    Ok(Some((p, n))) => trf!("Saved {path} ({size})", path = p.display(), size = human_size(n as u64)),
                    Ok(None) => String::new(),
                    Err(e) => {
                        crate::trail::error("cannot save the GIF", &e);
                        trf!("Failed: {error}", error = format!("{e:#}"))
                    }
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// Change how much is cut off one side, in steps of 10 pixels.
    fn cut_row(&self, side: usize, size: (u32, u32), t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let (id, label) = [("cut-l", tr("Cut Off Left (px)")), ("cut-t", tr("Cut Off Top (px)")), ("cut-r", tr("Cut Off Right (px)")), ("cut-b", tr("Cut Off Bottom (px)"))][side];
        let now = self.shape.cut[side];
        let across = if side.is_multiple_of(2) { size.0 } else { size.1 };
        let most = across.saturating_sub(self.shape.cut[(side + 2) % 4] + 1);
        let control = stepper(id, now.to_string(), 64.0, false, t, cx, move |v: &mut GifTrimmer, dir, _, cx| {
            v.shape.cut[side] = if dir < 0 { now.saturating_sub(10) } else { (now + 10).min(most) };
            v.refresh(cx);
            cx.notify();
        });
        row(label, None, control, t)
    }

    fn frame_ctrl(&self, which: usize, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let frames = self.frames.as_ref().map(|f| f.len()).unwrap_or(0);
        let cur = if which == 0 { self.start } else { self.end };
        let at_ms: u64 = self.frames.as_ref().map(|f| f[..cur].iter().map(|f| f.delay_ms as u64).sum()).unwrap_or(0);
        let mut steps = div().flex().flex_wrap().items_center().justify_center().gap_1();
        for (d, lbl) in [(-10i64, "−10"), (-1, "−1"), (1, "+1"), (10, "+10")] {
            steps = steps.child(button(ElementId::Name(format!("f{which}{lbl}").into()), lbl, ButtonKind::Normal, t).on_click(cx.listener(move |v, _, _, cx| {
                let n = v.frames.as_ref().map(|f| f.len()).unwrap_or(0) as i64;
                if n == 0 {
                    return;
                }
                if which == 0 {
                    v.start = (v.start as i64 + d).clamp(0, v.end as i64) as usize;
                } else {
                    v.end = (v.end as i64 + d).clamp(v.start as i64, n - 1) as usize;
                }
                v.refresh(cx);
                cx.notify();
            })));
        }
        let preview = self.previews[which].clone();
        let checker = checker_colors(t);
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .justify_between()
                    .text_sm()
                    .child(div().font_weight(gpui::FontWeight::SEMIBOLD).child(if which == 0 { tr("Start") } else { tr("End") }))
                    .child(div().text_color(t.text_muted).child(trf!("Frame {n} / {total} · {time}", n = cur + 1, total = frames, time = fmt_ms(at_ms)))),
            )
            .child(
                div().h(px(200.0)).rounded_md().border_1().border_color(t.border).overflow_hidden().child(match preview {
                    Some(img) => gpui::canvas(
                        |_, _, _| {},
                        move |b, _, w, _| {
                            let (iw, ih) = render_size(&img);
                            let r = fit(b, iw, ih, true);
                            paint_checker(w, r, 8.0, checker);
                            let _ = w.paint_image(r, r, Default::default(), 0.0, img.clone(), 0, false);
                        },
                    )
                    .size_full()
                    .into_any_element(),
                    None => div().size_full().into_any_element(),
                }),
            )
            .child(steps)
    }
}

impl Render for GifTrimmer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = self.render_root(window, cx);
        crate::ui::csd::frame(root, window, cx)
    }
}

impl GifTrimmer {
    fn render_root(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + gpui::Styled + use<> {
        self.stale.drain(window);
        let t = Theme::get(cx).clone();
        let ent = cx.entity();
        let name = self.path.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| tr("No GIF chosen").into());
        let body = match self.frames.clone() {
            None => div().flex_1().flex().items_center().justify_center().child(muted(if self.busy { tr("Decoding…") } else { tr("Open an animated GIF to trim it") }, &t)),
            Some(frames) => {
                let delays: Vec<u32> = frames.iter().map(|f| f.delay_ms).collect();
                let total: u64 = delays.iter().map(|&d| d as u64).sum();
                let (w, h) = frames[0].image.dimensions();
                let order = plan(&delays, self.start, self.end, self.speed, self.reverse);
                let out_ms: u64 = order.iter().map(|&(_, d)| d as u64).sum();
                let speeds: &[(u32, &'static str)] = &[(25, "0.25×"), (50, "0.5×"), (100, "1×"), (150, "1.5×"), (200, "2×"), (400, "4×")];
                let cur_speed = (self.speed * 100.0).round() as u32;
                let reverse = self.reverse;
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(muted(trn!("{w} × {h} · {n} frame · {duration}", "{w} × {h} · {n} frames · {duration}", frames.len(), w, h, duration = fmt_ms(total)), &t))
                    .child(div().flex().gap_3().child(self.frame_ctrl(0, &t, cx)).child(self.frame_ctrl(1, &t, cx)))
                    .child(
                        card(Some(tr("Output")), &t)
                            .child(row(
                                tr("Speed"),
                                None,
                                segmented(
                                    "speed",
                                    speeds,
                                    &cur_speed,
                                    move |s, cx| {
                                        ent.update(cx, |v, cx| {
                                            v.speed = s as f32 / 100.0;
                                            cx.notify();
                                        })
                                    },
                                    &t,
                                ),
                                &t,
                            ))
                            .child(row(
                                tr("Reverse"),
                                Some(tr("Play the selected frames backwards")),
                                switch("reverse", reverse, &t).on_click(cx.listener(move |v, _, _, cx| {
                                    v.reverse = !reverse;
                                    cx.notify();
                                })),
                                &t,
                            ))
                            .children((0..4).map(|side| self.cut_row(side, (w, h), &t, cx)).collect::<Vec<_>>())
                            .child(row(
                                tr("Scale (%)"),
                                None,
                                stepper("gif-scale", self.shape.scale.to_string(), 64.0, false, &t, cx, |v: &mut GifTrimmer, dir, _, cx| {
                                    v.shape.scale = if dir < 0 { v.shape.scale.saturating_sub(5).max(5) } else { (v.shape.scale + 5).min(400) };
                                    cx.notify();
                                }),
                                &t,
                            ))
                            .child(muted(
                                {
                                    let (out_w, out_h) = self.shape.size(w, h);
                                    format!(
                                        "{out_w} × {out_h} · {}",
                                        trn!("Result: {n} frame · {duration} · loops forever", "Result: {n} frames · {duration} · loops forever", order.len(), duration = fmt_ms(out_ms))
                                    )
                                },
                                &t,
                            )),
                    )
                    .child(div().flex().justify_end().child(button("save", tr("Save Trimmed GIF…"), ButtonKind::Primary, &t).on_click(cx.listener(|v, _, _, cx| v.save(cx)))))
            }
        };
        window_root(&t)
            .child(
                crate::ui::scroll::scrolls("gif-bar", div()
                    .id("gif-body")
                    .flex_1()
                    .min_h_0()
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(icon_text_button("pick", "gif", tr("Open GIF…"), ButtonKind::Normal, &t).on_click(cx.listener(|v, _, _, cx| v.pick(cx))))
                            .child(div().flex_1().min_w_0().truncate().text_sm().text_color(t.text_muted).child(name)),
                    )
                    .child(body)),
            )
            .children(status_bar(&self.status, self.busy, &t))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frames(n: usize) -> Vec<GifFrame> {
        (0..n).map(|i| GifFrame { image: RgbaImage::from_pixel(8, 6, image::Rgba([i as u8 * 40, 0, 0, 255])), delay_ms: 100 + i as u32 * 10 }).collect()
    }

    #[test]
    fn frames_are_cut_and_scaled() {
        let img = RgbaImage::from_fn(40, 20, |x, _| image::Rgba([if x < 10 { 255 } else { 0 }, 0, 0, 255]));
        let s = Shape { cut: [10, 0, 10, 4], scale: 50 };
        assert_eq!((s.area(40, 20), s.size(40, 20)), ((10, 0, 20, 16), (10, 8)));
        let out = s.apply(&img);
        assert_eq!((out.dimensions(), out.get_pixel(0, 0).0), ((10, 8), [0, 0, 0, 255]));
        assert_eq!(Shape { cut: [90, 90, 90, 90], scale: 5 }.size(40, 20), (1, 1));
        assert_eq!(Shape::WHOLE.apply(&img), img);
    }

    #[test]
    fn plan_trims_scales_and_reverses() {
        let d = [100, 110, 120, 130, 140];
        assert_eq!(plan(&d, 1, 3, 1.0, false), vec![(1, 110), (2, 120), (3, 130)]);
        assert_eq!(plan(&d, 1, 3, 2.0, true), vec![(3, 65), (2, 60), (1, 55)]);
        // Out-of-range indices are clamped; tiny delays get the minimum.
        assert_eq!(plan(&d, 9, 99, 100.0, false), vec![(4, MIN_DELAY_MS)]);
        assert!(plan(&[], 0, 0, 1.0, false).is_empty());
    }

    #[test]
    fn a_new_gif_drops_the_one_before() {
        let mut v = GifTrimmer::new();
        let first = v.begin_load("a.gif".into());
        (v.frames, v.start, v.end) = (Some(Arc::new(frames(3))), 1, 2);
        assert_ne!(v.begin_load("b.gif".into()), first);
        assert!(v.frames.is_none() && v.end == 0);
    }

    #[test]
    fn missing_delays_are_read_as_browsers_do() {
        for (stored, shown) in [(0, 100), (10, 100), (20, 20), (110, 110)] {
            let bytes = encode_gif(&frames(2), &[(0, stored), (1, stored)], Shape::WHOLE).unwrap();
            assert_eq!(decode_gif(&bytes).unwrap()[0].delay_ms, shown, "{stored} ms");
        }
    }

    #[test]
    fn trimmed_gif_round_trip() {
        let f = frames(5);
        let order = plan(&f.iter().map(|f| f.delay_ms).collect::<Vec<_>>(), 1, 3, 1.0, true);
        let bytes = encode_gif(&f, &order, Shape::WHOLE).unwrap();
        assert_eq!(&bytes[0..6], b"GIF89a");
        let back = decode_gif(&bytes).unwrap();
        assert_eq!(back.len(), 3);
        assert_eq!(back[0].image.dimensions(), (8, 6));
        assert_eq!(back[0].delay_ms, 130);
        assert_eq!(back[2].delay_ms, 110);
        // Reversed: the first output frame is source frame 3 (red = 120).
        assert!((back[0].image.get_pixel(0, 0)[0] as i32 - 120).abs() <= 8);
        assert!(decode_gif(b"not a gif").is_err());
    }
}
