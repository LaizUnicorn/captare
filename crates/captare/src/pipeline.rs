//! The task pipeline: capture → after-capture tasks → upload → after-upload tasks.
//!
//! Heavy work (capturing, stitching, encoding, uploading, OCR) runs on the background
//! executor; anything that opens a window (overlay, editor, pin) runs on the UI thread.

use gpui::AppContext as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use anyhow::anyhow;
use captare_capture::{MonitorShot, WindowInfo};
use captare_core::config::{ImageFormat, Secrets, UploadSettings};
use captare_core::history::{EntryKind, HistoryEntry};
use captare_core::naming::{self, NameContext};
use captare_core::{AfterCaptureTask, AfterUploadTask, CaptureKind, Config, Rect, TaskSettings, fsutil, paths};
use captare_image::annotate::Shape;
use captare_upload::{DataKind, Registry, UploadContext, UploadData, UploadResult};
use gpui::{App, AsyncApp};
use image::RgbaImage;
use serde::Serialize;

use crate::command::{Command, Reply, Responder};
use crate::headless::{self, format_for_ext};
use crate::i18n::tr;
use crate::state::AppState;
use crate::trail::{self, Task, ms};
use crate::ui::overlay::{self, OverlayMode, QuickAction};
use crate::ui::dialogs::SaveTarget;
use crate::unsent::{Afterwards, upload_or_keep};

/// Metadata carried along with a captured image.
#[derive(Clone, Default)]
pub struct CaptureMeta {
    pub window: Option<WindowInfo>,
    /// What the capture shows (logical), when it is not one window: file names are named
    /// after the window that shows most of it. `None` with no window: the whole screen.
    pub area: Option<Rect>,
    /// The name the picture has already, without its extension (an uploaded file).
    pub name: Option<String>,
    /// It isn't a capture (a file, the clipboard, a tool's picture): no window belongs to it.
    pub made: bool,
    /// It shows a whole monitor.
    pub monitor: bool,
}

/// What file names say about the captured program (`%pn`, as in ShareX, and `%t`), for
/// screenshots and recordings. `window` is the captured one; regions and screens don't
/// target a window: then it is the one that shows most of `area`, or for the whole screen
/// the active one other than Captare (see [`recorded_window`]). Looked up when the name
/// wants it or `note` is set.
pub async fn window_names(task: &TaskSettings, note: bool, window: Option<WindowInfo>, area: Option<Rect>, cx: &mut AsyncApp) -> NameContext {
    let window = match window {
        Some(w) => Some(w),
        None if note || [&task.filename_template, &task.subfolder_template].iter().any(|t| t.contains("%pn") || t.contains("%t")) => recorded_window(area, cx).await,
        None => None,
    };
    NameContext { window_title: window.as_ref().map(|w| w.title.clone()), process_name: window.map(|w| w.app_id), read_files: true, ..Default::default() }
}

/// The window that shows most of `area`: what a window above another covers doesn't count for
/// the lower one. `windows` is topmost first. `skip` leaves out a program's windows, as if
/// they weren't there.
pub fn window_in(windows: &[WindowInfo], area: Rect, skip: Option<u32>) -> Option<WindowInfo> {
    // Looked at in the middle of each square of a grid, which is exact enough for a name.
    const N: i32 = 32;
    let shown: Vec<&WindowInfo> = windows.iter().filter(|w| !w.part && (skip.is_none() || w.pid != skip)).collect();
    let mut seen = vec![0u32; shown.len()];
    let at = |from: i32, len: i32, i: i32| from + (i64::from(len) * i64::from(2 * i + 1) / i64::from(2 * N)) as i32;
    for (i, j) in (0..N).flat_map(|i| (0..N).map(move |j| (i, j))) {
        let (x, y) = (at(area.x, area.w, i), at(area.y, area.h, j));
        if let Some(k) = shown.iter().position(|w| w.logical.contains(x, y)) {
            seen[k] += 1;
        }
    }
    // The upper one where two show as much.
    let (k, _) = seen.iter().enumerate().filter(|(_, n)| **n > 0).max_by_key(|(k, n)| (**n, std::cmp::Reverse(*k)))?;
    Some(shown[k].clone())
}

/// The focused window, if the desktop says which it is.
#[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
pub async fn active_window(cx: &mut AsyncApp) -> Option<WindowInfo> {
    let t = trail::current();
    let (cap, backend) = cx.update(|cx| (AppState::get(cx).capturer.clone(), AppState::config(cx).capture.backend));
    let found = cx.background_spawn(async move { AppState::with_capturer(&cap, backend, |c| c.active_window()) }).await;
    found.unwrap_or_else(|e| {
        log::debug!("{t}the focused window is not known: {e:#}");
        None
    })
}

/// The window a recording without one of its own is named after: the one that shows most of
/// `area`, or for the whole screen (`None`) the active one. That can be Captare, when the
/// recording was started from its menu: then the one that shows most of the screen beside it.
pub async fn recorded_window(area: Option<Rect>, cx: &mut AsyncApp) -> Option<WindowInfo> {
    let t = trail::current();
    let (cap, backend) = cx.update(|cx| (AppState::get(cx).capturer.clone(), AppState::config(cx).capture.backend));
    let windows = cx
        .background_spawn(async move {
            AppState::with_capturer(&cap, backend, |c| c.windows()).unwrap_or_else(|e| {
                log::warn!("{t}the file name can't have the window's name: {e:#}");
                Vec::new()
            })
        })
        .await;
    if let Some(area) = area {
        return window_in(&windows, area, None);
    }
    let own = std::process::id();
    let active = windows.iter().find(|w| w.active && w.pid != Some(own));
    active.cloned().or_else(|| window_in(&windows, crate::ui::window::known_layout()?.bounds(), Some(own)))
}

pub fn notify(summary: impl Into<String>, body: impl Into<String>, image: Option<PathBuf>, actions: Vec<(Command, &str)>, cx: &App) {
    if !AppState::get(cx).config.general.show_notifications {
        let summary: String = summary.into();
        return log::debug!("{}notification \"{summary}\" not shown: they are turned off", trail::current());
    }
    show_notification(summary, body, image, None, actions, false, None, cx);
}

/// Show a notification regardless of the "show notifications" setting (errors: with
/// notifications off a failure would otherwise be invisible). `must_show`: when no
/// notification server runs, show it in a window instead.
/// `file`: what it is about, when none of its buttons say so (for the click actions).
/// `own`: a workflow's own pop-up settings.
#[allow(clippy::too_many_arguments)]
fn show_notification(
    summary: impl Into<String>,
    body: impl Into<String>,
    image: Option<PathBuf>,
    file: Option<PathBuf>,
    actions: Vec<(Command, &str)>,
    must_show: bool,
    own: Option<&captare_core::config::NotificationSettings>,
    cx: &App,
) {
    show_notification_busy(summary.into(), body.into(), image, file, actions, must_show, own, None, None, cx);
}

#[allow(clippy::too_many_arguments)]
fn show_notification_busy(
    summary: String,
    body: String,
    image: Option<PathBuf>,
    file: Option<PathBuf>,
    actions: Vec<(Command, &str)>,
    must_show: bool,
    own: Option<&captare_core::config::NotificationSettings>,
    while_busy: Option<u64>,
    progress: Option<crate::ui::toast::Progress>,
    cx: &App,
) {
    let st = AppState::get(cx);
    let ns = own.unwrap_or(&st.config.notifications);
    // Nothing during a full-screen game, video or presentation, when asked (errors still
    // show).
    if !must_show && ns.quiet_when_fullscreen && crate::ui::toast::fullscreen_in_front() {
        return log::debug!("{}notification \"{summary}\" not shown: a full-screen program is in front", trail::current());
    }
    log::info!("{}notification \"{summary}\" ({:?})", trail::current(), ns.style);
    if ns.style == captare_core::config::NotificationStyle::Captare && crate::ui::toast::available() {
        // What the notification is about, for the pop-up's click actions.
        let file = file.or_else(|| actions.iter().find_map(|(c, _)| match c {
            Command::OpenPath { path } | Command::RevealPath { path } | Command::EditImage { path } => Some(path.clone()),
            _ => None,
        }));
        let url = actions.iter().find_map(|(c, _)| match c {
            Command::OpenUrl { url } => Some(url.clone()),
            _ => None,
        });
        let mut buttons: Vec<_> = actions.into_iter().map(|(c, l)| (c, l.to_string())).collect();
        // The user's own choice of buttons, for what they can act on.
        let picks = if must_show || while_busy.is_some() || progress.is_some() { Vec::new() } else { crate::ui::toast::fitting(&ns.buttons, file.as_deref(), url.is_some()) };
        if !picks.is_empty() {
            buttons.clear();
        }
        let spec = crate::ui::toast::Spec { summary, body, image, file, url, buttons, picks, error: must_show, settings: own.cloned(), while_busy, progress };
        st.commands.send(Command::Toast { spec: Box::new(spec) });
        return;
    }
    let fallback = must_show.then(|| Command::ShowMessage { heading: summary.clone(), message: body.clone() });
    let commands = st.commands.from("a notification");
    let mut acts = Vec::new();
    let mut map = Vec::new();
    for (i, (c, label)) in actions.into_iter().enumerate() {
        acts.push((format!("a{i}"), label.to_string()));
        map.push(c);
    }
    let n = captare_capture::notify::Notification { summary, body, image, actions: acts };
    let fallback_commands = commands.clone();
    // D-Bus round trips (and a server that is slow to start) stay off the UI thread.
    std::thread::spawn(move || {
        if let Err(e) = captare_capture::notify::show(n, move |id| {
            if let Some(i) = id.strip_prefix('a').and_then(|n| n.parse::<usize>().ok()) {
                if let Some(c) = map.get(i) {
                    commands.send(c.clone());
                }
            } else if id == "default"
                && let Some(c) = map.first()
            {
                commands.send(c.clone());
            }
        }) {
            if captare_capture::notify::is_no_server(&e) {
                log::debug!("notification not shown: {e:#}");
            } else {
                log::warn!("notification failed: {e:#}");
            }
            if let Some(c) = fallback {
                fallback_commands.send(c);
            }
        }
    });
}

/// A plain notification: no image, no actions.
pub fn notify_text(summary: impl Into<String>, body: impl Into<String>, cx: &App) {
    notify(summary, body, None, vec![], cx);
}

/// Whether "Disable Uploads" is on. When it is, a notification says so: call it where
/// the user asked for an upload, before starting one.
pub fn uploads_off(cx: &App) -> bool {
    let off = AppState::config(cx).upload.off();
    if off {
        log::info!("not uploaded: uploading is turned off");
        let how = if captare_core::policy::get().no_uploads { tr("The administrator of this computer turned it off.") } else { tr("Turn it back on in Settings, under Uploads & Privacy.") };
        notify_text(tr("Uploading Is Turned Off"), how, cx);
    }
    off
}

/// Whether `task`'s uploader for `kind` is turned off, and say so (for an upload the user
/// asked for; captures just aren't uploaded).
pub fn uploader_off(task: &TaskSettings, kind: DataKind, cx: &App) -> bool {
    let off = headless::destination(task, kind).is_empty();
    if off {
        log::info!("not uploaded: no {kind:?} uploader is turned on");
        notify_text(tr("No Uploader Is Turned On"), tr("Choose one under Destinations."), cx);
    }
    off
}

/// [`notify_text`] for what a workflow's capture, recording or upload did: with the
/// workflow's own notification switch and pop-up settings.
pub fn notify_text_for(task: &TaskSettings, summary: impl Into<String>, body: impl Into<String>, cx: &App) {
    notify_for(task, summary, body, None, None, vec![], cx);
}

/// A notification that something is being saved, until [`crate::ui::toast::done`] with
/// `id` (Captare's pop-up; the system's close on their own), with a workflow's own
/// notification switch and pop-up settings.
pub fn notify_busy_for(task: &TaskSettings, summary: impl Into<String>, id: u64, cx: &App) {
    use captare_core::config::ProgressNotification as P;
    if task.general.as_ref().map_or(AppState::config(cx).general.show_notifications, |g| g.show_notifications) {
        let style = task.notifications.as_ref().unwrap_or(&AppState::config(cx).notifications).progress;
        // Off: the short notice it always was.
        let progress = (style != P::Off).then_some(crate::ui::toast::Progress { bar: style == P::Bar, fraction: None, upload: false });
        show_notification_busy(summary.into(), String::new(), None, None, vec![], false, task.notifications.as_ref(), Some(id), progress, cx);
    }
}

/// The notification of the saves and uploads in [`crate::ui::progress`], with the
/// settings `own` of the one that asked for it.
pub fn notify_progress(summary: String, body: String, own: &captare_core::config::NotificationSettings, id: u64, progress: crate::ui::toast::Progress, cx: &App) {
    let stop = if progress.upload { vec![(Command::run(captare_core::task::HotkeyAction::StopUploads), tr("Stop All Uploads"))] } else { vec![] };
    show_notification_busy(summary, body, None, None, stop, false, Some(own), Some(id), Some(progress), cx);
}

/// The notification settings the progress of `task`'s work is told with (`None`: it isn't).
fn progress_settings(task: &TaskSettings, cx: &App) -> Option<captare_core::config::NotificationSettings> {
    let c = AppState::config(cx).with_task(task);
    (c.general.show_notifications && c.notifications.progress != captare_core::config::ProgressNotification::Off).then_some(c.notifications)
}

/// Log and show an error.
pub fn error(title: &str, err: &anyhow::Error, cx: &App) {
    // The user knows: they pressed Cancel in a custom uploader's question.
    if captare_upload::is_cancelled(err) {
        log::info!("{}{title}: {err:#}", trail::current());
        return;
    }
    log::error!("{}{title}: {err:#}", trail::current());
    show_error(title, err, cx);
}

/// [`show_error`] with buttons.
fn show_error_with(title: &str, err: &anyhow::Error, actions: Vec<(Command, &str)>, cx: &App) {
    play(captare_tools::sound::Sound::Error, cx);
    show_notification(title.to_string(), format!("{err:#}"), None, None, actions, true, None, cx);
}

/// The alert for upload `id`, which failed and is kept (see [`crate::unsent`]): until
/// [`crate::ui::toast::done`] with `pop`.
pub fn alert_unsent(id: &str, body: String, pop: u64, own: Option<&captare_core::config::NotificationSettings>, cx: &App) {
    play(captare_tools::sound::Sound::Error, cx);
    let actions = vec![(Command::RetryUpload { id: id.to_string() }, tr("Try Again")), (Command::DiscardUpload { id: id.to_string() }, tr("Discard"))];
    show_notification_busy(tr("Upload failed").to_string(), body, None, None, actions, true, own, Some(pop), None, cx);
}

/// A failure whose line in a window the user can't see (the window is closed or in the
/// background, or on another page): the line, as a notification. In the log already.
pub fn show_unseen(line: String, cx: &App) {
    show_error("Captare", &anyhow::anyhow!(line), cx);
}

/// Show an error that is in the log already.
pub fn show_error(title: &str, err: &anyhow::Error, cx: &App) {
    play(captare_tools::sound::Sound::Error, cx);
    show_notification(title.to_string(), format!("{err:#}"), None, None, vec![], true, None, cx);
}

fn play(sound: captare_tools::sound::Sound, cx: &App) {
    let g = &AppState::config(cx).general;
    play_chosen(g.play_sounds, &g.sounds, sound);
}

/// Play `sound` as the settings have it: with a switch of its own and maybe the user's file.
fn play_chosen(on: bool, s: &captare_core::config::SoundSettings, sound: captare_tools::sound::Sound) {
    use captare_tools::sound::{Sound, play, play_own};
    let (wanted, file) = match sound {
        Sound::Shutter => (true, Some(&s.capture_file)),
        Sound::TaskCompleted => (s.finished, Some(&s.finished_file)),
        Sound::Action => (s.action, Some(&s.action_file)),
        Sound::Error => (s.error, Some(&s.error_file)),
        Sound::RecordStart | Sound::RecordStop => (true, None),
    };
    if !on || !wanted {
        return;
    }
    match file.filter(|f| !f.as_os_str().is_empty()) {
        Some(f) => play_own(sound, f.clone()),
        None => play(sound),
    }
}

/// The sound after something that isn't a capture or an upload.
pub fn play_action(cx: &App) {
    play(captare_tools::sound::Sound::Action, cx);
}

/// [`notify`] with a workflow's own notification switch.
pub fn notify_for(task: &TaskSettings, summary: impl Into<String>, body: impl Into<String>, image: Option<PathBuf>, file: Option<PathBuf>, actions: Vec<(Command, &str)>, cx: &App) {
    if task.general.as_ref().map_or(AppState::config(cx).general.show_notifications, |g| g.show_notifications) {
        show_notification(summary, body, image, file, actions, false, task.notifications.as_ref(), cx);
    }
}

/// [`play`] with a workflow's own sound switch.
pub fn play_for(task: &TaskSettings, sound: captare_tools::sound::Sound, cx: &App) {
    match &task.general {
        Some(g) => play_chosen(g.play_sounds, &g.sounds, sound),
        None => play(sound, cx),
    }
}

/// Whether sounds are enabled for `task`.
pub fn wants_sound(task: &TaskSettings, cx: &App) -> bool {
    task.general.as_ref().map_or(AppState::config(cx).general.play_sounds, |g| g.play_sounds)
}

/// An overlay that just closed may still be on screen for a frame (wlroots, niri…: the
/// grab can't leave our own surfaces out): don't capture its dimmed image.
async fn wait_for_overlay_to_go(cx: &mut AsyncApp) {
    if let Some(wait) = overlay_settle_left() {
        cx.background_executor().timer(wait).await;
    }
}

/// How much longer a screen grab should wait for the last overlay to leave the screen.
pub fn overlay_settle_left() -> Option<std::time::Duration> {
    let since_close = OVERLAY_CLOSED_AT.lock().ok().and_then(|g| *g).map(|t| t.elapsed());
    since_close.and_then(|e| OVERLAY_SETTLE.checked_sub(e)).filter(|d| !d.is_zero())
}

/// Answer `Command::WaitForOverlay` once no overlay is on screen: an overlay that is
/// closing gets up to 500 ms to close (one still waiting for the user doesn't hold the
/// answer longer), then the compositor gets [`OVERLAY_SETTLE`] to take it off screen.
pub fn reply_when_overlay_gone(reply: Option<crate::command::Responder>, cx: &mut App) {
    cx.spawn(async move |cx| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        while cx.update(|cx| AppState::get(cx).overlay_open) && std::time::Instant::now() < deadline {
            cx.background_executor().timer(std::time::Duration::from_millis(20)).await;
        }
        wait_for_overlay_to_go(cx).await;
        crate::command::reply(reply, crate::command::Reply::ok());
    })
    .detach();
}

/// Grab every monitor (and the window list when needed) on a background thread.
pub async fn grab(cx: &mut AsyncApp, want_windows: bool) -> anyhow::Result<(Arc<Vec<MonitorShot>>, Vec<WindowInfo>)> {
    grab_with(cx, want_windows, false, None).await
}

/// Grab the screen, optionally without Captare's own windows (`hide_own`). `cursor`
/// overrides the global "show cursor" setting (a workflow may turn it on).
/// How long to wait before grabbing the screen again after a grab failed.
const GRAB_RETRY_MS: u64 = 300;

