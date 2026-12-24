//! Scrolling capture (ShareX's "Scrolling capture"): select an area, then Captare scrolls
//! it (or follows the user's scrolling where it cannot), grabs a frame after each step and
//! stitches them into one tall image. A small bar shows the frame count with Stop and
//! Cancel; the result can be checked before it goes through the after-capture tasks.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use captare_core::Rect;
use futures::channel::oneshot;
use gpui::{App, AsyncApp, Bounds, Context, FocusHandle, KeyDownEvent, RenderImage, Window, WindowBounds, WindowHandle, WindowKind, WindowOptions, canvas, div, point, prelude::*, px, size};
use image::RgbaImage;

use crate::i18n::tr;
use crate::pipeline;
use crate::state::AppState;
use crate::theme::{Theme, with_alpha};
use crate::trail::{self, Task};
use crate::ui::overlay::OverlayMode;
use crate::ui::widgets::*;

/// An area is being selected or scrolled (not while the result is shown or processed).
static RUNNING: AtomicBool = AtomicBool::new(false);
static STOP: AtomicBool = AtomicBool::new(false);
static CANCEL: AtomicBool = AtomicBool::new(false);
static FRAMES: AtomicU32 = AtomicU32::new(0);

/// Clears [`RUNNING`] however the capture ends.
struct RunningGuard;
impl Drop for RunningGuard {
    fn drop(&mut self) {
        RUNNING.store(false, Ordering::SeqCst);
    }
}

/// A scrolling capture is selecting or scrolling its area.
pub fn running() -> bool {
    RUNNING.load(Ordering::SeqCst)
}

/// Start a scrolling capture; while one runs, the same command stops it.
pub fn start(workflow: Option<String>, cx: &mut App) {
    if RUNNING.load(Ordering::SeqCst) {
        log::info!("scrolling capture: asked to stop");
        STOP.store(true, Ordering::SeqCst);
        return;
    }
    if AppState::get(cx).overlay_open {
        log::info!("scrolling capture not started: an overlay is already open");
        return;
    }
    RUNNING.store(true, Ordering::SeqCst);
    STOP.store(false, Ordering::SeqCst);
    CANCEL.store(false, Ordering::SeqCst);
    FRAMES.store(0, Ordering::SeqCst);
    let t = Task::start();
    log::info!("{t}scrolling capture starts{}", trail::workflow(workflow.as_deref()));
    t.spawn(cx, async move |cx| run(workflow, RunningGuard, cx).await).detach();
}

