//! One-shot tool actions started from menus and hotkeys (region and screen picks,
//! pinning, QR scanning, auto and scrolling capture, monitor test).

use super::*;

#[derive(Clone, Copy, Debug)]
pub enum RegionUse {
    Ocr,
    Ruler,
    Pin,
    Qr,
}

pub fn region_then(u: RegionUse, workflow: Option<String>, cx: &mut App) {
    if AppState::get(cx).overlay_open {
        return;
    }
    cx.spawn(async move |cx| {
        let (shots, windows) = match pipeline::grab(cx, !matches!(u, RegionUse::Ruler)).await {
            Ok(v) => v,
            Err(e) => return cx.update(|cx| pipeline::error(tr("Capture failed"), &e, cx)),
        };
        let mode = if matches!(u, RegionUse::Ruler) { OverlayMode::Ruler } else { OverlayMode::Select };
        let Some(res) = pipeline::run_overlay(mode, shots, windows, cx).await else {
            return;
        };
        let region = res.region;
        let shots = res.shots.clone();
        let img = cx.background_spawn(async move { captare_capture::stitch(&shots, region) }).await;
        let mut task = cx.update(|cx| AppState::config(cx).task_for(workflow.as_deref()));
        task.after_capture = match u {
            RegionUse::Ocr => vec![AfterCaptureTask::PerformOcr],
            RegionUse::Pin => vec![AfterCaptureTask::PinToScreen],
            RegionUse::Qr => vec![AfterCaptureTask::ScanQrCode],
            RegionUse::Ruler => return,
        };
        if let Err(e) = pipeline::process_image(img, Default::default(), task, cx).await {
            cx.update(|cx| pipeline::error(tr("Task failed"), &e, cx));
        }
    })
    .detach();
}

/// Overlay color picker; returns the picked RGBA.
pub async fn pick_screen_color(cx: &mut gpui::AsyncApp) -> Option<[u8; 4]> {
    let (shots, _) = match pipeline::grab(cx, false).await {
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
        cx.background_spawn(async move { captare_capture::clipboard::set_text(t2) }).await.ok();
        cx.update(|cx| pipeline::notify_text(trf!("Copied {color}", color = text), format!("{} · {} · {}", col.hex(), col.rgb_string(), col.name()), cx));
    })
    .detach();
}

/// `captare color pick`: pick a color on screen and send it to the CLI (nothing is copied).
pub fn pick_color_reply(reply: Option<crate::command::Responder>, cx: &mut App) {
    use crate::command::Reply;
    if AppState::get(cx).overlay_open {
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
        let shots = match pipeline::grab(cx, false).await {
            Ok((s, _)) => s,
            Err(e) => return cx.update(|cx| pipeline::error(tr("Capture failed"), &e, cx)),
        };
        let codes = cx.background_spawn(async move { shots.iter().flat_map(|s| captare_tools::qr::decode(&s.image)).collect::<Vec<_>>() }).await;
        log::debug!("QR scan: {} code(s) found", codes.len());
        cx.update(|cx| {
            if codes.is_empty() {
                pipeline::notify_text(tr("No QR code found on screen"), "", cx);
            } else {
                open_text_result(tr("QR Codes on Screen"), codes.join("\n\n"), cx);
            }
        });
    })
    .detach();
}

/// `None` toggles; `Some(true)` starts (no-op if running); `Some(false)` stops.
pub fn set_auto_capture(want: Option<bool>, cx: &mut App) {
    let flag = AppState::get(cx).auto_capture_running.clone();
    let running = flag.load(Ordering::SeqCst);
    let start = want.unwrap_or(!running);
    if !start {
        if flag.swap(false, Ordering::SeqCst) {
            pipeline::notify_text(tr("Auto capture stopped"), "", cx);
        }
        return;
    }
    if running {
        return;
    }
    flag.store(true, Ordering::SeqCst);
    let ac = AppState::config(cx).auto_capture.clone();
    pipeline::notify_text(tr("Auto capture started"), trf!("Every {seconds} s · run the action again to stop", seconds = format!("{:.0}", ac.interval_secs)), cx);
    cx.spawn(async move |cx| {
        let mut n = 0u32;
        while flag.load(Ordering::SeqCst) {
            cx.update(|cx| pipeline::capture(ac.kind, None, cx));
            n += 1;
            if ac.repeat_limit > 0 && n >= ac.repeat_limit {
                flag.store(false, Ordering::SeqCst);
                break;
            }
            cx.background_executor().timer(std::time::Duration::from_secs_f32(ac.interval_secs.max(1.0))).await;
        }
    })
    .detach();
}

/// Scrolling capture: select a region, then keep grabbing it while the user scrolls;
/// stops when the content stops changing for 2 s (or after 60 frames) and stitches.
pub fn scrolling_capture(workflow: Option<String>, cx: &mut App) {
    if AppState::get(cx).overlay_open {
        return;
    }
    cx.spawn(async move |cx| {
        let (shots, windows) = match pipeline::grab(cx, true).await {
            Ok(v) => v,
            Err(e) => return cx.update(|cx| pipeline::error(tr("Capture failed"), &e, cx)),
        };
        let Some(res) = pipeline::run_overlay(OverlayMode::Select, shots, windows, cx).await else {
            return;
        };
        let region = res.region;
        cx.update(|cx| pipeline::notify_text(tr("Scrolling capture"), tr("Scroll the content slowly. Capture finishes when it stops moving."), cx));
        let mut frames: Vec<RgbaImage> = Vec::new();
        let mut unchanged = 0;
        for _ in 0..60 {
            cx.background_executor().timer(std::time::Duration::from_millis(450)).await;
            // Never with the cursor: a moving pointer would make every frame differ and
            // end up in the stitched image.
            let shots = match pipeline::grab_with(cx, false, false, Some(false)).await {
                Ok((s, _)) => s,
                Err(e) => return cx.update(|cx| pipeline::error(tr("Capture failed"), &e, cx)),
            };
            let f = cx.background_spawn(async move { captare_capture::stitch(&shots, region) }).await;
            if frames.last().is_some_and(|l| l.as_raw() == f.as_raw()) {
                unchanged += 1;
                // Done once scrolling stopped, or when nothing scrolled for ~5 s.
                if (unchanged >= 4 && frames.len() > 1) || unchanged >= 12 {
                    break;
                }
                continue;
            }
            unchanged = 0;
            frames.push(f);
        }
        let img = cx.background_spawn(async move { captare_image::tools::stitch_scroll(&frames) }).await;
        let task = cx.update(|cx| AppState::config(cx).task_for(workflow.as_deref()));
        if let Err(e) = pipeline::process_image(img, Default::default(), task, cx).await {
            cx.update(|cx| pipeline::error(tr("Task failed"), &e, cx));
        }
    })
    .detach();
}
