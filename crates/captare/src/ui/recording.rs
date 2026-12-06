//! Screen recording: region selection, the floating control bar, stop/abort.

use gpui::AppContext as _;
use std::time::{Duration, Instant};

use captare_capture::record::{Recorder, RecordingOptions};
use captare_core::history::EntryKind;
use captare_core::naming::{self, NameContext};
use captare_core::{Rect, fsutil};
use gpui::{AnyWindowHandle, App, Bounds, Context, Global, Window, WindowBounds, WindowKind, WindowOptions, div, point, prelude::*, px, size};

use crate::command::{Reply, Responder};
use crate::state::AppState;
use crate::i18n::tr;
use crate::theme::{Theme, with_alpha};
use crate::ui::overlay::OverlayMode;
use crate::ui::widgets::icon_button;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Region,
    Fullscreen,
    ActiveWindow,
    /// The fixed region from settings (falls back to interactive selection).
    CustomRegion,
    /// The last selected recording/capture region.
    LastRegion,
}

struct RecordingGlobal {
    active: bool,
    bar: Option<AnyWindowHandle>,
    workflow: Option<String>,
    gif: bool,
}
impl Global for RecordingGlobal {}

pub fn is_recording(cx: &App) -> bool {
    cx.try_global::<RecordingGlobal>().is_some_and(|g| g.active)
}

/// A recording is being set up (region selection, countdown, portal dialog).
static STARTING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Clears [`STARTING`] however the start-up task ends.
struct StartingGuard;
impl Drop for StartingGuard {
    fn drop(&mut self) {
        STARTING.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

pub fn start(gif: bool, target: Target, workflow: Option<String>, cx: &mut App) {
    start_with(gif, target, workflow, None, true, cx);
}

/// [`start`] answering `reply` once the recording runs (with its output path), failed
/// or was cancelled. `toggle`: when already recording, stop instead (the hotkey
/// behaviour); otherwise that is an error.
pub fn start_with(gif: bool, target: Target, workflow: Option<String>, reply: Option<Responder>, toggle: bool, cx: &mut App) {
    if is_recording(cx) {
        if !toggle {
            return crate::command::reply(reply, Reply::error("already recording (stop it with `captare record stop`)"));
        }
        // Pressing the record hotkey again stops the recording (ShareX behaviour).
        return stop_with(false, reply, cx);
    }
    // Ignore the action while a capture overlay is open or another recording is starting
    // (a second recorder would replace, and kill, the first).
    if AppState::get(cx).overlay_open || STARTING.swap(true, std::sync::atomic::Ordering::SeqCst) {
        log::debug!("recording not started: an overlay is open or a recording is starting");
        return crate::command::reply(reply, Reply::error("an overlay is open or a recording is starting"));
    }
    cx.spawn(async move |cx| {
        let _starting = StartingGuard;
        let fail = |e: &anyhow::Error, reply: Option<Responder>, cx: &mut gpui::AsyncApp| {
            cx.update(|cx| crate::pipeline::error(tr("Cannot start recording"), e, cx));
            crate::command::reply(reply, Reply::error(format!("{e:#}")));
        };
        let (region, window) = match target {
            Target::Region => {
                let (shots, windows) = match crate::pipeline::grab(cx, true).await {
                    Ok(v) => v,
                    Err(e) => return fail(&e, reply, cx),
                };
                let Some(res) = crate::pipeline::run_overlay(OverlayMode::Select, shots, windows, cx).await else {
                    return crate::command::reply(reply, Reply::cancelled());
                };
                cx.update(|cx| AppState::update_config(cx, |c| c.capture.last_region = Some(res.region.as_array())));
                (Some(res.region), false)
            }
            Target::CustomRegion | Target::LastRegion => {
                let r = cx.update(|cx| {
                    let c = &AppState::get(cx).config.capture;
                    if target == Target::CustomRegion { c.custom_region } else { c.last_region }
                });
                match r {
                    Some(r) => (Some(Rect::from_array(r)), false),
                    None => {
                        let (shots, windows) = match crate::pipeline::grab(cx, true).await {
                            Ok(v) => v,
                            Err(e) => return fail(&e, reply, cx),
                        };
                        let Some(res) = crate::pipeline::run_overlay(OverlayMode::Select, shots, windows, cx).await else {
                            return crate::command::reply(reply, Reply::cancelled());
                        };
                        cx.update(|cx| AppState::update_config(cx, |c| c.capture.last_region = Some(res.region.as_array())));
                        (Some(res.region), false)
                    }
                }
            }
            Target::Fullscreen => (None, false),
            Target::ActiveWindow => (None, true),
        };
        let opts = cx.update(|cx| options(gif, region, window, workflow.as_deref(), cx));
        let opts = match opts {
            Ok(o) => o,
            Err(e) => return fail(&e, reply, cx),
        };
        let output = opts.output.clone();
        let countdown = cx.update(|cx| AppState::config(cx).recording.countdown);
        if countdown > 0 {
            cx.update(|cx| crate::pipeline::notify_text(trf!("Recording starts in {n} s", n = countdown), "", cx));
            cx.background_executor().timer(Duration::from_secs(countdown.min(30) as u64)).await;
        }
        let slot = cx.update(|cx| AppState::get(cx).recorder.clone());
        let watch_slot = slot.clone();
        let started = cx
            .background_spawn(async move {
                let rec = Recorder::start(opts)?;
                *slot.lock().map_err(|_| anyhow::anyhow!("recorder lock poisoned"))? = Some(rec);
                anyhow::Ok(())
            })
            .await;
        match started {
            Ok(()) => cx.update(|cx| {
                captare_tools::sound::play(captare_tools::sound::Sound::RecordStart);
                let bar = open_bar(region, cx);
                cx.set_global(RecordingGlobal { active: true, bar, workflow, gif });
                crate::app::set_tray_recording(true, cx);
                watch(watch_slot, cx);
                crate::command::reply(reply, Reply::data(serde_json::json!({ "file": output })));
            }),
            Err(e) => fail(&e, reply, cx),
        }
    })
    .detach();
}

/// Finish the recording when the recorder ends on its own: the maximum duration was
/// reached, or the pipeline exited (the shared screen went away, an encoder failed).
fn watch(slot: std::sync::Arc<std::sync::Mutex<Option<Recorder>>>, cx: &mut App) {
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(Duration::from_millis(500)).await;
            let running = slot.lock().ok().and_then(|mut s| s.as_mut().map(|r| r.is_running()));
            match running {
                Some(true) => {}
                // Stopped by the user (the slot was emptied) or the lock is poisoned.
                None => break,
                Some(false) => {
                    log::info!("recording ended on its own; finishing it");
                    cx.update(|cx| stop(false, cx));
                    break;
                }
            }
        }
    })
    .detach();
}