pub(crate) async fn grab_with(cx: &mut AsyncApp, want_windows: bool, hide_own: bool, cursor: Option<bool>) -> anyhow::Result<(Arc<Vec<MonitorShot>>, Vec<WindowInfo>)> {
    wait_for_overlay_to_go(cx).await;
    let (cap, backend, cursor) = cx.update(|cx| {
        let st = AppState::get(cx);
        (st.capturer.clone(), st.config.capture.backend, cursor.unwrap_or(st.config.capture.show_cursor))
    });
    cx.background_spawn(trail::current().follow(async move {
        AppState::with_capturer(&cap, backend, |c| {
            let t = std::time::Instant::now();
            // The window list (for snapping) is fetched while the screen is captured.
            let task = trail::current();
            let (shots, windows) = std::thread::scope(|scope| {
                let windows = want_windows.then(|| {
                    scope.spawn(|| {
                        c.snap_targets().unwrap_or_else(|e| {
                            log::warn!("{task}window list unavailable (no window snapping): {e:#}");
                            vec![]
                        })
                    })
                });
                let grab = || if hide_own { c.capture_monitors_without_own(cursor) } else { c.capture_monitors(cursor) };
                // A display that is waking up or changing mode can fail one grab.
                let shots = grab().or_else(|e| {
                    log::warn!("{task}the screen grab failed, trying again: {e:#}");
                    std::thread::sleep(std::time::Duration::from_millis(GRAB_RETRY_MS));
                    grab()
                });
                (shots, windows.map(|h| h.join().unwrap_or_default()).unwrap_or_default())
            });
            log::debug!(target: "captare::timing", "{task}screen grab{} in {:.1} ms", if want_windows { " + window list" } else { "" }, t.elapsed().as_secs_f64() * 1000.0);
            let shots = shots?;
            log::debug!(
                "{task}screen captured with {}: {}{}{}{}",
                c.backend_name(),
                shots.iter().map(|s| format!("{} {}×{}", s.monitor.name, s.image.width(), s.image.height())).collect::<Vec<_>>().join(", "),
                if cursor { ", with the cursor" } else { "" },
                if hide_own { ", without Captare's windows" } else { "" },
                if want_windows { format!(", {} windows to snap to", windows.len()) } else { String::new() }
            );
            // Keep the remembered layout current (monitors may have changed since start).
            crate::ui::window::remember_layout(&captare_core::Layout { monitors: shots.iter().map(|s| s.monitor.clone()).collect() });
            Ok((Arc::new(shots), windows))
        })
    }))
    .await
}

/// What a capture, upload or recording produced; sent to a waiting CLI.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Outcome {
    /// The file kept on disk (not set for temporary copies or files deleted after upload).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub short_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thumbnail_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deletion_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub history_id: Option<i64>,
    /// Steps that failed (the others still ran).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<String>,
    #[serde(skip)]
    pub cancelled: bool,
}

impl Outcome {
    pub fn cancelled() -> Outcome {
        Outcome { cancelled: true, ..Outcome::default() }
    }

    fn set_upload(&mut self, r: &UploadResult) {
        self.url = r.url.clone();
        self.short_url = r.short_url.clone();
        self.thumbnail_url = r.thumbnail_url.clone();
        self.deletion_url = r.deletion_url.clone();
        self.host = Some(r.host.clone());
    }

    pub fn into_reply(self) -> Reply {
        if self.cancelled {
            return Reply::cancelled();
        }
        let errors = self.errors.join("\n");
        let mut r = Reply::data(&self);
        if !errors.is_empty() {
            r.status = crate::command::ReplyStatus::Error;
            r.message = Some(errors);
        }
        r
    }
}

/// Per-invocation overrides from the command line.
#[derive(Debug, Clone, Copy, Default)]
pub struct CaptureOverrides {
    pub delay: Option<f32>,
    pub cursor: Option<bool>,
}

/// Entry point for every capture action.
pub fn capture(kind: CaptureKind, workflow: Option<String>, cx: &mut App) {
    capture_with(kind, workflow, CaptureOverrides::default(), None, cx);
}

/// [`capture`] with command-line overrides; the result goes to `reply`.
pub fn capture_with(kind: CaptureKind, workflow: Option<String>, ov: CaptureOverrides, reply: Option<Responder>, cx: &mut App) {
    let t = Task::start();
    if AppState::get(cx).overlay_open {
        log::warn!("{t}capture {} not started: a capture overlay is already open", HotkeyActionId(kind));
        crate::command::reply(reply, Reply::error("a capture overlay is already open"));
        return;
    }
    // A screen grab now would land in the scrolling capture's frames, and its overlay
    // would take the scrolling.
    if crate::ui::scroll_capture::running() {
        log::warn!("{t}capture {} not started: a scrolling capture is running", HotkeyActionId(kind));
        crate::command::reply(reply, Reply::error("a scrolling capture is running"));
        return;
    }
    let task = AppState::config(cx).task_for(workflow.as_deref());
    log::info!("{t}capture {}{}", HotkeyActionId(kind), trail::workflow(workflow.as_deref()));
    t.spawn(cx, async move |cx| {
        let delay = ov.delay.unwrap_or(task.capture_delay);
        if delay > 0.0 {
            log::debug!("{t}waiting {delay} s before the capture");
            // "Just Once": the delay was for this capture.
            if ov.delay.is_none() {
                cx.update(|cx| {
                    let c = AppState::config(cx);
                    let own = c.workflows.iter().position(|w| Some(&w.name) == workflow.as_ref()).is_some_and(|i| c.workflow_has_own(i, captare_core::task::TaskGroup::Capture));
                    if c.capture.delay_once && !own {
                        AppState::update_config(cx, |c| c.task.capture_delay = 0.0);
                        cx.refresh_windows();
                    }
                });
            }
            cx.background_executor().timer(std::time::Duration::from_secs_f32(delay.min(300.0))).await;
        }
        match capture_inner(kind, workflow, task, ov.cursor, cx).await {
            Ok(o) => {
                if o.cancelled {
                    log::info!("{t}capture cancelled");
                }
                crate::command::reply(reply, o.into_reply())
            }
            Err(e) => {
                cx.update(|cx| error(tr("Capture failed"), &e, cx));
                crate::command::reply(reply, Reply::error(format!("{e:#}")));
            }
        }
    })
    .detach();
}

/// The result of an interactive selection.
pub struct Selected {
    pub image: RgbaImage,
    pub meta: CaptureMeta,
    pub action: QuickAction,
}

/// Run the overlay for an interactive capture kind (region, freehand, transparent
/// region, window pick). `None` when the user cancelled.
async fn select_region(kind: CaptureKind, cursor_on: bool, task: Option<&TaskSettings>, cx: &mut AsyncApp) -> anyhow::Result<Option<Selected>> {
    let t = trail::current();
    let own = task.and_then(|t| t.capture.clone());
    let (cap, backend, deco, shadow, see_through) = cx.update(|cx| {
        let st = AppState::get(cx);
        let c = own.unwrap_or_else(|| (&st.config.capture).into());
        (st.capturer.clone(), st.config.capture.backend, c.window_decorations, c.window_shadow, cfg!(windows) && c.window_transparent)
    });
    let region = cx.update(|cx| task.and_then(|t| t.region.clone()).unwrap_or_else(|| AppState::config(cx).region.clone()));
    let snap = region.snap_to_windows || kind == CaptureKind::WindowPick;
    // Without a compositing manager (plain i3, Openbox, bspwm on X11) a see-through overlay
    // renders black: freeze the screen like a normal region capture instead.
    let transparent = kind == CaptureKind::RegionTransparent && captare_capture::supports_transparent_overlay();
    if kind == CaptureKind::RegionTransparent && !transparent {
        log::info!("{t}no compositing manager: the transparent region capture uses a frozen screenshot");
    }
    // Grabbed without the cursor, which is kept as a layer of its own, where a second grab
    // is quick and asks nothing (not the portal).
    let layered = !transparent && {
        let cap2 = cap.clone();
        cx.background_spawn(async move { AppState::with_capturer(&cap2, backend, |c| Ok(c.grabs_cursor_layer())).unwrap_or(false) }).await
    };
    let (shots, windows) = if transparent {
        // Live desktop: only the monitor layout (and window list) is needed now;
        // the screen is captured after the overlay has closed.
        let cap2 = cap.clone();
        cx.background_spawn(async move {
            AppState::with_capturer(&cap2, backend, |c| {
                let layout = c.layout()?;
                let shots: Vec<MonitorShot> = layout.monitors.into_iter().map(|monitor| MonitorShot { monitor, image: RgbaImage::new(1, 1) }).collect();
                let windows = if snap {
                    c.snap_targets().unwrap_or_else(|e| {
                        log::warn!("{t}window list unavailable (no window snapping): {e:#}");
                        vec![]
                    })
                } else {
                    vec![]
                };
                Ok((Arc::new(shots), windows))
            })
        })
        .await?
    } else {
        grab_with(cx, snap, false, Some(cursor_on && !layered)).await?
    };
    // The cursor as a layer of its own, so the toggle beside Annotate can show or hide it.
    let cursor_layer = if layered && !transparent {
        let (cap2, shots2) = (cap.clone(), shots.clone());
        cx.background_spawn(trail::current().follow(async move { AppState::with_capturer(&cap2, backend, |c| Ok(c.cursor_layer(&shots2))).ok().flatten() })).await
    } else {
        None
    };
    let mode = match kind {
        CaptureKind::RegionFreehand => OverlayMode::Freehand,
        CaptureKind::RegionEllipse => OverlayMode::Ellipse,
        CaptureKind::WindowPick if !windows.is_empty() => OverlayMode::Window,
        CaptureKind::WindowPick => {
            // No window list on this platform: let the compositor pick.
            log::debug!("{t}no window list: the desktop's own picker asks for the window");
            let picked = cx
                .background_spawn(async move {
                    AppState::with_capturer(&cap, backend, |c| {
                        c.set_window_shadow(shadow);
                        c.capture_window_interactive(cursor_on, deco)
                    })
                })
                .await;
            match picked {
                Ok(shot) => {
                    let meta = CaptureMeta { window: shot.info.clone(), ..Default::default() };
                    return Ok(Some(Selected { image: shot.image, meta, action: QuickAction::Default }));
                }
                // Cancelled in the desktop's picker: like Escape in the overlay.
                Err(e) if format!("{e:#}").contains("cancelled") => {
                    log::debug!("{t}the desktop's window picker was cancelled");
                    return Ok(None);
                }
                // GNOME's screenshot UI answers Escape with a plain failure, not "cancelled".
                #[cfg(target_os = "linux")]
                Err(e) if captare_capture::window_source() == captare_capture::WindowSource::None => {
                    log::info!("{t}the desktop's window picker closed without a capture ({e:#})");
                    return Ok(None);
                }
                // The portal has no picker here (niri: xdg-desktop-portal-gnome needs GNOME
                // Shell's screenshot UI; niri with only tiled windows lists no positions):
                // let the user select the window as a region on the frozen screen.
                Err(e) => {
                    log::warn!("{t}the desktop's window picker failed ({e:#}); selecting a region instead");
                    OverlayMode::Region
                }
            }
        }
        CaptureKind::RegionTransparent if transparent => OverlayMode::Transparent,
        _ => OverlayMode::Region,
    };
    // From before the overlay opened: after it, Captare itself is the active window.
    let shown = windows.clone();
    let Some(res) = run_overlay_cursor(mode, shots, windows, region, overlay::OverlayCursor { layer: cursor_layer.clone(), on: cursor_on }, cx).await else {
        return Ok(None);
    };
    // Transparent overlay: let the surfaces go away (they are removed ~50 ms after
    // confirming) and the compositor repaint before grabbing the live screen.
    let fresh = if transparent {
        cx.background_executor().timer(std::time::Duration::from_millis(200)).await;
        // Without Captare's windows, in case an overlay surface is still fading out.
        Some(grab_with(cx, false, true, Some(cursor_on)).await?.0)
    } else {
        None
    };
    cx.update(|cx| AppState::update_config(cx, |c| c.capture.set_last_region(res.region.as_array(), captare_capture::logical_unit())));
    let polygon = res.polygon.clone();
    let region = res.region;
    let extra = res.extra_regions.clone();
    let shots = fresh.unwrap_or_else(|| res.shots.clone());
    // The cursor, when it is on, back into the screen it was taken from.
    let shots = match cursor_layer.filter(|_| res.cursor_on) {
        Some(layer) if layer.monitor < shots.len() => {
            let mut with = (*shots).clone();
            captare_capture::cursor_layer::apply(&mut with[layer.monitor].image, &layer);
            Arc::new(with)
        }
        _ => shots,
    };
    // A drawn region has no window of its own: the one it shows most of.
    let window = res.window.clone().or_else(|| window_in(&shown, region, None));
    // A whole window was picked: its transparency comes from the live screen.
    let picked = window.clone().filter(|w| see_through && !w.part && w.logical == region && polygon.is_none() && extra.is_empty());
    let annotations = res.annotations.clone();
    let image = cx.background_spawn(async move { overlay_image(&shots, &annotations, region, polygon.as_deref(), &extra) }).await?;
    let image = match picked {
        Some(w) => {
            // The overlay goes first.
            cx.background_executor().timer(std::time::Duration::from_millis(200)).await;
            cx.background_spawn(async move {
                #[cfg(windows)]
                captare_capture::activate_window(&w.id);
                std::thread::sleep(std::time::Duration::from_millis(100));
                captare_capture::window_with_alpha(&w.id, &image, shadow).unwrap_or(image)
            })
            .await
        }
        None => image,
    };
    Ok(Some(Selected { image, meta: CaptureMeta { window, area: Some(region), ..Default::default() }, action: res.action }))
}

/// The picture of what was selected in the overlay: `region`, cut to `polygon` for a freehand
/// or ellipse capture, with the areas of `extra` below it.
fn overlay_image(shots: &[MonitorShot], annotations: &[Shape], region: Rect, polygon: Option<&[(f32, f32)]>, extra: &[overlay::Area]) -> anyhow::Result<RgbaImage> {
    // Annotations drawn in the overlay are burnt in before masking, so a freehand shape clips
    // them like the screenshot.
    let mut img = overlay::render_annotations(captare_capture::stitch(shots, region), annotations, region);
    cut_to(&mut img, region, polygon);
    if !extra.is_empty() {
        let mut parts = vec![img];
        parts.extend(extra.iter().map(|(r, polygon)| {
            let mut part = overlay::render_annotations(captare_capture::stitch(shots, *r), annotations, *r);
            cut_to(&mut part, *r, polygon.as_deref());
            part
        }));
        img = captare_image::tools::combine(
            &parts,
            captare_image::tools::Orientation::Vertical,
            captare_image::tools::Align::Start,
            8,
            captare_core::effects::Rgba::TRANSPARENT,
        )?;
    }
    Ok(img)
}

/// Clear `img`, which shows `region`, outside `polygon` (global logical coordinates).
fn cut_to(img: &mut RgbaImage, region: Rect, polygon: Option<&[(f32, f32)]>) {
    let Some(poly) = polygon else { return };
    let sx = img.width() as f32 / region.w.max(1) as f32;
    let sy = img.height() as f32 / region.h.max(1) as f32;
    let pts: Vec<(f32, f32)> = poly.iter().map(|(x, y)| ((x - region.x as f32) * sx, (y - region.y as f32) * sy)).collect();
    crate::images::mask_polygon(img, &pts);
}

/// The last or custom region, captured without interaction; `Ok(None)` when none is stored.
/// The stored region's image and its (checked) global rectangle.
async fn stored_region(kind: CaptureKind, cursor_on: bool, cx: &mut AsyncApp) -> anyhow::Result<Option<(RgbaImage, Rect)>> {
    let rect = cx.update(|cx| {
        let c = &AppState::config(cx).capture;
        if kind == CaptureKind::LastRegion { c.last_region_in(captare_capture::logical_unit()) } else { c.custom_region }
    });
    let Some(rect) = rect.map(Rect::from_array) else {
        log::info!("{}no {} stored yet: selecting one", trail::current(), if kind == CaptureKind::LastRegion { "last region" } else { "custom region" });
        return Ok(None);
    };
    let (shots, _) = grab_with(cx, false, false, Some(cursor_on)).await?;
    let layout = captare_core::Layout { monitors: shots.iter().map(|s| s.monitor.clone()).collect() };
    let rect = checked_region(&layout, rect).ok_or_else(|| {
        let what = if kind == CaptureKind::LastRegion { "The last region" } else { "The custom region" };
        anyhow!("{what} ({}, {}, {}×{}) is not on any monitor", rect.x, rect.y, rect.w, rect.h)
    })?;
    Ok(Some((cx.background_spawn(async move { captare_capture::stitch(&shots, rect) }).await, rect)))
}

/// Whether a capture for `workflow` shows the mouse cursor: a workflow with its own capture
/// settings uses its own "Show Cursor" (so turning it off there works), any other capture
/// the global "Show Cursor".
pub fn shows_cursor(config: &Config, workflow: Option<&str>) -> bool {
    let own = workflow.and_then(|n| config.workflows.iter().find(|w| w.name == n)).and_then(|w| w.task.as_ref());
    own.filter(|t| t.has_own(captare_core::task::TaskGroup::Capture)).map_or(config.capture.show_cursor, |t| t.show_cursor)
}

async fn capture_inner(kind: CaptureKind, workflow: Option<String>, task: TaskSettings, cursor: Option<bool>, cx: &mut AsyncApp) -> anyhow::Result<Outcome> {
    let t = trail::current();
    let meta = CaptureMeta::default();
    let (cap, backend, cursor_on, deco) = cx.update(|cx| {
        let st = AppState::get(cx);
        let c = task.capture.clone().unwrap_or_else(|| (&st.config.capture).into());
        (st.capturer.clone(), st.config.capture.backend, cursor.unwrap_or(shows_cursor(&st.config, workflow.as_deref())), c.window_decorations)
    });
    match kind {
        CaptureKind::Region | CaptureKind::RegionFreehand | CaptureKind::RegionEllipse | CaptureKind::RegionTransparent | CaptureKind::WindowPick => {
            let Some(sel) = select_region(kind, cursor_on, Some(&task), cx).await? else {
                return Ok(Outcome::cancelled());
            };
            quick_action(sel.action, sel.image, sel.meta, task, cx).await
        }
        CaptureKind::LastRegion | CaptureKind::CustomRegion => match stored_region(kind, cursor_on, cx).await? {
            Some((img, rect)) => {
                captured(&[rect], &task, cx);
                let img = at_capture_resolution(img, &task, cx).await;
                process_image(img, CaptureMeta { area: Some(rect), ..meta }, task, cx).await
            }
            // Nothing stored yet: fall back to an interactive region.
            None => Box::pin(capture_inner(CaptureKind::Region, workflow, task, cursor, cx)).await,
        },
        CaptureKind::Fullscreen => {
            let (shots, _) = grab_with(cx, false, false, Some(cursor_on)).await?;
            captured(&shots.iter().map(|s| s.monitor.logical).collect::<Vec<_>>(), &task, cx);
            let img = cx.background_spawn(async move { captare_capture::stitch_all(&shots) }).await;
            let img = at_capture_resolution(img, &task, cx).await;
            process_image(img, meta, task, cx).await
        }
        CaptureKind::ActiveMonitor | CaptureKind::Monitor(_) => {
            wait_for_overlay_to_go(cx).await;
            let image = cx
                .background_spawn(async move {
                    AppState::with_capturer(&cap, backend, |c| {
                        let idx = match kind {
                            CaptureKind::Monitor(i) => i as usize,
                            // The monitor under the pointer; where the desktop doesn't tell
                            // the pointer position (sway, niri, GNOME, …), the one with the
                            // focused window.
                            _ => {
                                let monitors = c.layout()?.monitors;
                                let point = c.cursor_position().or_else(|| {
                                    let w = c.active_window().ok().flatten()?;
                                    (!w.logical.is_empty()).then(|| (w.logical.x + w.logical.w / 2, w.logical.y + w.logical.h / 2))
                                });
                                let found = point.and_then(|(x, y)| monitors.iter().position(|m| m.logical.contains(x, y)));
                                if found.is_none() {
                                    log::warn!("{t}cannot tell the active monitor (pointer or focused window at {point:?}); capturing the primary one");
                                }
                                found.or_else(|| monitors.iter().position(|m| m.primary)).unwrap_or(0)
                            }
                        };
                        log::debug!("{t}capturing monitor {}", idx + 1);
                        // Only this monitor is waited for (another one may be frozen).
                        let shot = c.capture_monitor(idx, cursor_on)?;
                        Ok((shot.image, shot.monitor.logical))
                    })
                })
                .await?;
            let (image, area) = image;
            captured(&[area], &task, cx);
            let image = at_capture_resolution(image, &task, cx).await;
            process_image(image, CaptureMeta { area: Some(area), monitor: true, ..meta }, task, cx).await
        }
        CaptureKind::ActiveWindow | CaptureKind::CustomWindow => {
            let title = (kind == CaptureKind::CustomWindow).then(|| cx.update(|cx| AppState::config(cx).capture.custom_window.clone()));
            let (shadow, see_through) = cx.update(|cx| {
                let c = task.capture.clone().unwrap_or_else(|| (&AppState::config(cx).capture).into());
                (c.window_shadow, c.window_transparent)
            });
            let shot = cx
                .background_spawn(async move {
                    AppState::with_capturer(&cap, backend, |c| {
                        c.set_window_shadow(shadow);
                        let shot = match title {
                            Some(t) => c.capture_window_named(&t, cursor_on, deco)?,
                            None => c.capture_active_window(cursor_on, deco)?,
                        };
                        Ok(if see_through { with_alpha(shot, shadow) } else { shot })
                    })
                })
                .await?;
            match &shot.info {
                Some(w) => log::debug!("{t}captured the window \"{}\" ({}), decorations {}, shadow {}", w.title, w.app_id, if deco { "on" } else { "off" }, if shadow { "on" } else { "off" }),
                None => log::debug!("{t}captured the active window; the desktop doesn't tell which"),
            }
            captured(&shot.info.iter().map(|w| w.logical).collect::<Vec<_>>(), &task, cx);
            let meta = CaptureMeta { window: shot.info.clone(), ..Default::default() };
            let image = at_capture_resolution(shot.image, &task, cx).await;
            process_image(image, meta, task, cx).await
        }
    }
}

