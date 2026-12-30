//! `captare capture TARGET [options]`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use anyhow::{Context, anyhow, bail};
use captare_capture::Capturer;
use captare_core::config::{ImageFormat, Secrets};
use captare_core::history::{EntryKind, History, HistoryEntry};
use captare_core::naming::NameContext;
use captare_core::{CaptureKind, Config, Rect};
use captare_upload::{DataKind, UploadData};
use image::RgbaImage;
use serde::Serialize;

use super::run::{finish_outcome, load_config, reply_data, task_for, tell_running};
use super::{CaptureArgs, CaptureTarget, Cli, Out, is_dash, usage};
use crate::command::Command;
use crate::headless;
use crate::ipc;
use crate::pipeline::{Selection, selections_dir};

pub fn run(cli: &Cli, a: &CaptureArgs, out: Out) -> anyhow::Result<()> {
    let target = a.target.ok_or_else(|| usage("choose what to capture"))?;
    let o = &a.opts;
    if o.geometry.is_some() && target != CaptureTarget::Region {
        return Err(usage("--geometry goes with `capture region`"));
    }
    if o.output.as_deref().is_some_and(is_dash) && out.json {
        return Err(usage("--json cannot be combined with `-o -` (the image goes to standard output)"));
    }
    let kind = target.kind();
    if !o.direct() {
        // Task mode: exactly what the hotkey does, through the app.
        if let Some(name) = &cli.workflow {
            task_for(&load_config()?, Some(name))?;
        }
        let cmd = Command::Capture { kind, workflow: cli.workflow.clone(), delay: o.delay, cursor: o.cursor() };
        return finish_outcome(ipc::send_starting(&cmd, true)?, out);
    }

    let config = load_config()?;
    let mut task = task_for(&config, cli.workflow.as_deref())?;
    let config = config.with_task(&task);
    let cursor = o.cursor().unwrap_or(crate::pipeline::shows_cursor(&config, cli.workflow.as_deref()));
    let t = std::time::Instant::now();
    let (image, window) = acquire(kind, o.geometry, o.delay, cursor, &config)?;
    log::info!(
        "captured {kind:?}, {}×{} in {} ms{}",
        image.width(),
        image.height(),
        crate::trail::ms(t),
        window.as_ref().map(|w| format!("; window \"{}\" ({})", w.title, w.app_id)).unwrap_or_default()
    );

    // Format: --format, else the -o extension, else PNG for stdout / the configured one.
    let format = match (&o.format, &o.output) {
        (Some(f), _) => f.format(),
        (None, Some(p)) if is_dash(p) => ImageFormat::Png,
        (None, Some(p)) => p.extension().and_then(|e| headless::format_for_ext(&e.to_string_lossy())).unwrap_or(config.output.format),
        (None, None) => config.output.format,
    };
    let bytes = Arc::new(headless::encode_as(&image, &config, format)?);
    log::debug!("encoded as {}, {} bytes", format.extension(), bytes.len());
    if window.is_some() {
        task.named_for_window();
    }
    let ctx = NameContext {
        window_title: window.as_ref().map(|w| w.title.clone()),
        process_name: window.as_ref().map(|w| w.app_id.clone()),
        width: Some(image.width()),
        height: Some(image.height()),
        auto_increment: config.output.auto_increment + 1,
        read_files: true,
        name: None,
    };
    // "%i" counts every capture, as in the app.
    save_counter(ctx.auto_increment);

    let mut result = DirectResult { width: image.width(), height: image.height(), ..DirectResult::default() };
    let to_stdout = o.output.as_deref().is_some_and(is_dash);
    // The file written for this capture (not for stdout).
    let mut file: Option<PathBuf> = None;
    match &o.output {
        Some(p) if is_dash(p) => super::write_binary_stdout(&bytes)?,
        Some(p) => {
            headless::write_output(p, &bytes)?;
            file = Some(std::path::absolute(p)?);
        }
        None if o.no_tasks || o.format.is_some() || o.geometry.is_some() => {
            let path = headless::output_path(&task, &ctx, format.extension(), &config.output.screenshots_dir)?;
            let p = captare_core::fsutil::write_unique(&path, &bytes)?;
            log::info!("saved to {}", p.display());
            file = Some(p);
        }
        None => {}
    }
    result.file = file.clone();
    // Its hash is recorded only after the upload, during which anything can write the file.
    let written = file.as_deref().map(crate::integrity::stamp_of);

    // What went wrong beside the capture itself: the other steps go on, and the result is
    // printed before these.
    let mut errors = Vec::new();
    if o.clipboard {
        let png = if format == ImageFormat::Png { Ok(bytes.to_vec()) } else { captare_image::encode::encode_png(&image) };
        match png.and_then(|png| super::clipboard::copy(captare_capture::clipboard::Payload::ImagePng(png))) {
            Ok(()) => result.copied = true,
            Err(e) => errors.push(e.context("copying the image failed")),
        }
    }

    let mut entry = HistoryEntry::new(EntryKind::Image, file.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "Screenshot".into()));
    entry.file_path = file.clone();
    entry.width = Some(image.width());
    entry.height = Some(image.height());
    entry.size = Some(bytes.len() as u64);
    if config.history.note_windows {
        entry.of_window(&ctx);
    }

    if o.upload {
        let name = match &file {
            Some(p) => p.file_name().unwrap_or_default().to_string_lossy().into_owned(),
            None => format!("{}.{}", captare_core::naming::file_name(&task.filename_template, &ctx), format.extension()),
        };
        let data = match &file {
            Some(p) => UploadData::File { path: p.clone(), name, mime: format.mime().to_string() },
            None => UploadData::Bytes { data: bytes.clone(), name, mime: format.mime().to_string() },
        };
        let dest = headless::destination(&task, DataKind::Image);
        if !dest.is_empty() {
            out.info(format!("Uploading to {dest}…"));
        }
        match upload_image(&config, &task, &data) {
            Ok(r) => {
                headless::fill_urls(&mut entry, &r);
                result.url = r.url;
                result.short_url = r.short_url;
                result.deletion_url = r.deletion_url;
                result.host = Some(r.host);
            }
            Err(e) => errors.push(e.context("upload failed")),
        }
    }

    // History, as the app records captures: kept files and uploads.
    if file.is_some() || entry.url.is_some() {
        match History::open_default().context("opening the history") {
            Ok(h) => {
                let h = std::sync::Mutex::new(h);
                result.history_id = headless::record_history(&h, &config.history, &entry, Some(&image));
                if let (Some(_), Some(p), Some(written)) = (result.history_id, &file, written) {
                    crate::integrity::record_bytes(&h, &config.integrity, p, &bytes, written);
                }
            }
            Err(e) => errors.push(e),
        }
    }

    if to_stdout {
        // Standard output carries the image: links go to stderr.
        if let Some(u) = result.short_url.as_ref().or(result.url.as_ref()) {
            eprintln!("{u}");
        }
    } else if out.json {
        out.json(&result);
    } else {
        if let Some(f) = &result.file {
            out.line(f.display());
        }
        if let Some(u) = result.short_url.as_ref().or(result.url.as_ref()) {
            out.line(u);
        }
    }
    all_errors(errors)
}

