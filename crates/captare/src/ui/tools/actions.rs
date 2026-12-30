//! One-shot tool actions started from menus and hotkeys (region and screen picks,
//! pinning, QR scanning, auto and scrolling capture, monitor test).

use super::*;
use crate::trail::Task;

#[derive(Clone, Copy, Debug)]
pub enum RegionUse {
    Ocr,
    Ruler,
    Pin,
    Qr,
}

pub fn region_then(u: RegionUse, workflow: Option<String>, cx: &mut App) {
    let t = Task::start();
    if AppState::get(cx).overlay_open {
        return log::warn!("{t}{u:?} not started: a capture overlay is already open");
    }
    log::info!("{t}selecting a region for {u:?}{}", crate::trail::workflow(workflow.as_deref()));
    t.spawn(cx, async move |cx| {
        let (shots, windows) = match pipeline::grab(cx, !matches!(u, RegionUse::Ruler)).await {
            Ok(v) => v,
            Err(e) => return cx.update(|cx| pipeline::error(tr("Capture failed"), &e, cx)),
        };
        let mode = if matches!(u, RegionUse::Ruler) { OverlayMode::Ruler } else { OverlayMode::Select };
        let settings = cx.update(|cx| AppState::config(cx).for_workflow(workflow.as_deref()).region);
        let Some(res) = pipeline::run_overlay_with(mode, shots, windows, settings, cx).await else {
            return;
        };
        let region = res.region;
        let shots = res.shots.clone();
        let img = cx.background_spawn(async move { captare_capture::stitch(&shots, region) }).await;
        let mut task = cx.update(|cx| AppState::config(cx).task_for(workflow.as_deref()));
        task.after_capture = match u {
            RegionUse::Ocr => vec![AfterCaptureTask::PerformOcr],
            RegionUse::Pin => cx.update(|cx| pipeline::only_and_save_for(AfterCaptureTask::PinToScreen, &task, cx)),
            RegionUse::Qr => vec![AfterCaptureTask::ScanQrCode],
            RegionUse::Ruler => return,
        };
        if let Err(e) = pipeline::process_image(img, Default::default(), task, cx).await {
            cx.update(|cx| pipeline::error(tr("Task failed"), &e, cx));
        }
    })
    .detach();
}

/// Overlay color picker; returns the picked RGBA. The mouse pointer is never in the picture:
/// it would be the color picked.
pub async fn pick_screen_color(cx: &mut gpui::AsyncApp) -> Option<[u8; 4]> {
    let (shots, _) = match pipeline::grab_with(cx, false, false, Some(false)).await {
        Ok(v) => v,
        Err(e) => {
            cx.update(|cx| pipeline::error(tr("Capture failed"), &e, cx));
            return None;
        }
    };
    pipeline::run_overlay(OverlayMode::ColorPicker, shots, vec![], cx).await.and_then(|r| r.color)
}

pub fn screen_color_picker(cx: &mut App) {
    cx.spawn(async move |cx| {
        let Some(c) = pick_screen_color(cx).await else {
            return;
        };
        let col = Color { r: c[0], g: c[1], b: c[2], a: 255 };
        let fmt = cx.update(|cx| AppState::config(cx).region.color_format.clone());
        let text = col.format(if fmt.trim().is_empty() { "$hex" } else { &fmt });
        let t2 = text.clone();
        if let Err(e) = cx.background_spawn(async move { captare_capture::clipboard::set_text(t2) }).await {
            return cx.update(|cx| pipeline::error(tr("Cannot copy to the clipboard"), &e, cx));
        }
        cx.update(|cx| {
            pipeline::play_action(cx);
            pipeline::notify_text(trf!("Copied {color}", color = text), format!("{} · {} · {}", col.hex(), col.rgb_string(), col.name()), cx)
        });
    })
    .detach();
}

/// `captare color pick`: pick a color on screen and send it to the CLI (nothing is copied).
pub fn pick_color_reply(reply: Option<crate::command::Responder>, cx: &mut App) {
    use crate::command::Reply;
    if AppState::get(cx).overlay_open {
        log::warn!("color picker not started: a capture overlay is already open");
        return crate::command::reply(reply, Reply::error("a capture overlay is already open"));
    }
    cx.spawn(async move |cx| {
        let r = match pick_screen_color(cx).await {
            None => Reply::cancelled(),
            Some(c) => {
                let col = Color { r: c[0], g: c[1], b: c[2], a: 255 };
                let fmt = cx.update(|cx| AppState::config(cx).region.color_format.clone());
                Reply::data(serde_json::json!({
                    "hex": col.hex(),
                    "rgb": [col.r, col.g, col.b],
                    "name": col.name(),
                    "formatted": col.format(if fmt.trim().is_empty() { "$hex" } else { &fmt }),
                }))
            }
        };
        crate::command::reply(reply, r);
    })
    .detach();
}

pub fn pin_clipboard(cx: &mut App) {
    cx.spawn(async move |cx| {
        let r = cx
            .background_spawn(async {
                match captare_capture::clipboard::get()? {
                    captare_capture::clipboard::ClipboardContent::Image { data, .. } => captare_image::encode::decode(&data),
                    captare_capture::clipboard::ClipboardContent::Files(f) if !f.is_empty() => captare_image::encode::open(&f[0]),
                    _ => anyhow::bail!("the clipboard does not contain an image"),
                }
            })
            .await;
        cx.update(|cx| match r {
            Ok(img) => crate::ui::pin::open(img, None, cx),
            Err(e) => pipeline::error(tr("Cannot pin"), &e, cx),
        });
    })
    .detach();
}