/// A captured window with its own transparency, where that can be had.
pub(crate) fn with_alpha(mut shot: captare_capture::WindowShot, shadow: bool) -> captare_capture::WindowShot {
    if let Some(img) = shot.info.as_ref().and_then(|w| captare_capture::window_with_alpha(&w.id, &shot.image, shadow)) {
        shot.image = img;
    }
    shot
}

/// `image` at the Resolution set for screenshots (Capture settings of `task`): the screen's
/// own pixels, or enlarged so small captures stay sharp where they are shown large.
pub(crate) async fn at_capture_resolution(image: RgbaImage, task: &TaskSettings, cx: &mut AsyncApp) -> RgbaImage {
    use captare_core::config::{CaptureResolution, ResolutionFilter};
    let (res, filter) = cx.update(|cx| {
        let c = task.capture.clone().unwrap_or_else(|| (&AppState::config(cx).capture).into());
        (c.resolution, c.resolution_filter)
    });
    if res == CaptureResolution::Native {
        return image;
    }
    let t = trail::current();
    cx.background_spawn(async move {
        let at = std::time::Instant::now();
        match captare_image::tools::upscale(&image, res.factor(), filter == ResolutionFilter::Sharp) {
            Some(big) => {
                log::debug!("{t}enlarged {}×{} to {}×{} ({filter:?}, {} ms)", image.width(), image.height(), big.width(), big.height(), ms(at));
                big
            }
            None => image,
        }
    })
    .await
}

/// A screenshot was just taken: the shutter sound and the "screenshot taken" animation
/// over `areas` (each when turned on). Only real captures get them, not images from the
/// editor, pins, tools or watch folders that also go through [`process_image`].
fn captured(areas: &[Rect], task: &TaskSettings, cx: &mut AsyncApp) {
    cx.update(|cx| {
        let c = task.capture.clone().unwrap_or_else(|| (&AppState::config(cx).capture).into());
        if c.play_shutter_sound {
            play_for(task, captare_tools::sound::Sound::Shutter, cx);
        }
        crate::ui::capture_flash::show(areas, c.capture_animation, cx);
    });
}

/// `captare capture region -o …`: let the user select, then hand the image to the CLI
/// as a private PNG in the runtime directory (no after-capture tasks run here).
pub fn select(kind: CaptureKind, ov: CaptureOverrides, reply: Responder, cx: &mut App) {
    let t = Task::start();
    if AppState::get(cx).overlay_open {
        log::warn!("{t}selection not started: a capture overlay is already open");
        return reply.send(Reply::error("a capture overlay is already open"));
    }
    // As for captures: the screen grab would land in the scrolling capture's frames.
    if crate::ui::scroll_capture::running() {
        log::warn!("{t}selection not started: a scrolling capture is running");
        return reply.send(Reply::error("a scrolling capture is running"));
    }
    let show_cursor = AppState::config(cx).capture.show_cursor;
    log::info!("{t}selection {} for the command line", HotkeyActionId(kind));
    t.spawn(cx, async move |cx| {
        if let Some(d) = ov.delay.filter(|d| *d > 0.0) {
            cx.background_executor().timer(std::time::Duration::from_secs_f32(d.min(300.0))).await;
        }
        let cursor_on = ov.cursor.unwrap_or(show_cursor);
        let selected = match kind {
            CaptureKind::LastRegion | CaptureKind::CustomRegion => match stored_region(kind, cursor_on, cx).await {
                Ok(Some((image, _))) => Ok(Some(image)),
                Ok(None) => select_region(CaptureKind::Region, cursor_on, None, cx).await.map(|s| s.map(|s| s.image)),
                Err(e) => Err(e),
            },
            CaptureKind::Region | CaptureKind::RegionFreehand | CaptureKind::RegionEllipse | CaptureKind::RegionTransparent | CaptureKind::WindowPick => {
                select_region(kind, cursor_on, None, cx).await.map(|s| s.map(|s| s.image))
            }
            other => Err(anyhow!("{} is not an interactive capture", HotkeyActionId(other))),
        };
        let r = match selected {
            Ok(None) => {
                log::info!("{t}selection cancelled");
                Reply::cancelled()
            }
            Ok(Some(image)) => match cx.background_spawn(async move { write_selection(&image) }).await {
                Ok(v) => {
                    log::info!("{t}selected {}×{}; handed over in {}", v.width, v.height, v.image.display());
                    Reply::data(v)
                }
                Err(e) => {
                    log::error!("{t}the selection can't be handed over: {e:#}");
                    Reply::error(format!("{e:#}"))
                }
            },
            Err(e) => {
                log::error!("{t}selecting failed: {e:#}");
                Reply::error(format!("{e:#}"))
            }
        };
        reply.send(r);
    })
    .detach();
}

struct HotkeyActionId(CaptureKind);
impl std::fmt::Display for HotkeyActionId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&captare_core::HotkeyAction::Capture(self.0).id())
    }
}

/// The selection handed to the CLI.
#[derive(Debug, Clone, PartialEq, Serialize, serde::Deserialize)]
pub struct Selection {
    pub image: PathBuf,
    pub width: u32,
    pub height: u32,
}

/// Directory for selections handed to the CLI (private, in the runtime dir).
pub fn selections_dir() -> PathBuf {
    paths::runtime_dir().join("selections")
}

fn write_selection(image: &RgbaImage) -> anyhow::Result<Selection> {
    use std::io::Write as _;
    let dir = selections_dir();
    fsutil::ensure_private_dir(&dir)?;
    // Selections a CLI never collected (it was interrupted) don't pile up.
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            let stale = e.metadata().ok().and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok()).is_some_and(|a| a.as_secs() > 600);
            if stale && e.file_type().is_ok_and(|t| t.is_file()) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    let png = captare_image::encode::encode_png(image)?;
    let path = dir.join(format!("{:016x}.png", rand::random::<u64>()));
    let mut f = fsutil::create_private_file(&path)?;
    f.write_all(&png)?;
    f.sync_all()?;
    Ok(Selection { image: path, width: image.width(), height: image.height() })
}

/// A stored (last / custom) region limited to the monitors; `None` when it is empty or
/// entirely off-screen.
pub(crate) fn checked_region(layout: &captare_core::Layout, rect: Rect) -> Option<Rect> {
    if rect.w <= 0 || rect.h <= 0 {
        return None;
    }
    Some(layout.clamp(&rect)).filter(|r| !r.is_empty())
}

#[cfg(test)]
mod capture_tests {
    use super::*;

    #[test]
    fn a_region_is_named_after_the_program_it_shows_most_of() {
        let win = |app: &str, pid: u32, r: Rect| WindowInfo { id: app.into(), title: app.into(), app_id: app.into(), logical: r, pid: Some(pid), active: false, part: false };
        let name = |list: &[WindowInfo], area, skip| window_in(list, area, skip).map(|w| w.app_id);
        let list = [win("captare", 1, Rect::new(0, 0, 300, 300)), win("editor", 2, Rect::new(200, 0, 600, 600)), win("browser", 3, Rect::new(0, 0, 1600, 900))];
        assert_eq!(name(&list, Rect::new(400, 100, 200, 200), None).as_deref(), Some("editor"));
        // Mostly beside the editor, although that is above.
        assert_eq!(name(&list, Rect::new(700, 100, 800, 300), None).as_deref(), Some("browser"));
        // What another window covers isn't shown.
        assert_eq!(name(&list, Rect::new(0, 0, 300, 300), None).as_deref(), Some("captare"));
        assert_eq!(name(&list, Rect::new(0, 0, 300, 300), Some(1)).as_deref(), Some("browser"));
        // On a monitor left of the main one, and nothing there.
        assert_eq!(name(&[win("player", 4, Rect::new(-1920, 0, 1920, 1080))], Rect::new(-500, 10, 50, 50), None).as_deref(), Some("player"));
        assert_eq!(name(&list, Rect::new(3000, 0, 100, 100), None), None);
        // The content area listed before its window isn't a window of its own.
        let part = WindowInfo { part: true, app_id: "part".into(), ..list[2].clone() };
        assert_eq!(name(&[part, list[2].clone()], Rect::new(0, 0, 100, 100), None).as_deref(), Some("browser"));
    }

    #[test]
    fn a_workflow_with_its_own_settings_decides_about_the_cursor() {
        let mut config = Config::default();
        config.capture.show_cursor = true;
        let workflow = |name: &str, task: Option<TaskSettings>| captare_core::Workflow { name: name.into(), action: captare_core::HotkeyAction::Capture(CaptureKind::Fullscreen), shortcut: None, enabled: true, task };
        config.workflows = vec![
            workflow("own, off", Some(TaskSettings { show_cursor: false, ..TaskSettings::default() })),
            workflow("own, on", Some(TaskSettings { show_cursor: true, ..TaskSettings::default() })),
            workflow("global", None),
        ];
        assert!(!shows_cursor(&config, Some("own, off")), "the workflow turned it off");
        assert!(shows_cursor(&config, Some("own, on")));
        assert!(shows_cursor(&config, Some("global")));
        assert!(shows_cursor(&config, None));
        config.capture.show_cursor = false;
        assert!(shows_cursor(&config, Some("own, on")), "the workflow turned it on");
        assert!(!shows_cursor(&config, Some("global")) && !shows_cursor(&config, None));
    }

    #[test]
    fn stored_regions_are_limited_to_the_screen() {
        // One 1920×1080 panel at 125 %: 1536×864 logical.
        let m = captare_core::Monitor {
            logical: Rect::new(0, 0, 1536, 864),
            physical_width: 1920,
            physical_height: 1080,
            scale: 1.25,
            primary: true,
            name: "eDP-1".into(),
            description: String::new(),
            refresh_mhz: 60000,
        };
        let layout = captare_core::Layout { monitors: vec![m] };
        assert_eq!(checked_region(&layout, Rect::new(10, 20, 300, 200)), Some(Rect::new(10, 20, 300, 200)));
        assert_eq!(checked_region(&layout, Rect::new(1400, 800, 400, 300)), Some(Rect::new(1400, 800, 136, 64)));
        assert_eq!(checked_region(&layout, Rect::new(2000, 0, 100, 100)), None);
        assert_eq!(checked_region(&layout, Rect::new(10, 10, 0, 50)), None);
    }
}

/// Open the overlay and wait for the user.
pub async fn run_overlay(mode: OverlayMode, shots: Arc<Vec<MonitorShot>>, windows: Vec<WindowInfo>, cx: &mut AsyncApp) -> Option<overlay::OverlayResult> {
    let settings = cx.update(|cx| AppState::config(cx).region.clone());
    run_overlay_with(mode, shots, windows, settings, cx).await
}

/// [`run_overlay`] with a workflow's own region settings.
pub async fn run_overlay_with(
    mode: OverlayMode,
    shots: Arc<Vec<MonitorShot>>,
    windows: Vec<WindowInfo>,
    settings: captare_core::config::RegionSettings,
    cx: &mut AsyncApp,
) -> Option<overlay::OverlayResult> {
    run_overlay_cursor(mode, shots, windows, settings, overlay::OverlayCursor::default(), cx).await
}

/// [`run_overlay_with`] with the mouse cursor's own layer (the Include Mouse Cursor toggle).
pub async fn run_overlay_cursor(
    mode: OverlayMode,
    shots: Arc<Vec<MonitorShot>>,
    windows: Vec<WindowInfo>,
    settings: captare_core::config::RegionSettings,
    mouse: overlay::OverlayCursor,
    cx: &mut AsyncApp,
) -> Option<overlay::OverlayResult> {
    // Only the monitor the mouse is on (not where it isn't known).
    let shots = if settings.one_monitor && shots.len() > 1 && mode != OverlayMode::Ruler {
        let at = cx.background_spawn(async { captare_capture::cursor_logical() }).await;
        match at.and_then(|(x, y)| shots.iter().find(|s| s.monitor.logical.contains(x, y))) {
            Some(s) => Arc::new(vec![s.clone()]),
            None => shots,
        }
    } else {
        shots
    };
    let rx = cx.update(|cx| {
        // One overlay at a time (e.g. a delayed capture finishing while another is open).
        if AppState::get(cx).overlay_open {
            log::warn!("{}overlay already open; ignoring another {mode:?} overlay", trail::current());
            return None;
        }
        AppState::get_mut(cx).overlay_open = true;
        Some(overlay::open(mode, shots, windows, settings, mouse, cx))
    })?;
    let opened = std::time::Instant::now();
    let res = rx.await.ok().flatten();
    let t = trail::current();
    match &res {
        Some(r) => log::info!(
            "{t}{mode:?} overlay: selected {}×{} at {},{}{}{}{} after {} ms, then {:?}",
            r.region.w,
            r.region.h,
            r.region.x,
            r.region.y,
            r.window.as_ref().map(|w| format!(" (window \"{}\")", w.title)).unwrap_or_default(),
            if r.extra_regions.is_empty() { String::new() } else { format!(" and {} more regions", r.extra_regions.len()) },
            if r.annotations.is_empty() { String::new() } else { format!(", {} annotations", r.annotations.len()) },
            ms(opened),
            r.action
        ),
        None => log::info!("{t}{mode:?} overlay closed without a selection after {} ms", ms(opened)),
    }
    if let Ok(mut g) = OVERLAY_CLOSED_AT.lock() {
        *g = Some(std::time::Instant::now());
    }
    cx.update(|cx| AppState::get_mut(cx).overlay_open = false);
    res
}

/// When the last overlay closed, and how long a screen grab waits after that for the
/// compositor to take its surfaces off screen.
/// It is taken when the selection is made, but the surfaces fade for up to 170 ms more
/// before they are removed (`CAPTURE_FADE_MS` in the overlay): the wait covers that fade
/// and then the 150 ms the compositor needs.
static OVERLAY_CLOSED_AT: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
const OVERLAY_SETTLE: std::time::Duration = std::time::Duration::from_millis(170 + 150);

/// Copy and Pin to Screen in the selection's toolbar: `one` instead of the task list, but
/// the picture is still saved when "Save Image to File" is on, or when it is saved because
/// it can't be uploaded (`no_uploads`).
fn only_and_save(one: AfterCaptureTask, tasks: &[AfterCaptureTask], no_uploads: bool) -> Vec<AfterCaptureTask> {
    let save = AfterCaptureTask::SaveImageToFile;
    let tasks = if no_uploads { AfterCaptureTask::without_uploads(tasks) } else { tasks.to_vec() };
    [one].into_iter().chain(tasks.contains(&save).then_some(save)).collect()
}

/// [`only_and_save`] for a capture with `task`, as uploading is set now.
pub fn only_and_save_for(one: AfterCaptureTask, task: &TaskSettings, cx: &App) -> Vec<AfterCaptureTask> {
    only_and_save(one, &task.after_capture, task.image_destination.is_empty() || AppState::config(cx).upload.off())
}

/// A capture was copied in the editor, which was then closed: save what was copied when
/// saving is on. Nothing else of `task` runs.
pub async fn save_copied(doc: captare_image::annotate::Document, meta: CaptureMeta, mut task: TaskSettings, cx: &mut AsyncApp) -> anyhow::Result<Outcome> {
    let t = trail::current();
    let save = AfterCaptureTask::SaveImageToFile;
    if !cx.update(|cx| only_and_save_for(AfterCaptureTask::CopyImageToClipboard, &task, cx)).contains(&save) {
        log::info!("{t}closed the editor after copying the image; saving is off");
        return Ok(Outcome::cancelled());
    }
    log::info!("{t}closed the editor after copying the image: it is saved");
    task.after_capture = vec![save];
    let image = cx.background_spawn(async move { doc.render() }).await;
    Box::pin(process_image(image, meta, task, cx)).await
}

async fn quick_action(action: QuickAction, image: RgbaImage, meta: CaptureMeta, mut task: TaskSettings, cx: &mut AsyncApp) -> anyhow::Result<Outcome> {
    use AfterCaptureTask as T;
    // The overlay flashes the selection itself while closing.
    captured(&[], &task, cx);
    match action {
        QuickAction::Default => {}
        QuickAction::Copy => task.after_capture = cx.update(|cx| only_and_save_for(T::CopyImageToClipboard, &task, cx)),
        QuickAction::Save => task.after_capture = vec![T::SaveImageToFile, T::CopyFilePathToClipboard],
        QuickAction::Upload => {
            cx.update(|cx| uploader_off(&task, DataKind::Image, cx));
            task.after_capture = vec![T::SaveImageToFile, T::UploadImage]
        }
        QuickAction::Edit => {
            task.after_capture.retain(|t| *t != T::AnnotateImage);
            task.after_capture.insert(0, T::AnnotateImage);
        }
        QuickAction::Pin => task.after_capture = cx.update(|cx| only_and_save_for(T::PinToScreen, &task, cx)),
        QuickAction::Ocr => task.after_capture = vec![T::PerformOcr],
        QuickAction::Qr => task.after_capture = vec![T::ScanQrCode],
    }
    // A pin shows the area where it was, and text and codes are read from the screen's
    // own pixels: only pictures that are kept are enlarged.
    let image = match action {
        QuickAction::Pin | QuickAction::Ocr | QuickAction::Qr => image,
        _ => at_capture_resolution(image, &task, cx).await,
    };
    process_image(image, meta, task, cx).await
}

/// Run `image` through `task`'s after-capture steps on a detached task; a failure is
/// reported as an error notification titled `error_title`.
pub fn spawn_process_image(image: RgbaImage, task: TaskSettings, error_title: &'static str, cx: &mut App) {
    Task::start().spawn(cx, async move |cx| {
        if let Err(e) = process_image(image, CaptureMeta { made: true, ..Default::default() }, task, cx).await {
            cx.update(|cx| error(error_title, &e, cx));
        }
    })
    .detach();
}

/// Save `image` and upload it with the default task settings (the "Upload" buttons of
/// the editor and tool windows). `uploaded` runs when the upload has succeeded.
pub fn upload_image(image: RgbaImage, uploaded: impl FnOnce(&mut App) + 'static, cx: &mut App) {
    if uploads_off(cx) {
        return;
    }
    let mut task = AppState::config(cx).task.clone();
    if uploader_off(&task, DataKind::Image, cx) {
        return;
    }
    task.after_capture = vec![AfterCaptureTask::SaveImageToFile, AfterCaptureTask::UploadImage];
    Task::start().spawn(cx, async move |cx| {
        let r = process_image(image, CaptureMeta { made: true, ..Default::default() }, task, cx).await;
        cx.update(|cx| match r {
            Ok(o) if o.host.is_some() => uploaded(cx),
            Ok(_) => {}
            Err(e) => error(tr("Upload failed"), &e, cx),
        });
    })
    .detach();
}