/// Save `used` as the "%i" counter, so the next capture gets the next number. The settings
/// are read again for it: the ones in use here carry the workflow's own settings, which
/// must not become the global ones. A running app is told to reload them. A counter that
/// can't be saved doesn't stop the capture.
fn save_counter(used: u64) {
    let saved = load_config().and_then(|mut c| {
        if c.output.auto_increment >= used {
            return Ok(false);
        }
        c.output.auto_increment = used;
        c.save().context("saving the settings")?;
        Ok(true)
    });
    match saved {
        Ok(true) => {
            log::debug!("the %i counter is now {used}");
            tell_running(Command::ReloadConfig);
        }
        Ok(false) => {}
        Err(e) => log::warn!("could not save the %i counter: {e:#}"),
    }
}

/// A single error as it is (it can carry its own exit code), several in one.
fn all_errors(mut errors: Vec<anyhow::Error>) -> anyhow::Result<()> {
    match errors.len() {
        0 => Ok(()),
        1 => Err(errors.remove(0)),
        _ => Err(anyhow!(errors.iter().map(|e| format!("{e:#}")).collect::<Vec<_>>().join("\n"))),
    }
}

fn lossy_path<S: serde::Serializer>(p: &Option<PathBuf>, s: S) -> Result<S::Ok, S::Error> {
    p.as_deref().map(super::path_text).serialize(s)
}

#[derive(Debug, Default, Serialize)]
struct DirectResult {
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "lossy_path")]
    file: Option<PathBuf>,
    width: u32,
    height: u32,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    copied: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    short_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    deletion_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    history_id: Option<i64>,
}