async fn run(workflow: Option<String>, running: RunningGuard, cx: &mut AsyncApp) {
    let t = trail::current();
    let test_region = crate::debug_hooks::value(crate::debug_hooks::SCROLL_REGION).and_then(|v| {
        let n: Vec<i32> = v.split(',').filter_map(|x| x.trim().parse().ok()).collect();
        (n.len() == 4).then(|| Rect::new(n[0], n[1], n[2].max(1), n[3].max(1)))
    });
    let region = match test_region {
        Some(r) => r,
        None => {
            let (shots, windows) = match pipeline::grab(cx, true).await {
                Ok(v) => v,
                Err(e) => return cx.update(|cx| pipeline::error(tr("Capture failed"), &e, cx)),
            };
            let settings = cx.update(|cx| AppState::config(cx).for_workflow(workflow.as_deref()).region);
            let Some(res) = pipeline::run_overlay_with(OverlayMode::Select, shots, windows, settings, cx).await else {
                return;
            };
            res.region
        }
    };
    // The hotkey again while selecting had nothing to stop.
    STOP.store(false, Ordering::SeqCst);
    let task = cx.update(|cx| AppState::config(cx).task_for(workflow.as_deref()));
    let s = cx.update(|cx| AppState::config(cx).with_task(&task).scrolling.clone());
    let mut auto = s.auto_scroll && captare_capture::can_auto_scroll();
    log::info!(
        "{t}scrolling capture of {}×{} at {},{}: {}",
        region.w,
        region.h,
        region.x,
        region.y,
        if auto {
            "scrolled by Captare"
        } else if s.auto_scroll {
            "scrolled by the user (this desktop doesn't let Captare scroll)"
        } else {
            "scrolled by the user (automatic scrolling is off)"
        }
    );
    log::debug!("{t}scroll amount {}, delay {} ms, at most {} frames, to the top first: {}, with {:?}, real wheel: {}", s.scroll_amount, s.scroll_delay_ms, s.max_frames, s.scroll_to_top, s.scroll_with, s.real_wheel);
    let began = std::time::Instant::now();
    let bar = cx.update(|cx| open_bar(region, cx));
    if !auto {
        let_the_user_scroll(cx);
    }
    // Let the overlay go away before the first frame.
    cx.background_executor().timer(Duration::from_millis(250)).await;

    let with = {
        use captare_capture::ScrollMethod as M;
        use captare_core::config::ScrollWith as W;
        match s.scroll_with {
            W::Wheel if s.real_wheel => M::RealWheel,
            W::Wheel => M::Wheel,
            W::ScrollBar => M::ScrollBar,
            W::ArrowDown => M::ArrowDown,
            W::PageDown => M::PageDown,
        }
    };
    let delay = Duration::from_millis(s.scroll_delay_ms.clamp(50, 5000) as u64);
    let max_frames = s.max_frames.clamp(2, 500) as usize;
    let mut frames: Vec<RgbaImage> = Vec::new();
    let mut failed = None;

    if auto && s.scroll_to_top {
        // Up until the content stops moving (a long page needs several big steps).
        let mut last = None;
        for _ in 0..30 {
            if CANCEL.load(Ordering::SeqCst) || STOP.load(Ordering::SeqCst) {
                break;
            }
            if let Err(e) = captare_capture::scroll_area(region, -25, with) {
                log::warn!("{t}scrolling capture: cannot scroll ({e:#}); the user scrolls instead");
                auto = false;
                let_the_user_scroll(cx);
                break;
            }
            cx.background_executor().timer(delay).await;
            match frame(region, cx).await {
                Ok(f) => {
                    if last.as_ref().is_some_and(|l: &RgbaImage| l.as_raw() == f.as_raw()) {
                        break;
                    }
                    last = Some(f);
                }
                Err(e) => {
                    failed = Some(e);
                    break;
                }
            }
        }
    }

    let mut unchanged = 0;
    let mut notches = step_notches(s.scroll_amount, region.h);
    if notches < s.scroll_amount.clamp(1, 20) as i32 {
        log::debug!("{t}scrolling capture: {notches} notches a step for an area {} high", region.h);
    }
    while failed.is_none() && frames.len() < max_frames {
        if CANCEL.load(Ordering::SeqCst) || STOP.load(Ordering::SeqCst) {
            break;
        }
        if !auto {
            cx.background_executor().timer(Duration::from_millis(450)).await;
        }
        let f = match frame(region, cx).await {
            Ok(f) => f,
            Err(e) => {
                failed = Some(e);
                break;
            }
        };
        if frames.last().is_some_and(|l| l.as_raw() == f.as_raw()) {
            unchanged += 1;
            if auto {
                // The end of the content: a step that changed nothing, twice over.
                if unchanged >= 2 {
                    if frames.len() == 1 {
                        // Nothing moved at all: this window ignores scrolling from
                        // outside. Let the user scroll it instead.
                        log::warn!("{t}scrolling capture: nothing moved, the window ignores scrolling from outside; the user scrolls instead");
                        auto = false;
                        unchanged = 0;
                        cx.update(|cx| {
                            pipeline::notify_text(tr("Scrolling capture"), tr("This window does not scroll by itself. Scroll it slowly; capture finishes when it stops moving."), cx)
                        });
                        continue;
                    }
                    break;
                }
            } else if (unchanged >= 4 && frames.len() > 1) || unchanged >= 12 {
                // Done once the user stopped scrolling, or when nothing moved for ~5 s.
                break;
            }
        } else {
            // A step that went past all the frame before showed would leave a gap in the
            // picture: go back and take smaller steps.
            if auto && notches > 1 && frames.last().is_some_and(|l| !captare_image::tools::frames_overlap(l, &f)) {
                let smaller = (notches / 2).max(1);
                log::info!("{t}scrolling capture: a step of {notches} notches left a gap; going back and scrolling {smaller} at a time");
                let redo = captare_capture::scroll_area(region, -notches, with);
                notches = smaller;
                if let Err(e) = redo {
                    log::warn!("{t}scrolling capture: cannot scroll ({e:#}); the user scrolls instead");
                    auto = false;
                    let_the_user_scroll(cx);
                    continue;
                }
                cx.background_executor().timer(delay).await;
                if let Err(e) = captare_capture::scroll_area(region, notches, with) {
                    log::warn!("{t}scrolling capture: cannot scroll ({e:#}); the user scrolls instead");
                    auto = false;
                    let_the_user_scroll(cx);
                    continue;
                }
                cx.background_executor().timer(delay).await;
                continue;
            }
            unchanged = 0;
            frames.push(f);
            FRAMES.store(frames.len() as u32, Ordering::SeqCst);
        }
        if auto {
            if let Err(e) = captare_capture::scroll_area(region, notches, with) {
                log::warn!("{t}scrolling capture: cannot scroll ({e:#}); the user scrolls instead");
                auto = false;
                let_the_user_scroll(cx);
                continue;
            }
            cx.background_executor().timer(delay).await;
        }
    }

    if let Some(bar) = bar {
        let _ = bar.update(cx, |_, window, _| window.remove_window());
    }
    let cancelled = CANCEL.load(Ordering::SeqCst);
    let why = if cancelled {
        "cancelled"
    } else if failed.is_some() {
        "a frame failed"
    } else if STOP.load(Ordering::SeqCst) {
        "stopped by the user"
    } else if frames.len() >= max_frames {
        "the frame limit is reached"
    } else {
        "nothing moves any more"
    };
    log::info!("{t}scrolling capture ends with {} frames after {} ms: {why}", frames.len(), trail::ms(began));
    // From here on the hotkey starts another capture.
    drop(running);
    if cancelled {
        return;
    }
    if let Some(e) = failed {
        let title = if frames.is_empty() { tr("Capture failed") } else { tr("Scrolling capture ended early") };
        cx.update(|cx| pipeline::error(title, &e, cx));
    }
    // After a failed frame, what was captured before it is still good.
    if frames.is_empty() {
        return;
    }
    let (img, cut) = cx.background_spawn(async move { captare_image::tools::stitch_scroll(&frames) }).await;
    if cut {
        cx.update(|cx| pipeline::notify_text(tr("Scrolling capture is too long"), tr("The end did not fit in the picture and was left out."), cx));
    }
    log::debug!("{t}frames joined to {}×{}", img.width(), img.height());
    let img = if s.show_result {
        match cx.update(|cx| result_window(img, cx)).await {
            Ok(Choice::Use(img)) => img,
            Ok(Choice::Edit(img)) => match cx.update(|cx| crate::ui::editor::open(img, crate::ui::editor::EditorMode::Pipeline, cx)).await {
                Ok(crate::ui::editor::Edited::Done(img)) => img,
                Ok(crate::ui::editor::Edited::Copied(doc)) => {
                    if let Err(e) = pipeline::save_copied(*doc, Default::default(), task, cx).await {
                        cx.update(|cx| pipeline::error(tr("Task failed"), &e, cx));
                    }
                    return;
                }
                _ => return log::info!("{t}scrolling capture dropped: the editor was cancelled"),
            },
            _ => return log::info!("{t}scrolling capture dropped: the result window was closed"),
        }
    } else {
        img
    };
    let img = pipeline::at_capture_resolution(img, &task, cx).await;
    if let Err(e) = pipeline::process_image(img, Default::default(), task, cx).await {
        cx.update(|cx| pipeline::error(tr("Task failed"), &e, cx));
    }
}