#[derive(Clone, Copy, Debug)]
pub enum ImageUse {
    Edit,
    Effects,
    View,
}

pub fn pick_image_then(u: ImageUse, cx: &mut App) {
    cx.spawn(async move |cx| {
        let r = cx.background_spawn(async { crate::ui::dialogs::open_file_dialog(tr("Open Image"), false, false, IMAGE_FILTER) }).await;
        let path = match r {
            Ok(v) => match v.into_iter().next() {
                Some(p) => p,
                None => return, // cancelled
            },
            Err(e) => return cx.update(|cx| pipeline::error(tr("File dialog failed"), &e, cx)),
        };
        cx.update(|cx| match u {
            ImageUse::Edit => crate::ui::editor::open_file(path, cx),
            ImageUse::View => AppState::get(cx).commands.send(crate::command::Command::PinImage { path }),
            ImageUse::Effects => crate::ui::effects::open(path, cx),
        });
    })
    .detach();
}

pub fn scan_screen_qr(cx: &mut App) {
    cx.spawn(async move |cx| {
        let shots = match pipeline::grab_with(cx, false, false, Some(false)).await {
            Ok((s, _)) => s,
            Err(e) => return cx.update(|cx| pipeline::error(tr("Capture failed"), &e, cx)),
        };
        let codes = cx.background_spawn(async move { shots.iter().flat_map(|s| captare_tools::qr::decode(&s.image)).collect::<Vec<_>>() }).await;
        log::debug!("QR scan: {} code(s) found", codes.len());
        let found = codes.clone();
        cx.update(|cx| {
            if codes.is_empty() {
                pipeline::notify_text(tr("No QR code found on screen"), "", cx);
            } else {
                open_text_result(tr("QR Codes on Screen"), codes.join("\n\n"), cx);
            }
        });
        let config = cx.update(|cx| AppState::config(cx).clone());
        pipeline::keep_found(found, &config.task, &crate::headless::next_name(&config), false, cx).await;
    })
    .detach();
}

/// `None` toggles; `Some(true)` starts (no-op if running); `Some(false)` stops. The captures
/// have the task settings of `workflow`.
pub fn set_auto_capture(want: Option<bool>, workflow: Option<String>, cx: &mut App) {
    let flag = AppState::get(cx).auto_capture_running.clone();
    let running = flag.load(Ordering::SeqCst);
    let start = want.unwrap_or(!running);
    if !start {
        if flag.swap(false, Ordering::SeqCst) {
            log::info!("auto capture stopped");
            pipeline::notify_text(tr("Auto capture stopped"), "", cx);
            cx.refresh_windows();
        }
        return;
    }
    if running {
        return;
    }
    // Each run has its own: one stopped earlier is still asleep and must not go on with this.
    let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    AppState::get_mut(cx).auto_capture_running = flag.clone();
    let ac = AppState::config(cx).auto_capture.clone();
    log::info!("auto capture started: {:?} every {} s, limit {}", ac.kind, ac.interval_secs, ac.repeat_limit);
    pipeline::notify_text(tr("Auto capture started"), trf!("Every {seconds} s · run the action again to stop", seconds = format!("{:.0}", ac.interval_secs)), cx);
    cx.refresh_windows();
    cx.spawn(async move |cx| {
        let mut n = 0u32;
        while flag.load(Ordering::SeqCst) {
            if ac.wait_for_uploads && !crate::ui::progress::idle() {
                cx.background_executor().timer(std::time::Duration::from_secs(1)).await;
                continue;
            }
            cx.update(|cx| pipeline::capture(ac.kind, workflow.clone(), cx));
            n += 1;
            if ac.repeat_limit > 0 && n >= ac.repeat_limit {
                log::info!("auto capture ended after {n} captures");
                flag.store(false, Ordering::SeqCst);
                cx.update(|cx| cx.refresh_windows());
                break;
            }
            let wait = if ac.interval_secs.is_finite() { ac.interval_secs.clamp(1.0, 86_400.0) } else { 5.0 };
            cx.background_executor().timer(std::time::Duration::from_secs_f32(wait)).await;
        }
    })
    .detach();
}

/// Draw the area for `CaptureKind::CustomRegion` on the screen and keep it.
pub fn choose_custom_region(cx: &mut App) {
    cx.spawn(async move |cx| {
        let r = async {
            let (shots, windows) = pipeline::grab(cx, true).await?;
            anyhow::Ok(pipeline::run_overlay(crate::ui::overlay::OverlayMode::Select, shots, windows, cx).await)
        };
        match r.await {
            Ok(Some(sel)) => cx.update(|cx| {
                AppState::update_config(cx, |c| c.capture.custom_region = Some(sel.region.as_array()));
                cx.refresh_windows();
            }),
            Ok(None) => {}
            Err(e) => cx.update(|cx| pipeline::error(tr("Capture failed"), &e, cx)),
        }
    })
    .detach();
}

/// Scrolling capture (see `ui::scroll_capture`).
pub fn scrolling_capture(workflow: Option<String>, cx: &mut App) {
    crate::ui::scroll_capture::start(workflow, cx);
}