/// Run the after-capture tasks on an image.
pub async fn process_image(image: RgbaImage, meta: CaptureMeta, task: TaskSettings, cx: &mut AsyncApp) -> anyhow::Result<Outcome> {
    let t = Task::current_or_new();
    let started = std::time::Instant::now();
    log::info!("{t}image {}×{}{}; after-capture tasks: {:?}", image.width(), image.height(), meta.window.as_ref().map(|w| format!(" of \"{}\"", w.title)).unwrap_or_default(), task.after_capture);
    let r = t.follow(after_capture(image, meta, task, cx)).await;
    match &r {
        Ok(o) => log_outcome(t, o, started),
        // The caller reports it.
        Err(_) => log::debug!("{t}stopped by an error after {} ms", ms(started)),
    }
    r
}

/// How a task ended.
fn log_outcome(t: Task, o: &Outcome, started: std::time::Instant) {
    if o.cancelled {
        return log::info!("{t}cancelled after {} ms", ms(started));
    }
    log::info!(
        "{t}{} after {} ms: {}, {}, {}",
        if o.errors.is_empty() { "finished" } else { "finished with errors" },
        ms(started),
        o.file.as_ref().map_or("no file kept".to_string(), |f| format!("file {}", f.display())),
        o.host.as_ref().map_or("not uploaded".to_string(), |h| format!("uploaded to {h}")),
        o.history_id.map_or("not in the history".to_string(), |id| format!("history entry {id}"))
    );
}

async fn after_capture(image: RgbaImage, meta: CaptureMeta, task: TaskSettings, cx: &mut AsyncApp) -> anyhow::Result<Outcome> {
    use crate::ui::editor::Edited;
    use AfterCaptureTask as T;
    let t = trail::current();
    let mut image = image;
    let mut task = task;
    let region = meta.window.is_none() && meta.area.is_some() && !meta.made && !meta.monitor;
    if meta.window.is_some() {
        task.named_for_window();
    }

    // Let the user pick the tasks for this capture (ShareX quick task menu / after-capture window).
    let quick = task.after_capture.contains(&T::ShowQuickTaskMenu);
    if quick || task.after_capture.contains(&T::ShowAfterCaptureWindow) {
        let img = Arc::new(image);
        let tasks = task.after_capture.clone();
        let rx = cx.update(|cx| crate::ui::task_windows::after_capture_window(img.clone(), tasks, quick, cx));
        let chosen = rx.await.ok().flatten();
        image = Arc::try_unwrap(img).unwrap_or_else(|a| (*a).clone());
        match chosen {
            Some(tasks) => {
                log::info!("{t}tasks chosen in the window: {tasks:?}");
                if tasks.contains(&T::UploadImage) {
                    cx.update(|cx| uploader_off(&task, DataKind::Image, cx));
                }
                task.after_capture = tasks
            }
            None => {
                log::debug!("{t}the window with the tasks was closed");
                return Ok(Outcome::cancelled());
            }
        }
    }
    if task.image_destination.is_empty() || cx.update(|cx| AppState::config(cx).upload.off()) {
        task.after_capture = without_uploads(t, &task.after_capture);
    }
    let task = task;
    let has = |t: T| task.after_capture.contains(&t);

    if has(T::AddImageEffects) && (region || !task.effects_region_only) {
        let preset = cx.update(|cx| {
            let c = AppState::config(cx);
            if task.effects_random && !c.effect_presets.is_empty() {
                let n = uuid::Uuid::new_v4().as_u128() % c.effect_presets.len() as u128;
                return c.effect_presets.get(n as usize).cloned();
            }
            task.effects_preset.as_deref().and_then(|n| c.effect_preset(n)).or(c.effect_presets.first()).cloned()
        });
        match preset {
            Some(p) => {
                let at = std::time::Instant::now();
                if !task.effects_random && task.effects_preset.as_ref().is_some_and(|n| *n != p.name) {
                    log::warn!("{t}there is no effects preset {:?}; using {:?}", task.effects_preset.as_deref().unwrap_or_default(), p.name);
                }
                let what = format!("{:?} ({} effects)", p.name, p.active().len());
                if task.effects_window {
                    match cx.update(|cx| crate::ui::effects::ask(image.clone(), p, cx)).await {
                        Ok(changed) => image = changed,
                        // Closed: the capture goes on as it is.
                        Err(_) => log::info!("{t}the effects window was closed; no effects"),
                    }
                } else {
                    image = cx.background_spawn(async move { captare_image::effects::apply(image, &p.active()) }).await;
                }
                log::debug!("{t}effects preset {what} applied, now {}×{} ({} ms)", image.width(), image.height(), ms(at));
            }
            None => {
                log::warn!("{t}no image effects preset; the image stays as it is");
                cx.update(|cx| notify_text_for(&task, tr("No image effects preset"), tr("Create one under Image Effects; the capture was kept unchanged."), cx))
            }
        }
    }
    if has(T::BeautifyImage) {
        let preset = cx.update(|cx| {
            let c = AppState::config(cx);
            c.effect_preset(&c.beautify_preset).or(c.effect_preset("Showcase")).cloned()
        });
        match preset {
            Some(p) => {
                let at = std::time::Instant::now();
                let name = p.name.clone();
                image = cx.background_spawn(async move { captare_image::effects::apply(image, &p.active()) }).await;
                log::debug!("{t}beautified with {name:?}, now {}×{} ({} ms)", image.width(), image.height(), ms(at));
            }
            None => {
                log::warn!("{t}no beautify preset; the image stays as it is");
                cx.update(|cx| notify_text_for(&task, tr("No beautify preset"), tr("Pick one on the After Capture page; the capture was kept unchanged."), cx))
            }
        }
    }
    if has(T::OpenInPhotoEditor) {
        let rx = cx.update(|cx| crate::ui::tools_more::photo_editor_for(image, cx));
        match rx.await {
            Ok(Edited::Done(img)) => image = img,
            Ok(Edited::Copied(doc)) => return save_copied(*doc, meta, task, cx).await,
            _ => {
                log::info!("{t}closed the photo editor without using the image");
                return Ok(Outcome::cancelled());
            }
        }
        log::debug!("{t}back from the photo editor, {}×{}", image.width(), image.height());
    }
    if has(T::AnnotateImage) {
        let rx = cx.update(|cx| crate::ui::editor::open(image, crate::ui::editor::EditorMode::Pipeline, cx));
        match rx.await {
            Ok(Edited::Done(img)) => image = img,
            Ok(Edited::Copied(doc)) => return save_copied(*doc, meta, task, cx).await,
            _ => {
                log::info!("{t}closed the editor without using the image");
                return Ok(Outcome::cancelled());
            }
        }
        log::debug!("{t}back from the editor, {}×{}", image.width(), image.height());
    }
    let image = Arc::new(image);
    // The workflow's own folder and image settings, where it has them.
    let config = cx.update(|cx| AppState::config(cx).with_task(&task));
    let note = config.history.enabled && config.history.note_windows && !meta.made;
    let named = window_names(&task, note, meta.window, meta.area, cx).await;
    let ctx = NameContext { width: Some(image.width()), height: Some(image.height()), auto_increment: config.output.auto_increment + 1, name: meta.name, ..named };
    cx.update(|cx| AppState::update_config(cx, |c| c.output.auto_increment += 1));

    // Told about when it takes a while: a very large picture, a slow disk or network folder.
    let saving = has(T::SaveImageToFile).then(|| cx.update(|cx| crate::ui::progress::saving(tr("Screenshot"), progress_settings(&task, cx), cx)));
    // Encode once in the background (PNG for clipboard is done separately and fast).
    let enc = {
        let img = image.clone();
        let c = config.clone();
        cx.background_spawn(t.follow(async move { headless::encode(&img, &c) })).await?
    };
    let ext = enc.format.extension();
    let (keep_file, needs_file) = file_needs(&task.after_capture);

    let mut image_copied = false;
    if has(T::CopyImageToClipboard) {
        let at = std::time::Instant::now();
        let img = image.clone();
        let r = cx
            .background_spawn(async move {
                let png = captare_image::encode::encode_png(&img)?;
                captare_capture::clipboard::set_image_png(png)
            })
            .await;
        // A clipboard failure must not cost the user the saved file / upload.
        match r {
            Ok(()) => {
                image_copied = true;
                log::info!("{t}image copied to the clipboard ({} ms)", ms(at))
            }
            Err(e) => cx.update(|cx| error(tr("Copying image to clipboard failed"), &e, cx)),
        }
    }

    // Decide where the file goes. `written` lists every file kept on disk (for
    // "Delete file after upload"); `saved` is the one the later tasks use.
    let mut saved: Option<PathBuf> = None;
    let mut written: Vec<PathBuf> = Vec::new();
    let mut temporary = false;
    // Not being able to save must not cost the user the capture or the other tasks.
    let mut save_error: Option<String> = None;
    // Not saved because its name is taken: neither are the tasks that need the file run.
    let mut skipped = false;
    if has(T::SaveImageToFile) {
        (saved, save_error, skipped) = save_capture(&task, &ctx, ext, &enc.bytes, &config, cx).await;
        written.extend(saved.clone());
    }
    drop(saving);
    if has(T::SaveImageToFileAs) {
        let suggested = format!("{}.{ext}", naming::file_name(&task.filename_template, &ctx));
        let ext_s = ext.to_string();
        let chosen = cx.background_spawn(async move { crate::ui::dialogs::save_file_dialog(tr("Save Screenshot"), &suggested, &[(tr("Image"), &[ext_s.as_str()])]) }).await;
        match chosen {
            Ok(Some(p)) => {
                let (to, format) = save_as_target(p, enc.format);
                let (bytes, img, c) = (enc.bytes.clone(), image.clone(), config.clone());
                let r = cx
                    .background_spawn(async move {
                        // A different extension typed in the dialog gets that format.
                        let bytes = if format == enc.format {
                            bytes
                        } else {
                            let o = &c.output;
                            Arc::new(captare_image::encode::encode(
                                &img,
                                &captare_image::encode::EncodeOptions { format, jpeg_quality: o.jpeg_quality, png_compression: o.png_compression },
                            )?)
                        };
                        to.write(&bytes)
                    })
                    .await;
                match r {
                    Ok(p) => {
                        log::info!("{t}saved to {} ({}), as chosen", p.display(), format.extension());
                        written.push(p.clone());
                        saved = Some(p);
                    }
                    Err(e) => cx.update(|cx| error(tr("Saving the screenshot failed"), &e, cx)),
                }
            }
            Ok(None) => log::info!("{t}not saved: the dialog was cancelled"),
            Err(e) => cx.update(|cx| error(tr("Save As failed"), &e, cx)),
        }
    }
    if saved.is_none() && needs_file && !skipped {
        // Copy file / path / folder and Show in file manager hand the file itself to the
        // user, so it is kept in the screenshots folder; upload, print and custom actions
        // only need a temporary copy.
        if keep_file && save_error.is_none() {
            (saved, save_error, skipped) = save_capture(&task, &ctx, ext, &enc.bytes, &config, cx).await;
            written.extend(saved.clone());
        } else {
            // Temporary copies skip the subfolder: no empty folders pile up in the runtime dir.
            let flat = TaskSettings { subfolder_template: String::new(), ..task.clone() };
            let (ctx, bytes) = (ctx.clone(), enc.bytes.clone());
            let r = cx
                .background_spawn(async move {
                    let base = paths::runtime_dir().join("captures");
                    fsutil::ensure_private_dir(&base)?;
                    anyhow::Ok(fsutil::write_unique(&headless::output_path(&flat, &ctx, ext, &base)?, &bytes)?)
                })
                .await;
            match r {
                Ok(p) => {
                    log::debug!("{t}temporary copy for the next tasks in {}", p.display());
                    temporary = true;
                    saved = Some(p);
                }
                // Said already when saving failed too.
                Err(e) if save_error.is_some() => log::warn!("{t}no temporary copy either: {e:#}"),
                Err(e) => {
                    save_error = Some(format!("{e:#}"));
                    cx.update(|cx| error(tr("Saving the screenshot failed"), &e, cx));
                }
            }
        }
    }

    // History entry (+ local thumbnail).
    let mut entry =
        HistoryEntry::new(EntryKind::Image, saved.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "Screenshot".into()));
    entry.file_path = saved.clone().filter(|_| !temporary);
    entry.width = Some(image.width());
    entry.height = Some(image.height());
    entry.size = Some(enc.bytes.len() as u64);
    if note {
        entry.of_window(&ctx);
    }
    // Only read (text, a QR code): what is found gets the entry, not a picture nobody kept.
    let read_only = only_reads(&task.after_capture);
    if read_only {
        log::debug!("{t}the picture is only read: not in the history itself");
    } else {
        entry.id = record_history(&entry, Some(image.clone()), cx).await.unwrap_or(0);
    }
    let mut found: Vec<(i64, Option<PathBuf>)> = Vec::new();
    // (The Recognize Text task keeps what it finds too.)
    if entry.id > 0 && config.history.read_text && !has(T::PerformOcr) {
        let (image, file, ocr) = (image.clone(), entry.file_path.clone(), config.ocr.clone());
        cx.update(|cx| crate::ui::reading::later(entry.id, image, file, ocr, cx));
    }

    // Saved nowhere, not even in Captare's own folder: kept for the alert's Try Again.
    if saved.is_none()
        && !skipped
        && keep_file
        && let Some(err) = &save_error
    {
        let id = keep_unsaved(Unsaved { entry: entry.id, task: task.clone(), ctx: ctx.clone(), ext, bytes: enc.bytes.clone(), dir: config.output.screenshots_dir.clone() });
        cx.update(|cx| alert_unsaved(id, err, cx));
    }

    let small = |o: &captare_core::config::OutputSettings| {
        o.thumbnail_skip_small && (o.thumbnail_width == 0 || image.width() <= o.thumbnail_width) && (o.thumbnail_height == 0 || image.height() <= o.thumbnail_height)
    };
    if has(T::SaveThumbnailToFile) && !small(&config.output) {
        // Next to the saved file, or in the screenshots folder under the file name
        // template when the image itself is not kept (as in ShareX).
        let kept = saved.clone().filter(|_| !temporary);
        let tp = match kept {
            Some(p) => Ok(p),
            None => headless::output_path(&task, &ctx, "png", &config.output.screenshots_dir),
        }
        .map(|p| thumbnail_file(&p, &config.output.thumbnail_suffix));
        let img = image.clone();
        let (tw, th) = (config.output.thumbnail_width, config.output.thumbnail_height);
        let r = match tp {
            Ok(tp) => {
                cx.background_spawn(async move {
                    let t = captare_image::encode::thumbnail(&img, tw, th);
                    let png = captare_image::encode::encode_png(&t)?;
                    fsutil::write_unique(&tp, &png).map_err(anyhow::Error::from)
                })
                .await
            }
            Err(e) => Err(e),
        };
        match r {
            Ok(p) => log::debug!("{t}thumbnail saved to {}", p.display()),
            Err(e) => cx.update(|cx| error(tr("Saving the thumbnail failed"), &e, cx)),
        }
    }
    if let Some(p) = &saved {
        if has(T::CopyFileToClipboard) {
            let p = p.clone();
            match cx.background_spawn(async move { captare_capture::clipboard::set_files(vec![p]) }).await {
                Ok(()) => log::debug!("{t}file copied to the clipboard"),
                Err(e) => cx.update(|cx| error(tr("Copying the file to the clipboard failed"), &e, cx)),
            }
        }
        if has(T::CopyFilePathToClipboard) {
            let s = p.display().to_string();
            match cx.background_spawn(async move { captare_capture::clipboard::set_text(s) }).await {
                Ok(()) => log::debug!("{t}file path copied to the clipboard"),
                Err(e) => cx.update(|cx| error(tr("Copying the file path failed"), &e, cx)),
            }
        }
        if has(T::CopyFolderPathToClipboard)
            && let Some(dir) = p.parent()
        {
            let s = dir.display().to_string();
            match cx.background_spawn(async move { captare_capture::clipboard::set_text(s) }).await {
                Ok(()) => log::debug!("{t}folder path copied to the clipboard"),
                Err(e) => cx.update(|cx| error(tr("Copying the folder path failed"), &e, cx)),
            }
        }
        if has(T::SendImageToPrinter) {
            let p2 = p.clone();
            let deleted_soon = temporary || has(T::DeleteFileAfterUpload);
            let how = cx.update(|cx| AppState::config(cx).print.clone());
            match cx.background_spawn(async move { crate::ui::task_windows::print_picture(&p2, &how, deleted_soon) }).await {
                Ok(false) => log::info!("{t}not printed: cancelled"),
                Ok(true) => {
                    log::info!("{t}sent to the printer");
                    cx.update(|cx| notify_text_for(&task, tr("Sent to printer"), p.display().to_string(), cx))
                }
                Err(e) => cx.update(|cx| error(tr("Printing failed"), &e, cx)),
            }
        }
        if has(T::RunActions) {
            run_actions(&config, p, cx).await;
        }
    }

    if has(T::PinToScreen) {
        let img = (*image).clone();
        cx.update(|cx| crate::ui::pin::open(img, None, cx));
    }
    if has(T::PerformOcr) {
        let at = std::time::Instant::now();
        let img = image.clone();
        let ocr = config.ocr.clone();
        let lines = cx.background_spawn(async move { captare_tools::ocr::read(&img, &ocr) }).await;
        match lines {
            Ok(lines) => {
                let text = captare_tools::ocr::text_of(&lines, config.ocr.single_line);
                log::info!("{t}text recognized: {} characters ({} ms)", text.chars().count(), ms(at));
                if entry.id > 0 && !text.trim().is_empty() {
                    keep_recognized_text(entry.id, text.clone(), cx).await;
                }
                if config.ocr.copy_to_clipboard && !text.trim().is_empty() {
                    let copy = text.clone();
                    if let Err(e) = cx.background_spawn(async move { captare_capture::clipboard::set_text(copy) }).await {
                        log::warn!("{t}the recognized text was not copied: {e:#}");
                    }
                }
                cx.update(|cx| {
                    if !text.trim().is_empty() {
                        play_action(cx);
                    }
                    if config.ocr.show_result_window {
                        crate::ui::tools::open_recognized((*image).clone(), lines, config.ocr.single_line, cx);
                    } else {
                        let title = if text.trim().is_empty() { tr("No text found") } else { tr("Text recognized") };
                        notify_text_for(&task, title, truncate(&text, 200), cx);
                    }
                });
                found.extend(keep_found(vec![text], &task, &ctx, note, cx).await);
            }
            Err(e) => cx.update(|cx| error(tr("Text recognition failed"), &e, cx)),
        }
    }
    if has(T::ScanQrCode) {
        let img = image.clone();
        let codes = cx.background_spawn(async move { captare_tools::qr::decode(&img) }).await;
        log::info!("{t}{} QR code(s) found", codes.len());
        let qr_texts = codes.clone();
        cx.update(|cx| {
            if codes.is_empty() {
                notify_text_for(&task, tr("No QR code found"), "", cx);
            } else {
                // Clipboard writes can block (Wayland round trips): off the UI thread.
                let text = codes.join("\n");
                cx.background_spawn(async move {
                    if let Err(e) = captare_capture::clipboard::set_text(text) {
                        log::warn!("{t}the QR code's text was not copied: {e:#}");
                    }
                })
                .detach();
                play_action(cx);
                crate::ui::tools::open_text_result(tr("QR Code"), codes.join("\n\n"), cx);
            }
        });
        found.extend(keep_found(qr_texts, &task, &ctx, note, cx).await);
    }

    if has(T::AnalyzeImage) {
        let img = image.clone();
        let png = cx.background_spawn(async move { captare_image::encode::encode_png(&img) }).await?;
        let r = crate::ui::tools_more::analyze_image(png, cx).await;
        match r {
            Ok(text) => {
                log::info!("{t}image analyzed: {} characters", text.chars().count());
                let kept = text.clone();
                cx.update(|cx| crate::ui::tools::open_text_result(tr("Image Analysis"), text, cx));
                found.extend(keep_found(vec![kept], &task, &ctx, note, cx).await);
            }
            Err(e) => cx.update(|cx| error(tr("Image analysis failed"), &e, cx)),
        }
    }
    let mut uploaded: Option<UploadResult> = None;
    let mut upload_error: Option<String> = None;
    if has(T::UploadImage) {
        let mut name = match &saved {
            Some(p) => p.file_name().unwrap_or_default().to_string_lossy().into_owned(),
            None => format!("{}.{ext}", naming::file_name(&task.filename_template, &ctx)),
        };
        let mut utask = task.clone();
        if has(T::ShowBeforeUploadWindow) {
            let img = image.clone();
            let (n, d) = (name.clone(), headless::destination_of(&task, DataKind::Image, &name));
            let rx = cx.update(|cx| crate::ui::task_windows::before_upload_window(Some(&img), n, DataKind::Image, d, cx));
            match rx.await.ok().flatten() {
                Some((n, d)) => {
                    log::debug!("{t}before the upload: name {n}, destination {d}");
                    if n != name {
                        let global = cx.update(|cx| AppState::config(cx).upload.clone());
                        headless::keep_typed_name(&mut utask, &global);
                    }
                    name = n;
                    headless::pick_destination(&mut utask, DataKind::Image, d);
                }
                None => {
                    log::info!("{t}not uploaded: cancelled in the Before Upload window");
                    utask.after_capture.clear();
                    name.clear();
                }
            }
        }
        let data = match &saved {
            // From the path: a file saved with "Save As" may be in another format.
            Some(p) => UploadData::File { path: p.clone(), name: name.clone(), mime: captare_upload::mime_for_path(p).to_string() },
            // No file could be written.
            None => UploadData::Bytes { data: enc.bytes.clone(), name: name.clone(), mime: enc.format.mime().to_string() },
        };
        let then = Afterwards { task: task.clone(), entry: entry.clone(), temporary };
        let result = if name.is_empty() { Err(anyhow!("upload cancelled")) } else { upload_or_keep(data, DataKind::Image, &utask, then, cx).await };
        match result {
            Ok(r) => uploaded = Some(r),
            Err(_) if name.is_empty() => {} // cancelled in the before-upload window
            Err(e) => upload_error = Some(format!("Upload failed: {e:#}")),
        }
    }
    if let Some(r) = uploaded.clone() {
        // Stored, but without its link or not processed yet: keep the local file.
        let complete = r.is_complete();
        uploaded = Some(after_upload(r, &task, entry.clone(), cx).await);
        if has(T::DeleteFileAfterUpload) && complete && hands_file_out(&task.after_capture, false) {
            log::info!("{t}the file is kept: it was put on the clipboard (Copy File / Copy File Path)");
        } else if has(T::DeleteFileAfterUpload) && complete && !written.is_empty() {
            delete_after_upload(&written, entry.id, cx).await;
        } else if has(T::DeleteFileAfterUpload) && !complete {
            log::warn!("{t}the file is kept: its upload has no link or isn't confirmed");
        }
    }
    if temporary {
        // Temporary files are only needed for upload/actions.
        if let Some(p) = &saved
            && let Err(e) = std::fs::remove_file(p)
        {
            log::debug!("{t}temporary copy {} not removed: {e}", p.display());
        }
    }

    if let (Some(p), false) = (&saved, temporary)
        && has(T::ShowInFileManager)
    {
        show_in_file_manager(p.clone(), cx).await;
    }

    // Final notification (upload notification is handled in after_upload).
    if uploaded.is_none() {
        // "Saved" only when a file was really kept (Save As may have been cancelled).
        let kept = saved.is_some() && !temporary;
        let summary = if kept {
            tr("Screenshot saved")
        } else if image_copied {
            tr("Screenshot copied to clipboard")
        } else {
            ""
        };
        if !summary.is_empty() {
            let file = saved.clone().filter(|_| !temporary);
            cx.update(|cx| {
                let mut actions = vec![];
                if let Some(f) = &file {
                    actions.push((Command::OpenPath { path: f.clone() }, tr("Open")));
                    actions.push((Command::EditImage { path: f.clone() }, tr("Annotate")));
                    actions.push((Command::RevealPath { path: f.clone() }, tr("Show in Folder")));
                }
                let body = file.as_ref().map(|f| f.display().to_string()).unwrap_or_else(|| format!("{} × {}", image.width(), image.height()));
                notify_for(&task, summary, body, file.clone(), None, actions, cx);
            });
        }
    }
    // The completed sound only for a result (ShareX): not after a failed upload (the error
    // sound played) or when nothing was kept, copied or uploaded (Save As cancelled).
    let done = upload_error.is_none() && save_error.is_none() && ((saved.is_some() && !temporary) || image_copied || uploaded.is_some());
    cx.update(|cx| {
        if done {
            play_for(&task, captare_tools::sound::Sound::TaskCompleted, cx);
        }
        crate::ui::main_window::refresh_history(cx);
    });
    let first = found.into_iter().next().filter(|_| read_only);
    if let Some((id, _)) = &first {
        entry.id = *id;
    }
    let mut out = Outcome {
        file: saved.filter(|p| !temporary && p.exists()).or(first.and_then(|(_, p)| p)),
        width: Some(image.width()),
        height: Some(image.height()),
        history_id: (entry.id > 0).then_some(entry.id),
        errors: save_error.map(|e| format!("Saving the screenshot failed: {e}")).into_iter().chain(upload_error).collect(),
        ..Outcome::default()
    };
    if let Some(r) = &uploaded {
        out.set_upload(r);
    }
    Ok(out)
}