fn upload_image(config: &Config, task: &captare_core::TaskSettings, data: &UploadData) -> anyhow::Result<captare_upload::UploadResult> {
    let secrets = Secrets::load();
    let registry = captare_upload::Registry::load(config);
    let cancel = AtomicBool::new(false);
    let noop = |_: u64, _: u64| {};
    let ups = headless::Uploads { registry: &registry, config, secrets: &secrets, settings: &config.upload, progress: &noop, cancel: &cancel };
    let r = ups.upload_for(task, DataKind::Image, data);
    // Also those refreshed before the upload failed: the old ones may be spent.
    let mut updated = captare_upload::browse::take_updated_secrets();
    updated.extend(r.iter().flat_map(|r| r.updated_secrets.clone()));
    if !updated.is_empty() {
        // Not being able to save them doesn't undo an upload.
        match headless::store_updated_secrets(&updated) {
            Ok(()) => tell_running(Command::ReloadSecrets),
            Err(e) => eprintln!("warning: {e:#}"),
        }
    }
    if let Ok(captare_upload::UploadResult { warning: Some(w), .. }) = &r {
        eprintln!("warning: uploaded, but {w}");
    }
    r
}

/// Whether the kind needs the user to select something on screen.
pub fn interactive(kind: CaptureKind) -> bool {
    matches!(kind, CaptureKind::Region | CaptureKind::RegionFreehand | CaptureKind::RegionEllipse | CaptureKind::RegionTransparent | CaptureKind::WindowPick)
}

/// Get the image: without the app when no selection is needed, else via the app.
fn acquire(kind: CaptureKind, geometry: Option<Rect>, delay: Option<f32>, cursor: bool, config: &Config) -> anyhow::Result<(RgbaImage, Option<captare_capture::WindowInfo>)> {
    let stored = match kind {
        CaptureKind::LastRegion => config.capture.last_region_in(captare_capture::logical_unit()),
        CaptureKind::CustomRegion => config.capture.custom_region,
        _ => None,
    };
    let rect = geometry.or(stored.map(Rect::from_array));
    if interactive(kind) && rect.is_none() || matches!(kind, CaptureKind::LastRegion | CaptureKind::CustomRegion) && rect.is_none() {
        log::debug!("{kind:?} needs a selection: asking the app");
        return select_via_app(kind, delay, cursor).map(|i| (i, None));
    }
    if let Some(d) = delay.filter(|d| *d > 0.0) {
        std::thread::sleep(std::time::Duration::from_secs_f32(d));
    }
    wait_for_overlay();
    let c = Capturer::new(config.capture.backend).context("starting the capture backend")?;
    log::debug!("capturing with {} (setting {:?})", c.backend_name(), config.capture.backend);
    let deco = config.capture.window_decorations;
    if let Some(r) = rect {
        let shots = c.capture_monitors(cursor)?;
        let layout = captare_core::Layout { monitors: shots.iter().map(|s| s.monitor.clone()).collect() };
        let clamped = Some(layout.clamp(&r)).filter(|c| !c.is_empty()).ok_or_else(|| anyhow!("the region {},{},{},{} is not on any monitor", r.x, r.y, r.w, r.h))?;
        return Ok((captare_capture::stitch(&shots, clamped), active_window(&c)));
    }
    match kind {
        CaptureKind::Fullscreen => {
            let shots = c.capture_monitors(cursor)?;
            Ok((captare_capture::stitch_all(&shots), active_window(&c)))
        }
        CaptureKind::Monitor(_) | CaptureKind::ActiveMonitor => {
            let idx = match kind {
                CaptureKind::Monitor(i) => i as usize,
                // The monitor under the pointer; where the desktop doesn't tell the pointer
                // position (sway, niri, GNOME, …), the one with the focused window, as in
                // the app.
                _ => {
                    let monitors = c.layout()?.monitors;
                    let point = c.cursor_position().or_else(|| {
                        let w = c.active_window().ok().flatten()?;
                        (!w.logical.is_empty()).then(|| (w.logical.x + w.logical.w / 2, w.logical.y + w.logical.h / 2))
                    });
                    point.and_then(|(x, y)| monitors.iter().position(|m| m.logical.contains(x, y))).or_else(|| monitors.iter().position(|m| m.primary)).unwrap_or(0)
                }
            };
            // Only this monitor is waited for (another one may be frozen).
            let shot = c.capture_monitor(idx, cursor)?;
            Ok((shot.image, active_window(&c)))
        }
        CaptureKind::CustomWindow => {
            c.set_window_shadow(config.capture.window_shadow);
            let mut shot = c.capture_window_named(&config.capture.custom_window, cursor, deco)?;
            if config.capture.window_transparent {
                shot = crate::pipeline::with_alpha(shot, config.capture.window_shadow);
            }
            Ok((shot.image, shot.info))
        }
        CaptureKind::ActiveWindow => {
            let shot = {
                c.set_window_shadow(config.capture.window_shadow);
                let shot = c.capture_active_window(cursor, deco)?;
                if config.capture.window_transparent { crate::pipeline::with_alpha(shot, config.capture.window_shadow) } else { shot }
            };
            Ok((shot.image, shot.info))
        }
        other => bail!("cannot capture {other:?} without selecting"),
    }
}