fn options(gif: bool, region: Option<Rect>, window: bool, workflow: Option<&str>, cx: &App) -> anyhow::Result<RecordingOptions> {
    let c = AppState::config(cx);
    let r = &c.recording;
    let task = c.task_for(workflow);
    let format = if gif { r.gif_format } else { r.format };
    let ctx = NameContext { auto_increment: c.output.auto_increment, ..Default::default() };
    let name = naming::file_name(&task.filename_template, &ctx);
    let sub = naming::expand(&task.subfolder_template, &ctx);
    let rel = if sub.trim().is_empty() { format!("{name}.{}", format.extension()) } else { format!("{sub}/{name}.{}", format.extension()) };
    let output = fsutil::safe_join(&r.output_dir, &rel)?;
    if let Some(parent) = output.parent() {
        fsutil::ensure_dir(parent, 0o755)?;
    }
    // Never overwrite an existing recording.
    let (output, f) = fsutil::create_unique(&output)?;
    drop(f);
    let _ = std::fs::remove_file(&output);
    Ok(RecordingOptions {
        region,
        monitor: None,
        window,
        format,
        encoder: r.encoder,
        fps: if gif { r.gif_fps } else { r.fps }.clamp(1, 120),
        quality: r.quality.min(51),
        show_cursor: r.show_cursor,
        system_audio: r.record_system_audio && !gif,
        microphone: r.record_microphone && !gif,
        max_duration_secs: r.max_duration,
        output,
    })
}

pub fn stop(abort: bool, cx: &mut App) {
    stop_with(abort, None, cx);
}

/// [`stop`] answering `reply` once the file has been processed (with its path and link).
pub fn stop_with(abort: bool, reply: Option<Responder>, cx: &mut App) {
    if !is_recording(cx) {
        return crate::command::reply(reply, Reply::error("not recording"));
    }
    let Some(g) = cx.try_global::<RecordingGlobal>() else {
        return;
    };
    let bar = g.bar;
    let workflow = g.workflow.clone();
    cx.set_global(RecordingGlobal { active: false, bar: None, workflow: None, gif: false });
    if let Some(h) = bar {
        let _ = h.update(cx, |_, w, _| w.remove_window());
    }
    crate::app::set_tray_recording(false, cx);
    let slot = AppState::get(cx).recorder.clone();
    let task = AppState::config(cx).task_for(workflow.as_deref());
    cx.spawn(async move |cx| {
        let rec = slot.lock().ok().and_then(|mut s| s.take());
        let Some(rec) = rec else {
            return crate::command::reply(reply, Reply::error("the recording already ended"));
        };
        if abort {
            cx.background_spawn(async move { rec.abort() }).await;
            cx.update(|cx| crate::pipeline::notify_text(tr("Recording discarded"), "", cx));
            return crate::command::reply(reply, Reply::ok());
        }
        cx.update(|cx| crate::pipeline::notify_text(tr("Finishing recording…"), "", cx));
        let res = cx.background_spawn(async move { rec.stop() }).await;
        captare_tools::sound::play(captare_tools::sound::Sound::RecordStop);
        match res {
            Ok(path) => {
                let kind = match path.extension().and_then(|e| e.to_str()) {
                    Some("gif" | "apng" | "webp") => EntryKind::Image,
                    _ => EntryKind::Video,
                };
                let out = crate::pipeline::process_file(path, kind, task, cx).await;
                crate::command::reply(reply, out.into_reply());
            }
            Err(e) => {
                cx.update(|cx| crate::pipeline::error(tr("Recording failed"), &e, cx));
                crate::command::reply(reply, Reply::error(format!("{e:#}")));
            }
        }
    })
    .detach();
}