/// Save a capture in the screenshots folder, or a copy in Captare's own folder when that
/// fails (shown to the user). Returns the file, what went wrong, and whether it is not
/// saved because its name is taken.
async fn save_capture(task: &TaskSettings, ctx: &NameContext, ext: &'static str, bytes: &Arc<Vec<u8>>, config: &Config, cx: &mut AsyncApp) -> (Option<PathBuf>, Option<String>, bool) {
    let t = trail::current();
    let Some(ctx) = &settle_name(task, ctx, ext, config, cx).await else {
        log::info!("{t}not saved: a file with its name is there");
        return (None, None, true);
    };
    let (task, ctx, bytes, dir, spare) = (task.clone(), ctx.clone(), bytes.clone(), config.output.screenshots_dir.clone(), config.output.spare_dirs());
    let (hist, integrity) = (cx.update(|cx| AppState::get(cx).history.clone()), config.integrity.clone());
    let (saved, failed) = cx
        .background_spawn(t.follow(async move {
            let r = headless::save_image(&task, &ctx, ext, &bytes, &dir, &spare);
            if let Some(p) = &r.0 {
                crate::integrity::record_bytes(&hist, &integrity, p, &bytes, crate::integrity::stamp_of(p));
            }
            r
        }))
        .await;
    if let Some(p) = &saved {
        log::info!("{t}saved to {}", p.display());
    }
    let failed = failed.map(|e| match &saved {
        Some(p) => {
            let shown = anyhow!("{e:#}\n{}", trf!("A copy was saved to {path}", path = p.display()));
            log::error!("{t}saving the screenshot failed: {shown:#}");
            let show = vec![(Command::RevealPath { path: p.clone() }, tr("Show in Folder"))];
            cx.update(|cx| show_error_with(tr("Saving the screenshot failed"), &shown, show, cx));
            format!("{shown:#}")
        }
        // Said by the caller once the History entry is there, with Try Again.
        None => {
            log::error!("{t}saving the screenshot failed, and in Captare's own folder too: {e:#}");
            format!("{e:#}")
        }
    });
    (saved, failed, false)
}

/// What to call a capture whose name may be taken, as the settings say (`None`: don't save
/// it). Saving never overwrites: a file to be replaced goes to the Recycle Bin here, and
/// when it can't, both are kept.
async fn settle_name(task: &TaskSettings, ctx: &NameContext, ext: &'static str, config: &Config, cx: &mut AsyncApp) -> Option<NameContext> {
    use captare_core::task::IfExists as E;
    use crate::ui::file_exists::Answer;
    if task.if_exists == E::KeepBoth {
        return Some(ctx.clone());
    }
    // One name for all of this: templates can hold the time or something random.
    let mut ctx = NameContext { name: Some(naming::file_name(&task.filename_template, ctx)), ..ctx.clone() };
    let (tk, dir) = (task.clone(), config.output.screenshots_dir.clone());
    loop {
        let (tk, c, dir) = (tk.clone(), ctx.clone(), dir.clone());
        let there = cx.background_spawn(async move { headless::output_path(&tk, &c, ext, &dir).ok().filter(|p| p.symlink_metadata().is_ok()) }).await;
        let Some(path) = there else { return Some(ctx) };
        let answer = match task.if_exists {
            E::KeepBoth => Answer::KeepBoth,
            E::Replace => Answer::Replace,
            E::Skip => Answer::Skip,
            E::Ask => crate::ui::file_exists::ask(path.clone(), cx).await,
        };
        match answer {
            Answer::KeepBoth => return Some(ctx),
            Answer::Skip => return None,
            Answer::Name(n) => ctx.name = Some(n),
            Answer::Replace => {
                log::info!("{}{} is replaced: the old file goes to the Recycle Bin", trail::current(), path.display());
                if let Err(e) = cx.background_spawn(async move { crate::deleting::delete(&path, true) }).await {
                    cx.update(|cx| error(tr("The old file can't be replaced, so both are kept"), &e, cx));
                }
                return Some(ctx);
            }
        }
    }
}

/// The after-capture tasks without the upload ones ("Disable Uploads" is on, or the
/// uploader is turned off).
fn without_uploads(t: impl std::fmt::Display, tasks: &[AfterCaptureTask]) -> Vec<AfterCaptureTask> {
    let v = AfterCaptureTask::without_uploads(tasks);
    if v != tasks {
        log::info!("{t}uploading is turned off, tasks now: {v:?}");
    }
    v
}

/// A capture that could be saved nowhere: kept in memory for the alert's Try Again and
/// Save As… until it is saved (the latest few only).
struct Unsaved {
    /// Its History entry (0: none).
    entry: i64,
    task: TaskSettings,
    ctx: NameContext,
    ext: &'static str,
    bytes: Arc<Vec<u8>>,
    dir: PathBuf,
}

/// How many unsaved captures are kept for Try Again.
const UNSAVED_KEPT: usize = 5;
static UNSAVED: std::sync::Mutex<Vec<(u64, Arc<Unsaved>)>> = std::sync::Mutex::new(Vec::new());
static UNSAVED_NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Keep `u` for Try Again; the oldest goes when more are kept.
fn keep_unsaved(u: Unsaved) -> u64 {
    let id = UNSAVED_NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut kept = UNSAVED.lock().unwrap_or_else(|p| p.into_inner());
    kept.push((id, Arc::new(u)));
    let extra = kept.len().saturating_sub(UNSAVED_KEPT);
    kept.drain(..extra);
    id
}

fn unsaved(id: u64) -> Option<Arc<Unsaved>> {
    UNSAVED.lock().unwrap_or_else(|p| p.into_inner()).iter().find(|(i, _)| *i == id).map(|(_, u)| u.clone())
}

fn forget_unsaved(id: u64) {
    UNSAVED.lock().unwrap_or_else(|p| p.into_inner()).retain(|(i, _)| *i != id);
}

/// The alert for a capture saved nowhere: it stays until dismissed, even with
/// notifications off, and offers to try again or save it somewhere else.
fn alert_unsaved(id: u64, err: &str, cx: &App) {
    play(captare_tools::sound::Sound::Error, cx);
    show_notification(
        tr("Saving the screenshot failed"),
        format!("{err}\n{}", tr("The screenshot is kept until it is saved.")),
        None,
        None,
        vec![(Command::RetrySave { id, save_as: false }, tr("Try Again")), (Command::RetrySave { id, save_as: true }, tr("Save As…"))],
        true,
        None,
        cx,
    );
}

/// The alert's Try Again (`save_as`: Save As…) for unsaved capture `id`.
pub fn retry_save(id: u64, save_as: bool, cx: &mut App) {
    let Some(u) = unsaved(id) else {
        return notify_text(tr("Not available any more"), tr("The screenshot was saved already, or Captare was restarted."), cx);
    };
    let t = trail::current();
    let spare = AppState::config(cx).output.spare_dirs();
    cx.spawn(async move |cx| {
        let u2 = u.clone();
        let r: anyhow::Result<Option<PathBuf>> = cx
            .background_spawn(async move {
                if save_as {
                    let suggested = format!("{}.{}", naming::file_name(&u2.task.filename_template, &u2.ctx), u2.ext);
                    let Some(p) = crate::ui::dialogs::save_file_dialog(tr("Save Screenshot"), &suggested, &[(tr("Image"), &[u2.ext])])? else {
                        return Ok(None);
                    };
                    let p = if p.extension().is_none() { p.with_extension(u2.ext) } else { p };
                    fsutil::atomic_write(&p, &u2.bytes, 0o644)?;
                    return Ok(Some(p));
                }
                match headless::save_image(&u2.task, &u2.ctx, u2.ext, &u2.bytes, &u2.dir, &spare) {
                    (Some(p), _) => Ok(Some(p)),
                    (None, Some(e)) => Err(e),
                    (None, None) => Err(anyhow!("nothing was written")),
                }
            })
            .await;
        match r {
            Ok(None) => log::info!("{t}not saved: the dialog was cancelled"),
            Ok(Some(p)) => {
                log::info!("{t}saved to {} on another try", p.display());
                forget_unsaved(id);
                let (hist, integrity) = cx.update(|cx| (AppState::get(cx).history.clone(), AppState::config(cx).integrity.clone()));
                {
                    let (hist, p, bytes) = (hist.clone(), p.clone(), u.bytes.clone());
                    cx.background_spawn(async move { crate::integrity::record_bytes(&hist, &integrity, &p, &bytes, crate::integrity::stamp_of(&p)) }).await;
                }
                if u.entry != 0 {
                    let (entry, p2) = (u.entry, p.clone());
                    let r = cx.background_spawn(async move { anyhow::Ok(hist.lock().map_err(|_| anyhow!("the history database is unavailable"))?.set_file_path(entry, &p2)?) }).await;
                    if let Err(e) = r {
                        log::warn!("{t}the History entry keeps no file: {e:#}");
                    }
                }
                cx.update(|cx| {
                    crate::ui::main_window::refresh_history(cx);
                    notify(tr("Screenshot saved"), p.display().to_string(), None, vec![(Command::RevealPath { path: p.clone() }, tr("Show in Folder"))], cx);
                });
            }
            Err(e) => {
                log::error!("{t}saving the screenshot failed again: {e:#}");
                cx.update(|cx| alert_unsaved(id, &format!("{e:#}"), cx));
            }
        }
    })
    .detach();
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.to_string() } else { format!("{}…", s.chars().take(n).collect::<String>()) }
}

/// Whether the tasks put the file itself, or its path, on the clipboard: "Delete file after
/// upload" then keeps it, or what was copied would lead nowhere. (`recording`: there
/// "Copy image" copies the file too.)
fn hands_file_out(tasks: &[AfterCaptureTask], recording: bool) -> bool {
    use AfterCaptureTask as T;
    tasks.contains(&T::CopyFileToClipboard) || tasks.contains(&T::CopyFilePathToClipboard) || (recording && tasks.contains(&T::CopyImageToClipboard))
}

/// Which after-capture tasks need the image as a file: `(keep, any)`. `keep` tasks hand
/// the file itself to the user (so it must stay on disk); the others only read it.
pub(crate) fn file_needs(tasks: &[AfterCaptureTask]) -> (bool, bool) {
    use AfterCaptureTask as T;
    let has = |t: T| tasks.contains(&t);
    let keep = has(T::SaveImageToFile) || has(T::CopyFileToClipboard) || has(T::CopyFilePathToClipboard) || has(T::CopyFolderPathToClipboard) || has(T::ShowInFileManager);
    let any = keep || has(T::SaveImageToFileAs) || has(T::SendImageToPrinter) || has(T::UploadImage) || has(T::RunActions);
    (keep, any)
}

/// The path and format for a "Save As" choice: a name typed without an extension gets
/// the configured one; a known image extension picks that format.
fn save_as_target(p: PathBuf, default: ImageFormat) -> (SaveTarget, ImageFormat) {
    match p.extension().map(|e| e.to_string_lossy().into_owned()) {
        None => (SaveTarget::renamed(p.with_extension(default.extension())), default),
        Some(e) => (SaveTarget::chosen(p), format_for_ext(&e).unwrap_or(default)),
    }
}

/// `dir/name-thumbnail.png` for `dir/name.ext`.
pub fn thumbnail_file(p: &Path, suffix: &str) -> PathBuf {
    // Always beside the picture, whatever was typed. (It never replaces a file.)
    let suffix = fsutil::sanitize_file_name(suffix.trim());
    p.with_file_name(format!("{}{suffix}.png", p.file_stem().unwrap_or_default().to_string_lossy()))
}

/// Run every enabled custom action on `path`; failures are shown.
async fn run_actions(config: &Config, path: &Path, cx: &mut AsyncApp) {
    let actions: Vec<_> = config.actions.iter().filter(|a| a.enabled).cloned().collect();
    let t = trail::current();
    if actions.is_empty() {
        log::warn!("{t}no custom action is turned on");
        cx.update(|cx| notify_text(tr("No custom actions enabled"), tr("Add or turn one on in Task Settings, under Actions."), cx));
        return;
    }
    let p = path.to_path_buf();
    let failed: Vec<String> = cx
        .background_spawn(t.follow(async move {
            let run = |a: &captare_core::config::CustomAction| {
                let at = std::time::Instant::now();
                let r = captare_tools::actions::run(a, &p, None, std::time::Duration::from_secs(300));
                log::info!("{t}custom action {} {} ({} ms)", a.name, if r.is_ok() { "done" } else { "failed" }, ms(at));
                r.err().map(|e| format!("{}: {e:#}", a.name))
            };
            actions.iter().filter_map(run).collect()
        }))
        .await;
    cx.update(|cx| match failed.is_empty() {
        true => play_action(cx),
        false => error(tr("Custom action failed"), &anyhow!(failed.join("\n")), cx),
    });
}

/// Delete the files written for this capture after a successful upload, and drop the
/// history entry's (now dangling) file path.
async fn delete_after_upload(files: &[PathBuf], entry_id: i64, cx: &mut AsyncApp) {
    let files = files.to_vec();
    let to_trash = cx.update(|cx| AppState::config(cx).general.delete_to_trash);
    let failed = cx.background_spawn(async move { crate::deleting::delete_all(&files, to_trash) }).await;
    cx.update(|cx| {
        if !failed.is_empty() {
            error(tr("Deleting the file after upload failed"), &anyhow!(failed.join("\n")), cx);
            return;
        }
        log::info!("{}file deleted after the upload", trail::current());
        if entry_id != 0
            && let Ok(h) = AppState::get(cx).history.lock()
            && let Err(e) = h.clear_file_path(entry_id)
        {
            log::warn!("{}history entry {entry_id} still names the deleted file: {e:#}", trail::current());
        }
    });
}

/// Show `path` selected in the file manager; once it is gone (deleted after upload), open
/// its folder instead.
async fn show_in_file_manager(path: PathBuf, cx: &mut AsyncApp) {
    let r = cx
        .background_spawn(async move {
            if path.exists() { captare_capture::portal::open_directory(&path) } else { captare_capture::portal::open_path(path.parent().ok_or_else(|| anyhow!("no folder"))?) }
        })
        .await;
    if let Err(e) = r {
        cx.update(|cx| error(tr("Cannot open the file manager"), &e, cx));
    }
}

/// Add to history and write a local thumbnail. Returns the entry id.
async fn record_history(entry: &HistoryEntry, image: Option<Arc<RgbaImage>>, cx: &mut AsyncApp) -> Option<i64> {
    let (hist, settings) = cx.update(|cx| {
        let st = AppState::get(cx);
        (st.history.clone(), st.config.history.clone())
    });
    let entry = entry.clone();
    cx.background_spawn(trail::current().follow(async move { headless::record_history(&hist, &settings, &entry, image.as_deref()) })).await
}

pub use crate::headless::{remove_all_thumbnails, remove_thumbnail, thumbnail_path};