/// Captare can't scroll the area after all: tell the user to scroll it, as when automatic
/// scrolling is off (they were waiting for it to move by itself).
fn let_the_user_scroll(cx: &mut AsyncApp) {
    cx.update(|cx| pipeline::notify_text(tr("Scrolling capture"), tr("Scroll the content slowly. Capture finishes when it stops moving."), cx));
}

/// The most one wheel notch scrolls in common programs, in logical pixels (three lines of
/// text; a browser's 100 pixels).
const NOTCH: i32 = 100;

/// Wheel notches for each step: the setting, but fewer for an area so short that the
/// setting's step would scroll past everything it shows (a third of it stays, for the
/// frames to be matched).
fn step_notches(amount: u32, region_h: i32) -> i32 {
    let fits = (region_h.max(0) * 2 / 3 / NOTCH).max(1);
    (amount.clamp(1, 20) as i32).min(fits)
}

/// One frame of the area. Never with the cursor: a pointer over the area would make every
/// frame differ and end up in the stitched image.
async fn frame(region: Rect, cx: &mut AsyncApp) -> anyhow::Result<RgbaImage> {
    let (shots, _) = pipeline::grab_with(cx, false, false, Some(false)).await?;
    Ok(cx.background_spawn(async move { captare_capture::stitch(&shots, region) }).await)
}