struct Bar {
    started: Instant,
}

impl Render for Bar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx).clone();
        let secs = self.started.elapsed().as_secs();
        let blink = (self.started.elapsed().as_millis() / 600).is_multiple_of(2);
        let _ = window;
        let gif = cx.try_global::<RecordingGlobal>().is_some_and(|g| g.gif);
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
            .map(|d| crate::ui::widgets::ThemeFont::theme_font(d, &t))
            .child(div().size(px(10.0)).rounded_full().bg(if blink { t.danger } else { with_alpha(t.danger, 0.35) }))
            .child(div().min_w_0().truncate().text_sm().font_weight(gpui::FontWeight::MEDIUM).child(format!("{}{:02}:{:02}", if gif { "GIF  " } else { "" }, secs / 60, secs % 60)))
            .child(div().flex_1())
            .child(icon_button("stop", tr("Stop and Save"), &t).on_click(|_, _, cx| stop(false, cx)))
            .child(icon_button("close", tr("Discard"), &t).on_click(|_, _, cx| stop(true, cx)))
    }
}

fn open_bar(region: Option<Rect>, cx: &mut App) -> Option<AnyWindowHandle> {
    let w = 220.0;
    let h = 44.0;
    // Place it at the top centre of the primary display, or just above the region (on
    // the region's monitor: layer surfaces are positioned relative to their output).
    let region_monitor = region.and_then(|r| crate::ui::window::known_layout()?.monitor_at(r.x + r.w / 2, r.y + r.h / 2).cloned());
    let disp = match &region_monitor {
        Some(m) => Some(Bounds::new(point(px(m.logical.x as f32), px(m.logical.y as f32)), size(px(m.logical.w as f32), px(m.logical.h as f32)))),
        None => crate::ui::window::primary_area(cx),
    };
    let display_id = region_monitor.as_ref().and_then(|m| crate::ui::overlay::match_display(&cx.displays(), m));
    let (x, y) = match (region, disp) {
        (Some(r), _) if r.y > 60 => (r.x as f32 + (r.w as f32 - w) / 2.0, r.y as f32 - h - 12.0),
        (Some(r), _) => (r.x as f32 + (r.w as f32 - w) / 2.0, r.bottom() as f32 + 12.0),
        (None, Some(b)) => (f32::from(b.center().x) - w / 2.0, f32::from(b.origin.y) + 12.0),
        _ => (100.0, 12.0),
    };
    // A region filling the monitor's height has no room above or below it: keep the bar
    // on the monitor (inside the region, which is fine: the bar is left out of capture).
    let y = match disp {
        Some(b) => y.clamp(f32::from(b.origin.y) + 4.0, (f32::from(b.origin.y) + f32::from(b.size.height) - h - 4.0).max(f32::from(b.origin.y) + 4.0)),
        None => y,
    };
    // On Wayland compositors without layer-shell (GNOME) the bar is a plain undecorated
    // window placed by the compositor; on X11 an override-redirect popup at (x, y).
    #[allow(unused_mut)]
    let mut kind = WindowKind::PopUp;
    #[cfg(target_os = "linux")]
    if captare_capture::has_layer_shell() {
        use gpui::layer_shell::{Anchor, KeyboardInteractivity, Layer, LayerShellOptions};
        let ox = disp.map(|b| f32::from(b.origin.x)).unwrap_or(0.0);
        let oy = disp.map(|b| f32::from(b.origin.y)).unwrap_or(0.0);
        kind = WindowKind::LayerShell(LayerShellOptions {
            namespace: "captare-recording".into(),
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
        app_id: Some(format!("{}.Recording", captare_core::APP_ID)),
        display_id,
        window_decorations: Some(gpui::WindowDecorations::Client),
        #[cfg(target_os = "linux")]
        linux_window_background: gpui::LinuxWindowBackground::Transparent,
        ..Default::default()
    };
    let started = Instant::now();
    match cx.open_window(opts, move |_, cx| {
        cx.new(|cx| {
            // Repaint twice a second for the timer (no continuous animation frames).
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_millis(500)).await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        break;
                    }
                }
            })
            .detach();
            Bar { started }
        })
    }) {
        Ok(h) => {
            // Keep the bar out of the video (full-screen and window recordings, or a
            // region it overlaps).
            #[cfg(windows)]
            if let Some(hwnd) = h.update(cx, |_, window, _| crate::ui::overlay::win32_handle(window)).ok().flatten() {
                captare_capture::exclude_from_capture(hwnd);
            }
            Some(h.into())
        }
        Err(e) => {
            log::warn!("recording bar unavailable: {e:#}");
            None
        }
    }
}