/// When Captare runs, let it say when its capture overlay is off screen (one that closed
/// a moment ago may still show for a frame); without a running instance, nothing to wait
/// for. Errors (e.g. an older instance that doesn't know the command) are ignored.
fn wait_for_overlay() {
    if ipc::running_pid().is_none() {
        return;
    }
    let t = std::time::Instant::now();
    match ipc::send(&Command::WaitForOverlay, true) {
        Ok(_) => log::debug!("overlay check took {:.1} ms", t.elapsed().as_secs_f64() * 1000.0),
        Err(e) => log::debug!("overlay check skipped: {e:#}"),
    }
}

/// The focused window, for `%pn` / `%t` in file names.
fn active_window(c: &Capturer) -> Option<captare_capture::WindowInfo> {
    // Not `windows()`: that leaves out windows without a position, and desktops that only
    // name windows (labwc, river, …) still say which is active.
    c.active_window().unwrap_or_else(|e| {
        log::info!("the file name can't have the window's name: {e:#}");
        None
    })
}

/// Interactive selection in the running app; the image comes back as a private file.
fn select_via_app(kind: CaptureKind, delay: Option<f32>, cursor: bool) -> anyhow::Result<RgbaImage> {
    let r = ipc::send_starting(&Command::Select { kind, delay, cursor: Some(cursor) }, true)?;
    let sel: Selection = serde_json::from_value(reply_data(r)?).context("reading the selection")?;
    let bytes = take_selection(&selections_dir(), &sel.image)?;
    captare_image::encode::decode(&bytes).context("reading the selected image")
}

/// Read and delete a selection file, after checking it is one of ours, in `dir`.
fn take_selection(dir: &Path, p: &Path) -> anyhow::Result<Vec<u8>> {
    let ok_place = p.parent() == Some(dir) && p.extension().is_some_and(|e| e == "png");
    let meta = std::fs::symlink_metadata(p).ok();
    if !ok_place || !meta.as_ref().is_some_and(|m| m.is_file()) {
        bail!("unexpected selection file {}", p.display());
    }
    let bytes = std::fs::read(p);
    let _ = std::fs::remove_file(p);
    Ok(bytes?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selections_must_come_from_the_private_dir() {
        // Folders of the test's own: what this accepts, it deletes.
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("selections");
        std::fs::create_dir(&dir).unwrap();
        let outside = d.path().join("outside.png");
        std::fs::write(&outside, b"x").unwrap();
        // Named directly, and by a path that starts in the folder and leaves it.
        for p in [outside.clone(), dir.join("../outside.png")] {
            assert!(take_selection(&dir, &p).is_err(), "{}", p.display());
            assert!(outside.exists());
        }
        assert!(take_selection(&dir, &dir.join("missing.png")).is_err());
    }

    #[test]
    fn errors_are_reported_together() {
        assert!(all_errors(vec![]).is_ok());
        let coded = all_errors(vec![usage("x").context("copying")]).unwrap_err();
        assert_eq!(super::super::exit_code(&coded), super::super::code::USAGE, "its exit code stays");
        let both = all_errors(vec![anyhow!("no clipboard"), anyhow!("no history")]).unwrap_err().to_string();
        assert!(both.contains("no clipboard") && both.contains("no history"), "{both}");
    }

    #[test]
    fn interactive_kinds() {
        assert!(interactive(CaptureKind::Region));
        assert!(interactive(CaptureKind::WindowPick));
        assert!(!interactive(CaptureKind::Fullscreen));
        assert!(!interactive(CaptureKind::LastRegion));
    }
}