// ---------------------------------------------------------------------------------------
// The bar

struct Bar;

impl Render for Bar {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx).clone();
        let n = FRAMES.load(Ordering::SeqCst);
        let stopping = STOP.load(Ordering::SeqCst) || CANCEL.load(Ordering::SeqCst);
        let label = if stopping { tr("Finishing…").to_string() } else { trf!("Scrolling capture: {n} frames", n) };
        div()
            .size_full()
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .rounded_full()
            .bg(with_alpha(t.bg, 0.96))
            .border_1()
            .border_color(t.border)
            .text_color(t.text)
            .theme_font(&t)
            .child(div().flex_none().size(px(10.0)).rounded_full().bg(t.accent))
            .child(div().min_w_0().truncate().text_sm().font_weight(gpui::FontWeight::MEDIUM).child(label))
            .child(div().flex_1())
            .child(icon_button("stop", tr("Stop and Keep"), &t).on_click(|_, _, _| STOP.store(true, Ordering::SeqCst)))
            .child(icon_button("close", tr("Cancel"), &t).on_click(|_, _, _| CANCEL.store(true, Ordering::SeqCst)))
    }
}

/// The bar sits just above the area (below it when there is no room), on its monitor,
/// and is left out of the frames.
fn open_bar(region: Rect, cx: &mut App) -> Option<WindowHandle<Bar>> {
    let (w, h) = (300.0, 44.0);
    let monitor = crate::ui::window::known_layout().and_then(|l| l.monitor_at(region.x + region.w / 2, region.y + region.h / 2).cloned());
    let disp = match &monitor {
        Some(m) => Some(crate::ui::window::monitor_area(m)),
        None => crate::ui::window::primary_area(cx),
    };
    let display_id = monitor.as_ref().and_then(|m| crate::ui::overlay::match_display(&cx.displays(), m));
    let (x, y) = crate::ui::recording::bar_position(monitor.as_ref(), region, (w, h));
    let (x, y) = match disp {
        Some(b) => {
            let (bx, by) = (f32::from(b.origin.x), f32::from(b.origin.y));
            let (bw, bh) = (f32::from(b.size.width), f32::from(b.size.height));
            (x.clamp(bx + 4.0, (bx + bw - w - 4.0).max(bx + 4.0)), y.clamp(by + 4.0, (by + bh - h - 4.0).max(by + 4.0)))
        }
        None => (x, y),
    };
    // Linux can't leave the bar out of the frames, and an area too tall for room above or
    // below it gets the bar inside: then every frame shows it (stitched into the image,
    // and frames never look the same, so the end of the page isn't noticed). It goes to a
    // monitor the area isn't on instead, or isn't shown: the hotkey still stops the
    // capture, and it ends by itself at the bottom of the page. (Window units are logical
    // units on Linux.)
    #[cfg(target_os = "linux")]
    let (x, y, disp, display_id) = {
        use crate::ui::recording::{Spot, bar_spot};
        let (mut x, mut y, mut disp, mut display_id) = (x, y, disp, display_id);
        if let Some(layout) = crate::ui::window::known_layout() {
            let bar = Rect::new(x.floor() as i32, y.floor() as i32, w.ceil() as i32, h.ceil() as i32);
            match bar_spot(&layout.monitors, region, bar) {
                Spot::Keep => {}
                Spot::Move(i) => {
                    let m = &layout.monitors[i];
                    let b = crate::ui::window::monitor_area(m);
                    log::info!("the scrolling capture bar goes to {}, which the area isn't on", m.name);
                    (x, y) = (f32::from(b.center().x) - w / 2.0, f32::from(b.origin.y) + 12.0);
                    disp = Some(b);
                    display_id = crate::ui::overlay::match_display(&cx.displays(), m);
                }
                Spot::Hide => {
                    log::info!("no scrolling capture bar: it would be inside the area; the hotkey stops the capture");
                    return None;
                }
            }
        }
        (x, y, disp, display_id)
    };
    #[allow(unused_mut)]
    let mut kind = WindowKind::PopUp;
    #[cfg(target_os = "linux")]
    if captare_capture::has_layer_shell() {
        use gpui::layer_shell::{Anchor, KeyboardInteractivity, Layer, LayerShellOptions};
        let ox = disp.map(|b| f32::from(b.origin.x)).unwrap_or(0.0);
        let oy = disp.map(|b| f32::from(b.origin.y)).unwrap_or(0.0);
        kind = WindowKind::LayerShell(LayerShellOptions {
            namespace: captare_capture::layer_namespace("captare-scrolling"),
            layer: Layer::Overlay,
            anchor: Anchor::TOP | Anchor::LEFT,
            exclusive_zone: None,
            exclusive_edge: None,
            margin: Some((px((y - oy).max(0.0)), px(0.0), px(0.0), px((x - ox).max(0.0)))),
            keyboard_interactivity: KeyboardInteractivity::None,
        });
    }
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(x), px(y)), size(px(w), px(h))))),
        titlebar: None,
        kind,
        focus: false,
        show: true,
        is_movable: true,
        is_resizable: false,
        is_minimizable: false,
        app_id: Some(format!("{}.Scrolling", captare_core::APP_ID)),
        display_id,
        window_decorations: Some(gpui::WindowDecorations::Client),
        // The bar is round: without this its corners are white.
        #[cfg(windows)]
        windows_window_background: gpui::WindowsWindowBackground::Transparent,
        #[cfg(target_os = "linux")]
        linux_window_background: gpui::LinuxWindowBackground::Transparent,
        ..Default::default()
    };
    match cx.open_window(opts, |_, cx| {
        cx.new(|cx| {
            // Repaint four times a second for the frame count.
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_millis(250)).await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        break;
                    }
                }
            })
            .detach();
            Bar
        })
    }) {
        Ok(h) => {
            #[cfg(windows)]
            if let Some(hwnd) = h.update(cx, |_, window, _| crate::ui::overlay::win32_handle(window)).ok().flatten() {
                cx.spawn(async move |_| captare_capture::frameless_window(hwnd)).detach();
                captare_capture::exclude_from_capture(hwnd);
            }
            Some(h)
        }
        Err(e) => {
            log::warn!("scrolling capture bar unavailable: {e:#}");
            None
        }
    }
}