/// Upload `data` to the task's destination for `kind`.
pub async fn upload(data: UploadData, kind: DataKind, task: &TaskSettings, cx: &mut AsyncApp) -> anyhow::Result<UploadResult> {
    let shown = data.name().to_string();
    Task::current_or_new().follow(upload_now(Arc::new(data), kind, task, &shown, true, false, cx)).await
}

/// [`upload`], as part of the current task. `shown`: its name for the user (it can be sent
/// under a random one). `ask`: a custom uploader may ask the user something; without it,
/// one that does counts as cancelled. `settled`: its name is free on the main destination
/// (see [`crate::ui::same_names`]); elsewhere a taken one gets a number.
pub(crate) async fn upload_now(data: Arc<UploadData>, kind: DataKind, task: &TaskSettings, shown: &str, ask: bool, settled: bool, cx: &mut AsyncApp) -> anyhow::Result<UploadResult> {
    let t = trail::current();
    let dest = headless::destination_of(task, kind, data.name());
    if dest.is_empty() {
        return Err(captare_upload::NoUploader.into());
    }
    log::debug!("{t}{} goes to the {kind:?} destination, {dest}", headless::describe(&data));
    let (registry, chain, secrets, settings) = cx.update(|cx| {
        let st = AppState::get(cx);
        let chain = headless::upload_chain(&st.registry, &st.config, &st.secrets, task, kind, &dest);
        (st.registry.clone(), chain, st.secrets.clone(), st.config.with_task(task).upload)
    });
    // "Simultaneous uploads": wait for a free slot (cancelled by "Stop all uploads").
    let generation = upload_generation();
    let mut waits = None;
    let _slot = loop {
        if let Some(s) = UploadSlot::take(settings.max_parallel) {
            if let Some(since) = waits {
                log::debug!("{t}upload starts after waiting {} ms", ms(since));
            }
            break s;
        }
        if upload_generation() != generation {
            return Err(captare_upload::Cancelled("upload cancelled").into());
        }
        if waits.is_none() {
            log::debug!("{t}waiting: {} upload(s) run at the same time at most", settings.max_parallel.max(1));
            waits = Some(std::time::Instant::now());
        }
        cx.background_executor().timer(std::time::Duration::from_millis(100)).await;
    };
    let bar = cx.update(|cx| {
        let name = AppState::get(cx).registry.get(&dest).map(|u| u.name()).unwrap_or_else(|| dest.clone());
        crate::ui::progress::begin(&name, shown, progress_settings(task, cx), cx)
    });
    // Only what the link takes the place of anyway, not a picture or path a task just put there.
    let copies = |t: &AfterCaptureTask| {
        use AfterCaptureTask as T;
        matches!(t, T::CopyImageToClipboard | T::CopyFileToClipboard | T::CopyFilePathToClipboard | T::CopyFolderPathToClipboard)
    };
    if settings.clear_clipboard && ask && task.after_upload.contains(&AfterUploadTask::CopyUrlToClipboard) && !task.after_capture.iter().any(copies) {
        log::debug!("{t}emptying the clipboard until the link is there");
        cx.background_spawn(async { trail::failed("cannot empty the clipboard", captare_capture::clipboard::set_text(String::new())) }).await;
    }
    // Custom uploaders may ask the user ({inputbox}, {select}) or show text ({outputbox}).
    let interactor = crate::ui::uploader_prompt::Interactor::new(cx);
    let res = cx
        .background_spawn(t.follow(async move {
            let stop = crate::ui::progress::stop_flag(bar);
            headless::upload_through(&chain, &|| upload_generation() != generation || stop.load(std::sync::atomic::Ordering::SeqCst), &mut |d, o| run_upload(&registry, d, o, &secrets, &settings, &data, ask.then_some(&interactor), settled && d == dest, bar, generation))
        }))
        .await;
    cx.update(|cx| {
        crate::ui::progress::end(bar, cx);
        // Uploaders may refresh OAuth tokens while uploading; persist them, also those of
        // a destination that then failed.
        let mut updated = captare_upload::browse::take_updated_secrets();
        updated.extend(res.iter().flat_map(|r| r.updated_secrets.clone()));
        crate::ui::tools_remote::save_secrets(updated, cx);
        if let Ok(UploadResult { warning: Some(w), .. }) = &res {
            notify_text_for(task, tr("Uploaded, with a problem"), w.clone(), cx);
        }
    });
    res
}

#[allow(clippy::too_many_arguments)]
fn run_upload(
    registry: &Registry,
    dest: &str,
    options: &toml::Table,
    secrets: &Secrets,
    settings: &UploadSettings,
    data: &UploadData,
    interactor: Option<&crate::ui::uploader_prompt::Interactor>,
    settled: bool,
    bar: crate::ui::progress::UploadId,
    generation: u64,
) -> anyhow::Result<UploadResult> {
    let cancel = CancelFlag::of(crate::ui::progress::stop_flag(bar), generation);
    let progress = |done: u64, total: u64| crate::ui::progress::report(bar, done, total);
    let interact = |i: captare_upload::syntax::Interaction| interactor?.ask(i);
    let ctx = UploadContext { options, secrets, settings, progress: &progress, cancel: &cancel.0, interact: Some(&interact) };
    if settled { headless::upload_with_retries(registry, dest, &ctx, data) } else { headless::upload_beside(registry, dest, &ctx, data) }
}

/// "Stop all uploads": every running upload or shortening registers its own cancel flag
/// here (a single shared flag was reset by the next upload of a batch, so a folder upload
/// carried on), and batches stop when the generation changes.
static ACTIVE_UPLOADS: std::sync::Mutex<Vec<Arc<AtomicBool>>> = std::sync::Mutex::new(Vec::new());
static UPLOAD_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A registered cancel flag, unregistered on drop.
struct CancelFlag(Arc<AtomicBool>);

impl CancelFlag {
    fn register(generation: u64) -> CancelFlag {
        Self::of(Arc::new(AtomicBool::new(false)), generation)
    }