// ---------------------------------------------------------------------------------------
// The result window

enum Choice {
    Use(RgbaImage),
    Edit(RgbaImage),
}

struct ResultView {
    image: Option<RgbaImage>,
    render: Arc<RenderImage>,
    done: Option<oneshot::Sender<Choice>>,
    focus: FocusHandle,
}

impl ResultView {
    fn finish(&mut self, edit: Option<bool>, window: &mut Window) {
        if let (Some(tx), Some(img), Some(edit)) = (self.done.take(), self.image.take(), edit) {
            let _ = tx.send(if edit { Choice::Edit(img) } else { Choice::Use(img) });
        }
        // Dropping the sender (Cancel) resolves the receiver with an error.
        self.done = None;
        window.remove_window();
    }
}

impl Render for ResultView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx).clone();
        let s = self.render.size(0);
        let (w, h) = (s.width.0, s.height.0);
        let img = self.render.clone();
        let root = div()
            .id("scroll-result")
            .track_focus(&self.focus)
            // A key still held from the capture (repeating) is no answer.
            .on_key_down(cx.listener(|v, ev: &KeyDownEvent, w, _| match ev.keystroke.key.as_str() {
                _ if ev.is_held => {}
                "escape" => v.finish(None, w),
                "enter" => v.finish(Some(false), w),
                _ => {}
            }))
            .size_full()
            .flex()
            .flex_col()
            .bg(t.bg)
            .text_color(t.text)
            .theme_font(&t)
            .child(
                // Tall results scroll: shown at the window's width, never enlarged.
                crate::ui::scroll::scrolls("scroll-result-bar", div().id("scroll-result-view").flex_1().min_h_0().p_3().child(
                    canvas(
                        |_, _, _| {},
                        move |b, _, w, _| {
                            let s = img.size(0);
                            let (iw, ih) = (s.width.0 as f32, s.height.0 as f32);
                            if iw <= 0.0 || ih <= 0.0 {
                                return;
                            }
                            let sc = (f32::from(b.size.width) / iw).min(1.0);
                            let r = Bounds::new(point(b.origin.x + (b.size.width - px(iw * sc)) / 2.0, b.origin.y), size(px(iw * sc), px(ih * sc)));
                            let _ = w.paint_image(b, r, Default::default(), 0.0, img.clone(), 0, false);
                        },
                    )
                    .w_full()
                    .h(px(self.shown_height(window))),
                )),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .p_3()
                    .border_t_1()
                    .border_color(t.border)
                    .child(muted(trf!("{w} × {h} px", w, h), &t))
                    .child(div().flex_1())
                    .child(button("sr-cancel", tr("Cancel"), ButtonKind::Normal, &t).on_click(cx.listener(|v, _, w, _| v.finish(None, w))))
                    .child(button("sr-edit", tr("Open in Editor"), ButtonKind::Normal, &t).on_click(cx.listener(|v, _, w, _| v.finish(Some(true), w))))
                    .child(button("sr-done", tr("Continue"), ButtonKind::Primary, &t).on_click(cx.listener(|v, _, w, _| v.finish(Some(false), w)))),
            );
        crate::ui::csd::frame(root, window, cx)
    }
}

impl ResultView {
    /// Height of the preview at the window's content width (24 px of padding).
    fn shown_height(&self, window: &Window) -> f32 {
        let s = self.render.size(0);
        let (iw, ih) = (s.width.0 as f32, s.height.0 as f32);
        if iw <= 0.0 {
            return 0.0;
        }
        let avail = (f32::from(window.viewport_size().width) - 24.0).max(1.0);
        ih * (avail / iw).min(1.0)
    }
}

/// Show the stitched image; resolves with what to do with it, or an error when cancelled.
fn result_window(image: RgbaImage, cx: &mut App) -> oneshot::Receiver<Choice> {
    let (tx, rx) = oneshot::channel();
    // Within the largest texture the GPU takes (a long page can be tens of thousands of
    // pixels tall); the full image goes on unchanged.
    let render = crate::images::to_render(&captare_image::encode::thumbnail(&image, 1600, 16000));
    let opts = crate::ui::window::tool_window_options(tr("Scrolling Capture"), 720.0, 640.0, (420.0, 300.0), cx);
    let res = crate::ui::window::open(cx, opts, move |window, cx| {
        let view = cx.new(|cx| ResultView { image: Some(image), render, done: Some(tx), focus: cx.focus_handle() });
        let fh = view.read(cx).focus.clone();
        fh.focus(window, cx);
        let v2 = view.clone();
        crate::ui::csd::on_close(window, cx, move |_, cx| {
            v2.update(cx, |v, _| v.done = None);
            true
        });
        view
    });
    if let Err(e) = res {
        crate::pipeline::error(tr("Cannot open the Scrolling Capture window"), &e, cx);
    }
    rx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_areas_take_smaller_steps() {
        // Tall: the setting.
        assert_eq!(step_notches(2, 1000), 2);
        assert_eq!(step_notches(5, 1000), 5);
        assert_eq!(step_notches(50, 4000), 20);
        // Short: what keeps a third of the area in both frames, at least one notch.
        assert_eq!(step_notches(5, 300), 2);
        assert_eq!(step_notches(2, 200), 1);
        assert_eq!(step_notches(3, 40), 1);
        assert_eq!(step_notches(0, 1000), 1);
    }
}