    /// `f`, which stops one upload alone, also hears "Stop all uploads". `generation`: the one
    /// the upload began in. Uploads stopped since then didn't see this flag, so it is set from
    /// the start.
    fn of(f: Arc<AtomicBool>, generation: u64) -> CancelFlag {
        if let Ok(mut v) = ACTIVE_UPLOADS.lock() {
            v.push(f.clone());
        }
        if upload_generation() != generation {
            f.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        CancelFlag(f)
    }
}

impl Drop for CancelFlag {
    fn drop(&mut self) {
        if let Ok(mut v) = ACTIVE_UPLOADS.lock() {
            v.retain(|f| !Arc::ptr_eq(f, &self.0));
        }
    }
}

/// Uploads running now, limited by `upload.max_parallel`.
static UPLOADS_RUNNING: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// One of the `max_parallel` upload slots, released on drop.
struct UploadSlot;

impl UploadSlot {
    fn take(limit: u32) -> Option<UploadSlot> {
        take_slot(&UPLOADS_RUNNING, limit).then_some(UploadSlot)
    }
}

impl Drop for UploadSlot {
    fn drop(&mut self) {
        UPLOADS_RUNNING.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Count one more upload when fewer than `limit` (at least 1) are running.
fn take_slot(running: &std::sync::atomic::AtomicU32, limit: u32) -> bool {
    use std::sync::atomic::Ordering;
    running.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| (n < limit.max(1)).then_some(n + 1)).is_ok()
}

pub(crate) fn upload_generation() -> u64 {
    UPLOAD_GENERATION.load(std::sync::atomic::Ordering::SeqCst)
}

pub fn cancel_uploads() {
    UPLOAD_GENERATION.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    if let Ok(v) = ACTIVE_UPLOADS.lock() {
        log::info!("stopping all uploads ({} running)", v.len());
        for f in v.iter() {
            f.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }
}

/// After-upload tasks: shorten, copy, open, QR, notify, history.
pub async fn after_upload(mut r: UploadResult, task: &TaskSettings, mut entry: HistoryEntry, cx: &mut AsyncApp) -> UploadResult {
    use AfterUploadTask as U;
    let t = trail::current();
    log::debug!("{t}after-upload tasks: {:?}", task.after_upload);
    let has = |t: U| task.after_upload.contains(&t);
    let out = &task.output;
    // The link rules first (rewrite, force https), on the link and its thumbnail.
    for u in [&mut r.url, &mut r.thumbnail_url] {
        if let Some(v) = u.as_deref() {
            match out.apply_rules(v) {
                Ok(n) => *u = Some(n),
                Err(e) => {
                    let e = anyhow::anyhow!(e);
                    cx.update(|cx| error(tr("The link rewrite rule is not a valid regular expression"), &e, cx));
                    break;
                }
            }
        }
    }
    // Shortened when asked, or when it is longer than the auto-shorten length.
    let too_long = out.auto_shorten_length > 0 && r.url.as_ref().is_some_and(|u| u.chars().count() > out.auto_shorten_length as usize);
    if (has(U::ShortenUrl) || too_long)
        && !task.url_shortener.is_empty()
        && r.short_url.is_none()
        && let Some(url) = r.url.clone()
    {
        log::debug!("{t}shortening the link ({})", if too_long { "it is longer than the limit" } else { "asked for" });
        match shorten(url, task, cx).await {
            // The entry manages the upload; the short link only replaces its link.
            Ok(s) => r.short_url = Some(s.url),
            // The full link is still used; say why it isn't short.
            Err(e) => cx.update(|cx| error(tr("URL shortening failed"), &e, cx)),
        }
    }
    let best = r.short_url.clone().or(r.url.clone());
    let vars = captare_core::result_format::ResultVars {
        url: r.url.clone(),
        short_url: r.short_url.clone(),
        thumbnail_url: r.thumbnail_url.clone(),
        deletion_url: r.deletion_url.clone(),
        file: entry.file_path.clone(),
        file_name: Some(entry.file_name.clone()).filter(|n| !n.is_empty()),
        upload_time: Some(chrono::Local::now()),
    };
    // A format that comes out empty falls back to the link.
    let formatted = |f: &str| {
        let s = captare_core::result_format::expand(f, &vars);
        if s.trim().is_empty() { best.clone().unwrap_or_default() } else { s }
    };
    if let Some(url) = &best {
        if has(U::CopyUrlToClipboard) {
            let u = formatted(&out.clipboard_format);
            match cx.background_spawn(async move { captare_capture::clipboard::set_text(u) }).await {
                Ok(()) => log::debug!("{t}link copied to the clipboard"),
                Err(e) => cx.update(|cx| error(tr("Copying the link failed"), &e, cx)),
            }
        }
        if has(U::OpenUrl) {
            let u = formatted(&out.open_url_format).trim().to_string();
            match cx.background_spawn(async move { captare_capture::portal::open_uri(&u) }).await {
                Ok(()) => log::debug!("{t}link opened in the browser"),
                Err(e) => cx.update(|cx| error(tr("Cannot open the link"), &e, cx)),
            }
        }
        if has(U::ShowQrCode) {
            let u = url.clone();
            cx.update(|cx| crate::ui::tools::open_qr(u, cx));
        }
        if has(U::ShareUrl)
            && !cx.update(|cx| AppState::config(cx).share_service.is_empty())
            && let Err(e) = share(url.clone(), cx).await
        {
            cx.update(|cx| error(tr("Sharing the link failed"), &e, cx));
        }
    } else {
        log::info!("{t}the upload has no link: nothing to copy, open or share");
    }
    if has(U::ShowAfterUploadWindow) {
        let r2 = r.clone();
        let (file, name, is_image) = (entry.file_path.clone(), vars.file_name.clone(), entry.kind == EntryKind::Image);
        cx.update(|cx| crate::ui::task_windows::after_upload_window(r2, file, name, is_image, cx));
    }
    headless::fill_urls(&mut entry, &r);
    if entry.id > 0 {
        let hist = cx.update(|cx| AppState::get(cx).history.clone());
        let e2 = entry.clone();
        cx.background_spawn(async move {
            match hist.lock() {
                Ok(h) => match h.update_urls(&e2) {
                    Ok(_) => log::debug!("{t}links added to history entry {}", e2.id),
                    Err(e) => log::error!("{t}the links are not in the history: {e:#}"),
                },
                Err(_) => log::error!("{t}the links are not in the history: it is unavailable"),
            }
        })
        .await;
    } else {
        // Not recorded yet (uploaded files and text): honours "history off" and the
        // entry limit.
        entry.id = record_history(&entry, None, cx).await.unwrap_or(0);
    }
    keep_answer(entry.id, &r.response);
    cx.update(|cx| {
        if has(U::ShowNotification) {
            let mut actions = vec![];
            if let Some(u) = &best {
                actions.push((Command::OpenUrl { url: u.clone() }, tr("Open")));
                actions.push((Command::CopyText { text: u.clone() }, tr("Copy Link")));
            }
            // The picture on the notification: an image itself, a video's thumbnail.
            let picture = if entry.file_path.as_deref().is_some_and(headless::is_video) {
                Some(thumbnail_path(entry.id)).filter(|t| entry.id > 0 && t.exists())
            } else {
                entry.file_path.clone().filter(|p| !matches!(entry.kind, EntryKind::Text | EntryKind::Url) && p.exists())
            };
            let body = if best.is_some() { formatted(&out.notification_format) } else { tr("Upload finished").into() };
            notify_for(task, trf!("Uploaded to {host}", host = r.host), body, picture, entry.file_path.clone(), actions, cx);
        }
        crate::ui::main_window::refresh_history(cx);
    });
    r
}

/// Share `url` with the configured service: Pushbullet pushes it through the API with
/// the Pushbullet destination's token; the others open a share page in the browser.
async fn share(url: String, cx: &mut AsyncApp) -> anyhow::Result<()> {
    share_with(None, url, cx).await
}

/// Share `url` with `service` (or the configured share service): Pushbullet pushes it,
/// the others open their share page in the browser.
pub async fn share_with(service: Option<String>, url: String, cx: &mut AsyncApp) -> anyhow::Result<()> {
    let (svc, settings, token, device, custom_template) = cx.update(|cx| {
        let st = AppState::get(cx);
        let svc = service.unwrap_or_else(|| st.config.share_service.clone());
        let opts = st.config.uploader_options("pushbullet");
        let device = opts.get("device_iden").and_then(|v| v.as_str()).map(str::to_string);
        (svc, st.config.upload.clone(), st.secrets.get("pushbullet.token").map(str::to_string), device, st.config.upload.custom_share_url.clone())
    });
    if svc.is_empty() {
        return Err(anyhow!("no URL sharing service is turned on: choose one under Destinations"));
    }
    if settings.off() {
        let how = if captare_core::policy::get().no_uploads { tr("The administrator of this computer turned it off.") } else { tr("Turn it back on in Settings, under Uploads & Privacy.") };
        return Err(anyhow!("{} {how}", tr("Uploads are turned off.")));
    }
    log::info!("{}sharing the link with {svc}", trail::current());
    if svc.starts_with("custom:") {
        // A custom uploader's URL sharing service: the request is the share.
        let (registry, options, secrets, settings) = cx.update(|cx| {
            let st = AppState::get(cx);
            (st.registry.clone(), st.config.uploader_options(&svc), st.secrets.clone(), st.config.upload.clone())
        });
        let interactor = crate::ui::uploader_prompt::Interactor::new(cx);
        let name = registry.get(&svc).map(|u| u.name()).unwrap_or_else(|| svc.clone());
        let generation = upload_generation();
        cx.background_spawn(async move {
            let cancel = CancelFlag::register(generation);
            let progress = |_: u64, _: u64| {};
            let interact = |i: captare_upload::syntax::Interaction| interactor.ask(i);
            let ctx = UploadContext { options: &options, secrets: &secrets, settings: &settings, progress: &progress, cancel: &cancel.0, interact: Some(&interact) };
            captare_upload::share_custom(&registry, &svc, &ctx, &url)
        })
        .await?;
        cx.update(|cx| notify_text(trf!("Shared with {service}", service = name), "", cx));
        return Ok(());
    }
    if svc == "custom_template" {
        let link = captare_upload::share::share_custom(&custom_template, &url)
            .ok_or_else(|| anyhow!("custom URL sharing template is missing or invalid (include {{url}} or $url$ with http/https)"))?;
        return cx.background_spawn(async move { captare_capture::portal::open_uri(&link) }).await;
    }
    if svc == "pushbullet" {
        let token = token.ok_or_else(|| anyhow!("Pushbullet needs an access token: set it up under Destinations → Pushbullet"))?;
        return cx.background_spawn(async move { captare_upload::share::pushbullet_link(&settings, &token, &url, device.as_deref()) }).await;
    }
    let link = captare_upload::share_url(&svc, &url).ok_or_else(|| anyhow!("unknown share service \"{svc}\""))?;
    cx.background_spawn(async move { captare_capture::portal::open_uri(&link) }).await
}

pub async fn shorten(url: String, task: &TaskSettings, cx: &mut AsyncApp) -> anyhow::Result<captare_upload::ShortLink> {
    let dest = task.url_shortener.clone();
    let (registry, chain, secrets, settings) = cx.update(|cx| {
        let st = AppState::get(cx);
        let chain = headless::upload_chain(&st.registry, &st.config, &st.secrets, task, DataKind::Url, &dest);
        (st.registry.clone(), chain, st.secrets.clone(), st.config.with_task(task).upload)
    });
    let interactor = crate::ui::uploader_prompt::Interactor::new(cx);
    let t = Task::current_or_new();
    let generation = upload_generation();
    cx.background_spawn(t.follow(async move {
        let cancel = CancelFlag::register(generation);
        let progress = |_: u64, _: u64| {};
        let interact = |i: captare_upload::syntax::Interaction| interactor.ask(i);
        headless::shorten_through(&chain, &|| cancel.0.load(std::sync::atomic::Ordering::SeqCst), &mut |dest, options| {
            let ctx = UploadContext { options, secrets: &secrets, settings: &settings, progress: &progress, cancel: &cancel.0, interact: Some(&interact) };
            headless::logged_shorten(dest, || captare_upload::shorten_link(&registry, dest, &ctx, &url))
        })
    }))
    .await
}

/// Keep the text recognized in a capture with its History entry, so a search finds it.
pub(crate) async fn keep_recognized_text(id: i64, text: String, cx: &mut AsyncApp) {
    let t = trail::current();
    let history = cx.update(|cx| AppState::get(cx).history.clone());
    let kept = cx
        .background_spawn(async move {
            let h = history.lock().map_err(|_| anyhow!("the history database is unavailable"))?;
            anyhow::Ok(h.set_text(id, &text)?)
        })
        .await;
    match kept {
        Ok(()) => cx.update(crate::ui::main_window::refresh_history),
        Err(e) => log::warn!("{t}the recognized text is not in the history: {e:#}"),
    }
}

pub use crate::headless::url_entry;

/// Whether a capture with these tasks is only read, and the picture itself goes nowhere.
fn only_reads(tasks: &[AfterCaptureTask]) -> bool {
    use AfterCaptureTask as T;
    let has = |t: T| tasks.contains(&t);
    (has(T::PerformOcr) || has(T::ScanQrCode) || has(T::AnalyzeImage))
        && !file_needs(tasks).1
        && !has(T::CopyImageToClipboard)
        && !has(T::PinToScreen)
        && !has(T::SaveThumbnailToFile)
}

/// Keep `texts` that were read as files (a link as a shortcut) and in History. `windows`:
/// note the captured window with them. Returns the entries and their files.
pub(crate) async fn keep_found(texts: Vec<String>, task: &TaskSettings, ctx: &NameContext, windows: bool, cx: &mut AsyncApp) -> Vec<(i64, Option<PathBuf>)> {
    let t = trail::current();
    let (config, hist) = cx.update(|cx| (AppState::config(cx).with_task(task), AppState::get(cx).history.clone()));
    let (task, ctx) = (task.clone(), ctx.clone());
    let (kept, failed) = cx
        .background_spawn(t.follow(async move {
            let (mut kept, mut failed) = (Vec::new(), None);
            for text in texts.iter().filter(|x| !x.trim().is_empty()) {
                let (mut e, err) = headless::found_entry(&config, &task, &ctx, &hist, text);
                failed = failed.or(err);
                if windows {
                    e.of_window(&ctx);
                }
                let id = headless::record_history(&hist, &config.history, &e, None).unwrap_or(0);
                kept.push((id, e.file_path));
            }
            (kept, failed)
        }))
        .await;
    cx.update(|cx| {
        if let Some(e) = failed {
            error(tr("Saving the text failed"), &e, cx);
        }
        if !kept.is_empty() {
            crate::ui::main_window::refresh_history(cx);
        }
    });
    kept
}

/// Save uploaded `text` as a file and give it to its History entry, unless it is sent
/// somewhere that keeps it secret.
async fn save_uploaded_text(text: String, mut entry: HistoryEntry, task: &TaskSettings, kind: DataKind, cx: &mut AsyncApp) -> HistoryEntry {
    if headless::secret_text(&headless::destination_of(task, kind, "text.txt")) {
        log::debug!("{}not saved as a file: it is sent as a secret", trail::current());
        return entry;
    }
    let (config, hist) = cx.update(|cx| (AppState::config(cx).with_task(task), AppState::get(cx).history.clone()));
    let task = task.clone();
    let (entry, failed) = cx
        .background_spawn(trail::current().follow(async move {
            let ctx = headless::next_name(&config);
            let failed = headless::save_text(&config, &task, &ctx, &hist, &text, &mut entry);
            // In History before the upload, like a capture: the file stays if that fails.
            if entry.file_path.is_some() {
                entry.id = headless::record_history(&hist, &config.history, &entry, None).unwrap_or(0);
            }
            (entry, failed)
        }))
        .await;
    if let Some(e) = failed {
        cx.update(|cx| error(tr("Saving the text failed"), &e, cx));
    }
    entry
}

/// Put a link shortened with `task`'s shortener in History.
pub async fn record_short_link(long: &str, short: &captare_upload::ShortLink, task: &TaskSettings, cx: &mut AsyncApp) {
    // Named like uploads are: by the shortener's name, for display.
    let id = if short.uploader.is_empty() { task.url_shortener.clone() } else { short.uploader.clone() };
    let name = cx.update(|cx| AppState::get(cx).registry.get(&id).map(|u| u.name())).unwrap_or(id);
    let mut entry = url_entry(long, short, &name);
    let (config, hist) = cx.update(|cx| (AppState::config(cx).with_task(task), AppState::get(cx).history.clone()));
    let (task, url) = (task.clone(), short.url.clone());
    let (entry, failed) = cx
        .background_spawn(trail::current().follow(async move {
            let ctx = headless::next_name(&config);
            let failed = headless::save_link(&config, &task, &ctx, &hist, &url, &mut entry);
            (entry, failed)
        }))
        .await;
    if let Some(e) = failed {
        cx.update(|cx| error(tr("Saving the link failed"), &e, cx));
    }
    if record_history(&entry, None, cx).await.is_some() {
        cx.update(crate::ui::main_window::refresh_history);
    }
}

/// Upload arbitrary files (CLI, drag & drop, watch folders, file dialog). Images with
/// private metadata go through [`crate::import::prepare`] first (ask / strip / keep).
/// Folders among `paths` (dropped, pasted, picked) upload the files in them, at most
/// [`headless::FOLDER_UPLOAD_LIMIT`]; a bigger batch says what was left out.
pub fn upload_files(paths: Vec<PathBuf>, workflow: Option<String>, cx: &mut App) {
    upload_files_inner(paths, workflow, true, cx);
}

/// Upload stored copies (from an archive or backup) without recording the mirror or scratch
/// path as the new History entry's own file path.
pub fn upload_files_as_copy(paths: Vec<PathBuf>, workflow: Option<String>, cx: &mut App) {
    upload_files_inner(paths, workflow, false, cx);
}

fn upload_files_inner(paths: Vec<PathBuf>, workflow: Option<String>, record_path: bool, cx: &mut App) {
    if uploads_off(cx) {
        return;
    }
    let t = Task::current_or_new();
    log::info!("{t}upload of {} file(s) or folder(s){}", paths.len(), trail::workflow(workflow.as_deref()));
    t.spawn(cx, async move |cx| {
        let files = if paths.iter().any(|p| p.is_dir()) {
            let limit = headless::FOLDER_UPLOAD_LIMIT;
            let (files, total) = cx.background_spawn(async move { headless::expand_folders(&paths, limit) }).await;
            log::debug!("{t}folders hold {total} files, {} are uploaded", files.len());
            if files.is_empty() {
                log::info!("{t}nothing to upload: the folder has no files");
                return cx.update(|cx| notify_text(tr("Nothing to upload"), tr("The folder has no files."), cx));
            }
            if total > files.len() {
                cx.update(|cx| {
                    notify_text(
                        trf!("Uploading the first {count} files", count = files.len()),
                        trf!("{total} files were found; the rest were left out.", total = if total >= 100_000 { "100 000+".to_string() } else { total.to_string() }),
                        cx,
                    )
                });
            }
            files
        } else {
            paths
        };
        let settings = cx.update(|cx| AppState::config(cx).with_task(&AppState::config(cx).task_for(workflow.as_deref())).upload);
        if !confirm_batch(&files, &settings, cx).await {
            return log::info!("{t}not uploaded: the question about many or large files was answered with no");
        }
        cx.update(|cx| crate::import::prepare(files, cx, move |files, cx| upload_prepared(files, workflow, record_path, cx)));
    })
    .detach();
}

/// Ask first when a batch is bigger than the "ask before uploading" limits (ShareX's
/// many-files and large-file warnings). True: go ahead.
async fn confirm_batch(files: &[PathBuf], settings: &UploadSettings, cx: &mut AsyncApp) -> bool {
    let (count_limit, mb_limit) = (settings.confirm_file_count, settings.confirm_file_size_mb);
    let many = count_limit > 0 && files.len() > count_limit as usize;
    let list = files.to_vec();
    let large: Vec<(PathBuf, u64)> = if mb_limit > 0 {
        cx.background_spawn(async move { list.into_iter().filter_map(|p| std::fs::metadata(&p).ok().map(|m| (p, m.len()))).filter(|(_, n)| *n > mb_limit as u64 * 1024 * 1024).collect() })
            .await
    } else {
        Vec::new()
    };
    if !many && large.is_empty() {
        return true;
    }
    let name = |p: &PathBuf| p.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let (heading, message, details) = if many {
        (
            trn!("Upload {n} file?", "Upload {n} files?", files.len()),
            trf!("That is more than {limit} files at once. The limit can be changed in Settings.", limit = count_limit),
            files.iter().take(50).map(name).collect(),
        )
    } else {
        (
            trn!("Upload {n} large file?", "Upload {n} large files?", large.len()),
            trf!("Larger than {limit} MB. The limit can be changed in Settings.", limit = mb_limit),
            large.iter().map(|(p, n)| format!("{} - {:.1} MB", name(p), *n as f64 / 1048576.0)).collect(),
        )
    };
    let answer = crate::ui::confirm::ask(
        crate::ui::confirm::Confirm {
            title: tr("Upload").into(),
            heading,
            warning: Vec::new(),
            message,
            details,
            changes: Vec::new(),
            confirm: tr("Upload").into(),
            cancel: tr("Cancel").into(),
            danger: false,
            checkbox: None,
            type_to_confirm: None,
        },
        cx,
    )
    .await;
    answer.confirmed
}

/// The answers of the last uploads, by their History entry: only while Captare runs.
static ANSWERS: std::sync::Mutex<std::collections::VecDeque<(i64, String)>> = std::sync::Mutex::new(std::collections::VecDeque::new());

fn keep_answer(id: i64, answer: &str) {
    const KEPT: usize = 50;
    if id <= 0 || answer.trim().is_empty() {
        return;
    }
    let mut a = ANSWERS.lock().unwrap_or_else(|p| p.into_inner());
    a.retain(|(i, _)| *i != id);
    a.push_back((id, answer.to_string()));
    if a.len() > KEPT {
        a.pop_front();
    }
}

/// What the host answered to the upload of History entry `id`.
pub fn answer_of(id: i64) -> Option<String> {
    ANSWERS.lock().unwrap_or_else(|p| p.into_inner()).iter().find(|(i, _)| *i == id).map(|(_, a)| a.clone())
}

/// The names to upload `files` under: their own, or what the user chose for those that are
/// taken. One question for all files of a destination. `None`: cancelled.
async fn settle_batch(files: &[crate::import::Prepared], task: &TaskSettings, cx: &mut AsyncApp) -> Option<Vec<String>> {
    let mut names: Vec<String> = files.iter().map(|f| f.original.file_name().unwrap_or_default().to_string_lossy().into_owned()).collect();
    if cx.update(|cx| crate::unsent::random_names(task, cx)) {
        return Some(names);
    }
    let config = cx.update(|cx| AppState::config(cx).with_task(task));
    if config.upload.name_files_by_pattern {
        names = headless::names_by_pattern(&task.filename_template, &names, config.output.auto_increment);
        cx.update(|cx| AppState::update_config(cx, |c| c.output.auto_increment += files.len() as u64));
    }
    let mut by_dest = std::collections::BTreeMap::<String, Vec<usize>>::new();
    for (i, f) in files.iter().enumerate() {
        // Match `headless::plan_file`: text files > 512 KiB go to the file destination.
        let mut kind = headless::data_kind(&f.path);
        if kind == DataKind::Text && std::fs::metadata(&f.path).is_ok_and(|m| m.len() > 512 * 1024) {
            kind = DataKind::File;
        }
        let dest = headless::destination_of(task, kind, &names[i]);
        if !dest.is_empty() {
            by_dest.entry(dest).or_default().push(i);
        }
    }
    for (dest, at) in by_dest {
        let place = cx.update(|cx| crate::ui::same_names::Place::of(&dest, cx));
        let new = crate::ui::same_names::settle(place, at.iter().map(|&i| names[i].clone()).collect(), cx).await?;
        for (i, n) in at.into_iter().zip(new) {
            names[i] = n;
        }
    }
    Some(names)
}

/// `task` with its after-capture tasks, and an upload among them.
fn and_upload(task: &TaskSettings) -> TaskSettings {
    let mut t = task.clone();
    if !t.after_capture.contains(&AfterCaptureTask::UploadImage) {
        t.after_capture.push(AfterCaptureTask::UploadImage);
    }
    t
}

fn upload_prepared(files: Vec<crate::import::Prepared>, workflow: Option<String>, record_path: bool, cx: &mut App) {
    let task = AppState::config(cx).task_for(workflow.as_deref());
    let generation = upload_generation();
    let t = Task::current_or_new();
    let tasks = AppState::config(cx).with_task(&task).upload.tasks_for_files;
    let tasks = tasks && {
        let fit = headless::tasks_fit_files(AppState::config(cx), &task);
        if !fit {
            log::warn!("{t}the after-capture tasks don't run on uploaded files: they save into a watch folder");
        }
        fit
    };
    t.spawn(cx, async move |cx| {
        let count = files.len();
        let Some(names) = settle_batch(&files, &task, cx).await else {
            log::info!("{t}not uploaded: cancelled in the question about taken names");
            return files.iter().for_each(crate::import::Prepared::cleanup);
        };
        for (i, (f, name)) in files.into_iter().zip(names).enumerate() {
            if count > 1 {
                log::debug!("{t}file {} of {count}: {}", i + 1, f.original.display());
            }
            // "Stop all uploads" also drops the rest of the batch.
            if upload_generation() != generation {
                log::info!("{t}{} not uploaded: uploads were stopped", f.original.display());
                f.cleanup();
                continue;
            }
            if tasks {
                let path = f.path.clone();
                match cx.background_spawn(async move { headless::still_picture(&path) }).await {
                    Ok(Some(image)) => {
                        let stem = Path::new(&name).file_stem().map(|s| s.to_string_lossy().into_owned());
                        let r = process_image(image, CaptureMeta { name: stem, made: true, ..Default::default() }, and_upload(&task), cx).await;
                        f.cleanup();
                        if let Err(e) = r {
                            cx.update(|cx| error(tr("Upload failed"), &e, cx));
                        }
                        continue;
                    }
                    Ok(None) => {}
                    Err(e) => log::warn!("{t}{} can't be read as a picture, so it is uploaded as it is: {e:#}", f.original.display()),
                }
            }
            let mut plan = match headless::plan_file(&f.path, &f.original) {
                Ok(p) => p,
                Err(e) => {
                    cx.update(|cx| error(tr("Upload failed"), &e, cx));
                    f.cleanup();
                    continue;
                }
            };
            if !record_path {
                plan.entry.file_path = None;
            }
            let then = Afterwards { task: task.clone(), entry: plan.entry.clone(), temporary: f.path != f.original || !record_path };
            // `after_capture` didn't run on this branch, so don't let a default copy task
            // block `upload.clear_clipboard`.
            let mut upload_task = task.clone();
            upload_task.after_capture.clear();
            let result = crate::unsent::upload_settled(plan.data.renamed(name), plan.kind, &upload_task, then, cx).await;
            f.cleanup();
            if let Ok(r) = result {
                after_upload(r, &task, plan.entry, cx).await;
            }
        }
        log::debug!("{t}all files done");
    })
    .detach();
}

pub fn upload_text(text: String, workflow: Option<String>, cx: &mut App) {
    if uploads_off(cx) {
        return;
    }
    let task = AppState::config(cx).task_for(workflow.as_deref());
    let t = Task::current_or_new();
    log::info!("{t}upload of text ({} characters){}", text.chars().count(), trail::workflow(workflow.as_deref()));
    t.spawn(cx, async move |cx| {
        let (entry, data) = headless::text_upload(text.clone(), &cx.update(|cx| AppState::config(cx).upload.clone()));
        let entry = save_uploaded_text(text, entry, &task, DataKind::Text, cx).await;
        let then = Afterwards { task: task.clone(), entry: entry.clone(), temporary: false };
        let mut upload_task = task.clone();
        upload_task.after_capture.clear();
        if let Ok(r) = upload_or_keep(data, DataKind::Text, &upload_task, then, cx).await {
            after_upload(r, &task, entry, cx).await;
        }
    })
    .detach();
}

/// Shorten `url`, copy the short link and say so.
async fn shorten_and_copy(url: String, task: &TaskSettings, cx: &mut AsyncApp) {
    match shorten(url.clone(), task, cx).await {
        Ok(s) => {
            record_short_link(&url, &s, task, cx).await;
            let s2 = s.url.clone();
            if let Err(e) = cx.background_spawn(async move { captare_capture::clipboard::set_text(s2) }).await {
                log::warn!("{}the short link was not copied: {e:#}", trail::current());
            }
            cx.update(|cx| notify_text_for(task, tr("Short URL copied"), s.url, cx));
        }
        Err(e) => cx.update(|cx| error(tr("Shortening failed"), &e, cx)),
    }
}

/// What the browser extension was clicked for.
pub fn from_browser(ask: crate::browser::Ask, cx: &mut App) {
    use crate::browser::Ask;
    if uploads_off(cx) {
        return;
    }
    let task_no = Task::current_or_new();
    match ask {
        Ask::UploadText(text) => upload_text(text, None, cx),
        Ask::Shorten(url) => {
            let task = AppState::config(cx).task_for(None);
            task_no.spawn(cx, async move |cx| shorten_and_copy(url, &task, cx).await).detach();
        }
        Ask::UploadLink(url) => {
            let settings = AppState::config(cx).upload.clone();
            task_no
                .spawn(cx, async move |cx| {
                    let r = cx.background_spawn(task_no.follow(async move { crate::ui::tools::download(&url, &settings, &Default::default(), true) })).await;
                    cx.update(|cx| match r {
                        Ok(path) => upload_files(vec![path], None, cx),
                        Err(e) => error(tr("Download failed"), &e, cx),
                    });
                })
                .detach();
        }
    }
}

/// Upload what was dropped on a window: files, or text.
pub fn upload_dropped(paths: &gpui::ExternalPaths, workflow: Option<String>, cx: &mut App) {
    if !paths.paths().is_empty() {
        return upload_files(paths.paths().to_vec(), workflow, cx);
    }
    #[cfg(windows)]
    let text = gpui_ce_windows::take_dropped_text();
    #[cfg(target_os = "linux")]
    let text = gpui_ce_linux::take_dropped_text();
    #[cfg(not(any(windows, target_os = "linux")))]
    let text: Option<String> = None;
    if let Some(t) = text {
        upload_content(Ok(captare_capture::clipboard::ClipboardContent::Text(t)), workflow, cx);
    }
}

/// Ctrl+V on Home: upload what is on the clipboard, after a question (it can hold anything).
pub fn paste_to_upload(cx: &mut App) {
    use captare_capture::clipboard::ClipboardContent as C;
    if uploads_off(cx) {
        return;
    }
    cx.spawn(async move |cx| {
        let content = cx.background_spawn(async { captare_capture::clipboard::get() }).await;
        let details = match &content {
            // Said as for every other upload.
            Ok(C::Empty) | Err(_) => Vec::new(),
            Ok(C::Image { .. }) => vec![tr("An image").to_string()],
            Ok(C::Files(f)) => f.iter().take(50).map(|p| p.file_name().unwrap_or(p.as_os_str()).to_string_lossy().into_owned()).collect(),
            Ok(C::Text(t)) => t.lines().filter(|l| !l.trim().is_empty()).take(5).map(|l| l.chars().take(200).collect()).collect(),
        };
        if !details.is_empty() && cx.update(|cx| AppState::config(cx).upload.confirm_paste) {
            let spec = crate::ui::confirm::Confirm {
                title: tr("Upload").into(),
                heading: tr("Upload what is on the clipboard?").into(),
                warning: Vec::new(),
                message: String::new(),
                details,
                changes: Vec::new(),
                confirm: tr("Upload").into(),
                cancel: tr("Cancel").into(),
                danger: false,
                checkbox: Some(tr("Don't ask again").into()),
                type_to_confirm: None,
            };
            let answer = crate::ui::confirm::ask(spec, cx).await;
            if !answer.confirmed {
                return;
            }
            if answer.checked {
                cx.update(|cx| AppState::update_config(cx, |c| c.upload.confirm_paste = false));
            }
        }
        cx.update(|cx| upload_content(content, None, cx));
    })
    .detach();
}

/// Upload whatever is on the clipboard (image, files, URL or text).
pub fn upload_clipboard(workflow: Option<String>, cx: &mut App) {
    if uploads_off(cx) {
        return;
    }
    cx.spawn(async move |cx| {
        let content = cx.background_spawn(async { captare_capture::clipboard::get() }).await;
        cx.update(|cx| upload_content(content, workflow, cx));
    })
    .detach();
}

/// Upload `content`, read from the clipboard before (Clipboard Viewer: what it shows).
pub fn upload_content(content: anyhow::Result<captare_capture::clipboard::ClipboardContent>, workflow: Option<String>, cx: &mut App) {
    if uploads_off(cx) {
        return;
    }
    let task = AppState::config(cx).task_for(workflow.as_deref());
    let us = AppState::config(cx).with_task(&task).upload;
    let (shorten_urls, text_as_file, tasks) = (us.shorten_clipboard_urls, us.clipboard_text_as_file, us.tasks_for_clipboard);
    let (links_as_files, share_links, index_folders) = (us.clipboard_links_as_files, us.clipboard_share_links, us.clipboard_index_folders);
    let task_no = Task::start();
    task_no.spawn(cx, async move |cx| {
        use captare_capture::clipboard::ClipboardContent as C;
        log::info!(
            "{task_no}upload from the clipboard{}: {}",
            trail::workflow(workflow.as_deref()),
            match &content {
                Ok(C::Image { data, .. }) => format!("an image ({} bytes)", data.len()),
                Ok(C::Files(f)) => format!("{} file(s)", f.len()),
                Ok(C::Text(t)) => format!("text ({} characters{})", t.chars().count(), if url_like(t.trim()) { ", a link" } else { "" }),
                Ok(C::Empty) => "nothing".into(),
                Err(_) => "it can't be read".into(),
            }
        );
        match content {
            Ok(C::Image { data, .. }) => {
                let img = cx.background_spawn(async move { captare_image::encode::decode(&data) }).await;
                match img {
                    // It stays on the clipboard.
                    Ok(_) if cx.update(|cx| uploader_off(&task, DataKind::Image, cx)) => {}
                    Ok(img) => {
                        let mut t = and_upload(&task);
                        if !tasks {
                            t.after_capture = vec![AfterCaptureTask::SaveImageToFile, AfterCaptureTask::UploadImage];
                        }
                        if let Err(e) = process_image(img, CaptureMeta { made: true, ..Default::default() }, t, cx).await {
                            cx.update(|cx| error(tr("Upload failed"), &e, cx));
                        }
                    }
                    Err(e) => cx.update(|cx| error(tr("Clipboard image unreadable"), &e, cx)),
                }
            }
            Ok(C::Files(files)) => cx.update(|cx| upload_files(files, workflow.clone(), cx)),
            Ok(C::Text(t)) => {
                let trimmed = t.trim().to_string();
                let is_url = url_like(&trimmed);
                if is_url && links_as_files && trimmed.starts_with("http") && file_link(&trimmed) {
                    let r = cx.background_spawn(task_no.follow(async move { crate::ui::tools::download(&trimmed, &us, &Default::default(), true) })).await;
                    cx.update(|cx| match r {
                        Ok(path) => upload_files(vec![path], workflow.clone(), cx),
                        Err(e) => error(tr("Download failed"), &e, cx),
                    });
                } else if is_url && share_links {
                    if let Err(e) = share(trimmed, cx).await {
                        cx.update(|cx| error(tr("Sharing the link failed"), &e, cx));
                    }
                } else if index_folders && folder_path(&trimmed) {
                    let dir = PathBuf::from(trimmed);
                    let r = cx.background_spawn(task_no.follow(async move { crate::ui::tools::index_folder(&crate::ui::tools::options::Options::load().index, &dir, None) })).await;
                    cx.update(|cx| match r {
                        Ok((_, path)) => upload_files(vec![path], workflow.clone(), cx),
                        Err(e) => error(tr("Indexing the folder failed"), &e, cx),
                    });
                } else if is_url && shorten_urls {
                    shorten_and_copy(trimmed, &task, cx).await;
                } else if !trimmed.is_empty() && text_as_file {
                    // "Upload clipboard text as a file": to the file destination, as a .txt.
                    let (entry, data) = headless::text_file_upload(t.clone(), &us);
                    let entry = save_uploaded_text(t, entry, &task, DataKind::File, cx).await;
                    let then = Afterwards { task: task.clone(), entry: entry.clone(), temporary: false };
                    let mut upload_task = task.clone();
                    upload_task.after_capture.clear();
                    if let Ok(r) = upload_or_keep(data, DataKind::File, &upload_task, then, cx).await {
                        after_upload(r, &task, entry, cx).await;
                    }
                } else if !trimmed.is_empty() {
                    cx.update(|cx| upload_text(t, workflow.clone(), cx));
                }
            }
            Ok(C::Empty) => cx.update(|cx| notify_text(tr("Clipboard is empty"), "", cx)),
            Err(e) => cx.update(|cx| error(tr("Cannot read clipboard"), &e, cx)),
        }
    })
    .detach();
}

/// Whether copied text is the whole path of a folder that is there.
fn folder_path(text: &str) -> bool {
    text.len() < 4096 && !text.contains(['\n', '\r']) && Path::new(text).is_absolute() && Path::new(text).is_dir()
}

/// Whether a link names a file ("…/photo.jpg"), rather than a page.
fn file_link(url: &str) -> bool {
    let path = url.split(['?', '#']).next().unwrap_or_default();
    let Some((_, rest)) = path.split_once("://") else { return false };
    let Some((_, name)) = rest.rsplit_once('/') else { return false };
    let page = ["html", "htm", "php", "asp", "aspx", "jsp"];
    name.rsplit_once('.').is_some_and(|(n, e)| !n.is_empty() && (1..=5).contains(&e.len()) && e.bytes().all(|b| b.is_ascii_alphanumeric()) && !page.contains(&e.to_lowercase().as_str()))
}

pub fn url_like(s: &str) -> bool {
    (s.starts_with("https://") || s.starts_with("http://")) && !s.contains(char::is_whitespace) && s.len() < 8192
}

/// Process a finished recording (or any non-image file) with the after-capture tasks
/// that make sense for files. `names`: the recorded window.
pub async fn process_file(path: PathBuf, kind: EntryKind, names: NameContext, task: TaskSettings, cx: &mut AsyncApp) -> Outcome {
    let t = Task::current_or_new();
    let started = std::time::Instant::now();
    log::info!("{t}file {}; after-capture tasks: {:?}", path.display(), task.after_capture);
    let o = t.follow(after_recording(path, kind, names, task, cx)).await;
    log_outcome(t, &o, started);
    o
}

async fn after_recording(path: PathBuf, kind: EntryKind, names: NameContext, mut task: TaskSettings, cx: &mut AsyncApp) -> Outcome {
    use AfterCaptureTask as T;
    let t = trail::current();
    let host = if kind == EntryKind::Image { DataKind::Image } else { DataKind::File };
    if headless::destination(&task, host).is_empty() || cx.update(|cx| AppState::config(cx).upload.off()) {
        task.after_capture = without_uploads(t, &task.after_capture);
    }
    let task = task;
    let has = |t: T| task.after_capture.contains(&t);
    let mut entry = HistoryEntry::new(kind, path.file_name().unwrap_or_default().to_string_lossy().into_owned());
    entry.file_path = Some(path.clone());
    entry.size = std::fs::metadata(&path).map_err(|e| log::warn!("{t}cannot read the size of {}: {e}", path.display())).ok().map(|m| m.len());
    if cx.update(|cx| AppState::config(cx).history.note_windows) {
        entry.of_window(&names);
    }
    entry.id = record_history(&entry, None, cx).await.unwrap_or(0);
    if entry.id > 0 {
        let (hist, integrity) = cx.update(|cx| (AppState::get(cx).history.clone(), AppState::config(cx).integrity.clone()));
        let p = path.clone();
        cx.background_spawn(async move { crate::integrity::record_file(&hist, &integrity, &p) }).detach();
    }
    let mut out = Outcome { history_id: (entry.id > 0).then_some(entry.id), ..Outcome::default() };
    if has(T::CopyFileToClipboard) || has(T::CopyImageToClipboard) {
        let p = path.clone();
        match cx.background_spawn(async move { captare_capture::clipboard::set_files(vec![p]) }).await {
            Ok(()) => log::debug!("{t}file copied to the clipboard"),
            Err(e) => cx.update(|cx| error(tr("Copying the file to the clipboard failed"), &e, cx)),
        }
    }
    if has(T::CopyFilePathToClipboard) {
        let s = path.display().to_string();
        if let Err(e) = cx.background_spawn(async move { captare_capture::clipboard::set_text(s) }).await {
            cx.update(|cx| error(tr("Copying the file path failed"), &e, cx));
        }
    }
    if has(T::CopyFolderPathToClipboard)
        && let Some(dir) = path.parent()
    {
        let s = dir.display().to_string();
        if let Err(e) = cx.background_spawn(async move { captare_capture::clipboard::set_text(s) }).await {
            cx.update(|cx| error(tr("Copying the folder path failed"), &e, cx));
        }
    }
    if has(T::RunActions) {
        let config = cx.update(|cx| AppState::config(cx).with_task(&task));
        run_actions(&config, &path, cx).await;
    }
    if has(T::UploadImage) {
        // Animated images (GIF/WebP/APNG recordings) go to the image host, videos to the file host.
        let dkind = if kind == EntryKind::Image { DataKind::Image } else { DataKind::File };
        let mut name = entry.file_name.clone();
        let mut utask = task.clone();
        let mut go = true;
        if has(T::ShowBeforeUploadWindow) {
            let d = headless::destination_of(&task, dkind, &name);
            let rx = cx.update(|cx| crate::ui::task_windows::before_upload_window(None, name.clone(), dkind, d, cx));
            match rx.await.ok().flatten() {
                Some((n, d)) => {
                    log::debug!("{t}before the upload: name {n}, destination {d}");
                    if n != name {
                        let global = cx.update(|cx| AppState::config(cx).upload.clone());
                        headless::keep_typed_name(&mut utask, &global);
                    }
                    name = n;
                    headless::pick_destination(&mut utask, dkind, d);
                }
                None => {
                    log::info!("{t}not uploaded: cancelled in the Before Upload window");
                    go = false
                }
            }
        }
        if go {
            let mime = captare_upload::mime_for_path(&path).to_string();
            let data = UploadData::File { path: path.clone(), name, mime };
            let then = Afterwards { task: task.clone(), entry: entry.clone(), temporary: false };
            match upload_or_keep(data, dkind, &utask, then, cx).await {
                Ok(r) => {
                    let id = entry.id;
                    let r = after_upload(r, &task, entry, cx).await;
                    out.set_upload(&r);
                    if has(T::DeleteFileAfterUpload) && r.is_complete() && hands_file_out(&task.after_capture, true) {
                        log::info!("{t}the recording is kept: it was put on the clipboard (Copy File / Copy File Path)");
                    } else if has(T::DeleteFileAfterUpload) && r.is_complete() {
                        delete_after_upload(std::slice::from_ref(&path), id, cx).await;
                    }
                    // after_upload already notified; still honor "Show in file manager".
                    if has(T::ShowInFileManager) {
                        show_in_file_manager(path.clone(), cx).await;
                    }
                    out.file = Some(path).filter(|p| p.exists());
                    return out;
                }
                Err(e) => out.errors.push(format!("Upload failed: {e:#}")),
            }
        }
    }
    if has(T::ShowInFileManager) {
        show_in_file_manager(path.clone(), cx).await;
    }
    cx.update(|cx| {
        // The video's thumbnail (made when it entered the history) on the notification.
        let thumb = out.history_id.map(thumbnail_path).filter(|t| t.exists());
        notify_for(
            &task,
            tr("Recording saved"),
            path.display().to_string(),
            thumb,
            None,
            vec![(Command::OpenPath { path: path.clone() }, tr("Open")), (Command::RevealPath { path: path.clone() }, tr("Show in Folder"))],
            cx,
        );
        crate::ui::main_window::refresh_history(cx);
    });
    out.file = Some(path).filter(|p| p.exists());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use AfterCaptureTask as T;

    #[test]
    fn copy_and_pin_still_save_when_saving_is_on() {
        for one in [T::CopyImageToClipboard, T::PinToScreen] {
            assert_eq!(only_and_save(one, &[T::CopyImageToClipboard, T::SaveImageToFile, T::UploadImage], false), [one, T::SaveImageToFile]);
            assert_eq!(only_and_save(one, &[T::CopyImageToClipboard, T::UploadImage], false), [one], "saving is off");
            assert_eq!(only_and_save(one, &[T::CopyImageToClipboard, T::UploadImage], true), [one, T::SaveImageToFile], "saved instead of uploaded");
        }
    }

    #[test]
    fn every_area_of_a_multi_region_capture_is_cut_to_its_shape() {
        let screen = image::Rgba([200, 30, 90, 255]);
        let logical = Rect::new(0, 0, 100, 40);
        let monitor = captare_core::Monitor { name: "A".into(), description: String::new(), logical, physical_width: 100, physical_height: 40, scale: 1.0, refresh_mhz: 0, primary: true };
        let shots = [MonitorShot { monitor, image: RgbaImage::from_pixel(100, 40, screen) }];
        // A diamond in each of two areas, the second away from the screen's corner.
        let diamond = |x: f32, y: f32| Some(vec![(x + 10.0, y), (x + 20.0, y + 10.0), (x + 10.0, y + 20.0), (x, y + 10.0)]);
        let extra = [(Rect::new(40, 10, 20, 20), diamond(40.0, 10.0))];
        let img = overlay_image(&shots, &[], Rect::new(0, 0, 20, 20), diamond(0.0, 0.0).as_deref(), &extra).unwrap();
        assert_eq!(img.dimensions(), (20, 48));
        for top in [0, 28] {
            assert_eq!(*img.get_pixel(10, top + 10), screen, "inside the area at {top}");
            for (x, y) in [(0, 0), (19, 0), (0, 19), (19, 19)] {
                assert_eq!(img.get_pixel(x, top + y)[3], 0, "corner {x},{y} of the area at {top}");
            }
        }
    }

    #[test]
    fn only_the_latest_unsaved_captures_are_kept() {
        let make = || Unsaved { entry: 0, task: TaskSettings::default(), ctx: NameContext::default(), ext: "png", bytes: Arc::new(vec![1]), dir: PathBuf::new() };
        let ids: Vec<u64> = (0..UNSAVED_KEPT + 2).map(|_| keep_unsaved(make())).collect();
        assert!(unsaved(ids[0]).is_none() && unsaved(ids[1]).is_none(), "the oldest go");
        assert!(ids[2..].iter().all(|i| unsaved(*i).is_some()));
        forget_unsaved(ids[2]);
        assert!(unsaved(ids[2]).is_none());
        for i in &ids {
            forget_unsaved(*i);
        }
    }

    #[test]
    fn a_file_on_the_clipboard_is_not_deleted_after_upload() {
        assert!(hands_file_out(&[T::UploadImage, T::CopyFilePathToClipboard, T::DeleteFileAfterUpload], false));
        assert!(hands_file_out(&[T::CopyFileToClipboard], false));
        // The folder stays after the file goes; a copied picture is its own data.
        assert!(!hands_file_out(&[T::SaveImageToFile, T::CopyFolderPathToClipboard, T::CopyImageToClipboard, T::UploadImage], false));
        // A recording's "Copy image" copies the file itself.
        assert!(hands_file_out(&[T::CopyImageToClipboard], true));
    }

    #[test]
    fn a_shortened_link_is_a_urls_entry() {
        let short = captare_upload::ShortLink { url: "https://is.gd/abc".into(), uploader: "is_gd".into(), handle: Default::default() };
        let e = url_entry("https://www.wikipedia.org/", &short, "is_gd");
        assert_eq!(e.uploader.as_deref(), Some("is_gd"));
        assert_eq!(e.kind, EntryKind::Url);
        // Found by the original link, copied and opened as the short one.
        assert_eq!(e.file_name, "https://www.wikipedia.org/");
        assert_eq!(e.best_url(), Some("https://is.gd/abc"));
        assert_eq!(e.host.as_deref(), Some("is_gd"));
        let h = captare_core::history::History::open_in_memory().unwrap();
        let id = h.add(&e).unwrap();
        let back = h.get(id).unwrap().unwrap();
        assert_eq!((back.kind, back.short_url.as_deref()), (EntryKind::Url, Some("https://is.gd/abc")));
    }

    #[test]
    fn file_needs_keeps_files_the_user_is_handed() {
        assert_eq!(file_needs(&[T::CopyImageToClipboard, T::PinToScreen, T::PerformOcr]), (false, false));
        assert_eq!(file_needs(&[T::SaveImageToFile]), (true, true));
        // Upload, print and actions read a temporary copy.
        for t in [T::UploadImage, T::SendImageToPrinter, T::RunActions, T::SaveImageToFileAs] {
            assert_eq!(file_needs(&[t]), (false, true), "{t:?}");
        }
        // These give the user the file or its location, so it must stay on disk.
        for t in [T::CopyFileToClipboard, T::CopyFilePathToClipboard, T::CopyFolderPathToClipboard, T::ShowInFileManager] {
            assert_eq!(file_needs(&[T::UploadImage, t]), (true, true), "{t:?}");
        }
    }

    #[test]
    fn captures_that_are_only_read() {
        assert!(only_reads(&[T::PerformOcr]) && only_reads(&[T::ScanQrCode]) && only_reads(&[T::AnalyzeImage]));
        assert!(!only_reads(&[]) && !only_reads(&[T::BeautifyImage]));
        for t in [T::SaveImageToFile, T::SaveImageToFileAs, T::UploadImage, T::CopyImageToClipboard, T::PinToScreen, T::SaveThumbnailToFile, T::CopyFileToClipboard] {
            assert!(!only_reads(&[T::PerformOcr, t]), "{t:?}");
        }
    }

    #[test]
    fn save_as_picks_format_from_extension() {
        let png = ImageFormat::Png;
        assert_eq!(save_as_target("/x/shot".into(), png), (SaveTarget::renamed("/x/shot.png".into()), png));
        assert_eq!(save_as_target("/x/shot.JPG".into(), png), (SaveTarget::chosen("/x/shot.JPG".into()), ImageFormat::Jpeg));
        assert_eq!(save_as_target("/x/shot.webp".into(), ImageFormat::Jpeg), (SaveTarget::chosen("/x/shot.webp".into()), ImageFormat::Webp));
        // Unknown extension: the name is kept, the configured format is written.
        assert_eq!(save_as_target("/x/shot.v2".into(), png), (SaveTarget::chosen("/x/shot.v2".into()), png));
    }

    #[test]
    fn outcomes_become_replies() {
        use crate::command::ReplyStatus;
        assert_eq!(Outcome::cancelled().into_reply().status, ReplyStatus::Cancelled);
        let ok = Outcome { file: Some("/s/a.png".into()), url: Some("https://x/a".into()), ..Outcome::default() }.into_reply();
        assert_eq!(ok.status, ReplyStatus::Ok);
        assert_eq!(ok.data["file"], "/s/a.png");
        assert_eq!(ok.data["url"], "https://x/a");
        assert!(ok.data.get("short_url").is_none());
        // Saved but the upload failed: an error that still carries the file.
        let r = Outcome { file: Some("/s/a.png".into()), errors: vec!["Upload failed: 500".into()], ..Outcome::default() }.into_reply();
        assert_eq!(r.status, ReplyStatus::Error);
        assert_eq!(r.message.as_deref(), Some("Upload failed: 500"));
        assert_eq!(r.data["file"], "/s/a.png");
    }

    #[test]
    fn an_upload_stopped_before_it_began_does_not_run() {
        let generation = upload_generation();
        let set = |f: &CancelFlag| f.0.load(std::sync::atomic::Ordering::SeqCst);
        assert!(!set(&CancelFlag::register(generation)));
        // "Stop All Uploads" came while it waited for a thread: its flag wasn't there yet.
        assert!(set(&CancelFlag::register(generation.wrapping_sub(1))));
    }

    #[test]
    fn only_a_folders_whole_path_is_indexed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().display().to_string();
        assert!(folder_path(&path));
        for no in ["", ".", "src", &format!("{path}\n{path}"), &format!("{path}/nothing")] {
            assert!(!folder_path(no), "{no}");
        }
    }

    #[test]
    fn answers_are_kept_for_the_last_uploads() {
        keep_answer(-7, "no entry");
        keep_answer(900_001, " ");
        assert_eq!((answer_of(-7), answer_of(900_001)), (None, None));
        for i in 0..60 {
            keep_answer(910_000 + i, &format!("answer {i}"));
        }
        assert_eq!(answer_of(910_000), None);
        assert_eq!(answer_of(910_059).as_deref(), Some("answer 59"));
    }

    #[test]
    fn upload_slots_respect_the_limit() {
        let running = std::sync::atomic::AtomicU32::new(0);
        assert!(take_slot(&running, 2));
        assert!(take_slot(&running, 2));
        assert!(!take_slot(&running, 2));
        running.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        assert!(take_slot(&running, 2));
        // 0 means "one at a time", never "none".
        let none = std::sync::atomic::AtomicU32::new(0);
        assert!(take_slot(&none, 0));
        assert!(!take_slot(&none, 0));
    }

    #[test]
    fn thumbnail_sits_next_to_the_file() {
        assert_eq!(thumbnail_file(Path::new("/p/firefox_2026.jpg"), "-thumbnail"), PathBuf::from("/p/firefox_2026-thumbnail.png"));
        // Beside the picture, whatever is typed.
        assert_eq!(thumbnail_file(Path::new("/p/a.jpg"), "/../x").parent(), Some(Path::new("/p")));
        for (url, file) in [("https://a.example/b/c.jpg?x=1", true), ("https://a.example/page.html", false), ("https://a.example/", false), ("https://a.example", false), ("https://a.example/b.", false)] {
            assert_eq!(file_link(url), file, "{url}");
        }
    }
}
