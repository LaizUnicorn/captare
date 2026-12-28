//! Commands that reach the UI thread from the tray, hotkeys, IPC, notifications and the
//! command line.

use std::path::PathBuf;

use captare_core::HotkeyAction;
use futures::channel::mpsc::UnboundedSender;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Page {
    History,
    Workflows,
    Destinations,
    /// ShareX custom uploaders (.sxcu): list, import, edit, test.
    CustomUploaders,
    Effects,
    Settings,
    About,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "cmd")]
pub enum Command {
    Run {
        action: HotkeyAction,
        workflow: Option<String>,
    },
    UploadPaths {
        paths: Vec<PathBuf>,
        #[serde(default)]
        workflow: Option<String>,
    },
    /// From the browser extension.
    FromBrowser {
        ask: crate::browser::Ask,
    },
    EditImage {
        path: PathBuf,
    },
    PinImage {
        path: PathBuf,
    },
    /// Import ShareX custom uploader files (`captare FILE.sxcu`, opening one in Explorer).
    ImportUploaders {
        paths: Vec<PathBuf>,
    },
    OpenUrl {
        url: String,
    },
    OpenPath {
        path: PathBuf,
    },
    RevealPath {
        path: PathBuf,
    },
    /// Try again to save a capture that could be saved nowhere (`save_as`: ask where).
    RetrySave {
        id: u64,
        #[serde(default)]
        save_as: bool,
    },
    /// Send an upload that failed again, or give it up (see [`crate::unsent`]).
    RetryUpload {
        id: String,
    },
    DiscardUpload {
        id: String,
    },
    /// Take a file's hash again: it is as it should be now (edited on purpose elsewhere).
    AcceptFile {
        path: PathBuf,
    },
    CopyText {
        text: String,
    },
    ShowMain {
        page: Option<Page>,
    },
    /// Open the Task Settings window.
    ShowTaskSettings {
        page: Option<crate::ui::task_settings::TaskPage>,
    },
    /// The history window's statistics view.
    ShowStats,
    /// Open the Archive viewer.
    ShowArchive,
    /// Open the Debug Log.
    ShowDebugLog,
    /// Open Display Diagnostics.
    ShowDisplayDiagnostics,
    ReloadConfig,
    /// Tray icon primary click: runs the configured tray action.
    TrayClick,
    /// Tray icon middle click.
    TrayMiddleClick,
    /// Open a tool with files.
    OpenWith {
        action: HotkeyAction,
        paths: Vec<PathBuf>,
    },
    /// Open the window of the very first start. Never sent by the command line.
    #[serde(skip)]
    Welcome,
    /// Right click on the tray icon (XEmbed on X11, and Windows): open Captare's tray
    /// menu at this screen position (logical pixels). Never sent by the command line.
    /// macOS shows the native menu instead.
    #[serde(skip)]
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    TrayMenu {
        x: i32,
        y: i32,
    },
    /// Show a message in a window (an error notification with no notification server
    /// running). Never sent by the command line.
    #[serde(skip)]
    ShowMessage {
        heading: String,
        message: String,
    },
    /// Show Captare's notification pop-up. Never sent by the command line.
    #[serde(skip)]
    Toast {
        spec: Box<crate::ui::toast::Spec>,
    },
    SetAfterCapture {
        tasks: Vec<captare_core::AfterCaptureTask>,
    },
    /// Change a setting from a menu. Never sent by the command line.
    #[serde(skip)]
    Set {
        setting: Setting,
    },
    /// Do something with a capture or upload of the history (the tray menu's Recent
    /// Items). Never sent by the command line.
    #[serde(skip)]
    Entry {
        id: i64,
        key: crate::ui::entry_menu::Key,
    },
    /// Bring the window with this id to the front and capture it (Windows).
    #[serde(skip)]
    CaptureWindow {
        id: String,
    },
    /// Start again with administrator rights (Windows).
    #[serde(skip)]
    RestartAsAdmin,
    /// Open Settings at what matches this search.
    #[serde(skip)]
    ShowSetting {
        search: String,
    },
    /// Settings changed the tray icon style (applied without a restart).
    SetTrayStyle {
        style: captare_core::config::TrayIconStyle,
    },
    Quit,
    /// Reload `secrets.toml` (the CLI stored refreshed OAuth tokens).
    ReloadSecrets,
    // ---- Scripted commands (`captare capture …`, `record …`, `status`); they answer
    // the CLI with a [`Reply`] when it waits for one.
    /// Report pid, version, capture backend and recording state.
    Status,
    /// Capture and run the after-capture tasks (like the hotkey); replies with the
    /// [`crate::pipeline::Outcome`].
    Capture {
        kind: captare_core::CaptureKind,
        workflow: Option<String>,
        /// Seconds to wait before capturing (overrides the task's delay).
        delay: Option<f32>,
        /// Include the mouse pointer (overrides the settings).
        cursor: Option<bool>,
    },
    /// Interactive selection only (region, freehand, window pick): the selected image is
    /// written as a private PNG in the runtime directory and its path returned, for the
    /// CLI to save, copy or upload itself.
    Select {
        kind: captare_core::CaptureKind,
        delay: Option<f32>,
        cursor: Option<bool>,
    },
    /// Start a screen recording; replies once it runs (or failed / was cancelled).
    RecordStart {
        gif: bool,
        target: RecordTarget,
        workflow: Option<String>,
    },
    /// Stop (or abort) the recording; replies once the file has been processed.
    RecordStop {
        abort: bool,
    },
    /// Pause (`Some(true)`), resume (`Some(false)`) or toggle (`None`) the recording;
    /// replies with whether it is paused.
    RecordPause {
        pause: Option<bool>,
    },
    /// Pick a color on screen; replies with it (nothing is copied).
    PickColor,
    /// Reply once no capture overlay is (still) on screen: a `captare capture … -o` that
    /// grabs the screen itself asks this first, so it doesn't catch an overlay that is
    /// just closing.
    WaitForOverlay,
}

/// A setting that menus change (see [`crate::menu_model`]).
#[derive(Debug, Clone, PartialEq)]
pub enum Setting {
    /// Turn these on or off.
    AfterCapture(captare_core::AfterCaptureTask),
    AfterUpload(captare_core::AfterUploadTask),
    ShowCursor,
    DelayOnce,
    ToolbarLock,
    ToolbarOnTop,
    ToolbarAtStart,
    /// Choose these.
    Delay(u32),
    EffectsPreset(String),
    Destination(captare_upload::DataKind, String),
    ShareService(String),
    /// The frame rate of videos (`gif` false) or animations, from the recording bar: of
    /// `workflow` when it has its own recording settings, else the default one.
    FrameRate { gif: bool, workflow: Option<String>, fps: u32, monitor: bool },
}

impl Setting {
    pub fn apply(self, c: &mut captare_core::Config) {
        use captare_upload::DataKind as K;
        match self {
            Setting::FrameRate { gif, workflow, fps, monitor } => {
                use captare_core::task::TaskGroup;
                let set = move |r: &mut captare_core::config::RecordingSettings| {
                    if gif {
                        (r.gif_fps, r.gif_fps_monitor) = (fps, monitor);
                    } else {
                        (r.fps, r.fps_monitor) = (fps, monitor);
                    }
                };
                let own = workflow.as_deref().and_then(|n| c.workflows.iter().position(|w| w.name == n)).filter(|i| c.workflow_has_own(*i, TaskGroup::Recording));
                match own {
                    Some(i) => c.edit_workflow(i, TaskGroup::Recording, |c| set(&mut c.recording)),
                    None => set(&mut c.recording),
                }
            }
            Setting::AfterCapture(t) => crate::tray::toggle_task(&mut c.task.after_capture, t),
            Setting::AfterUpload(t) => match c.task.after_upload.iter().position(|x| *x == t) {
                Some(i) => drop(c.task.after_upload.remove(i)),
                None => c.task.after_upload.push(t),
            },
            Setting::ShowCursor => c.capture.show_cursor = !c.capture.show_cursor,
            Setting::DelayOnce => c.capture.delay_once = !c.capture.delay_once,
            Setting::ToolbarLock => c.actions_toolbar.lock_position = !c.actions_toolbar.lock_position,
            Setting::ToolbarOnTop => c.actions_toolbar.stay_on_top = !c.actions_toolbar.stay_on_top,
            Setting::ToolbarAtStart => c.actions_toolbar.open_at_start = !c.actions_toolbar.open_at_start,
            // Choosing what is on already turns it off.
            Setting::Delay(s) => c.task.capture_delay = if c.task.capture_delay == s as f32 { 0.0 } else { s as f32 },
            Setting::EffectsPreset(n) => c.task.effects_preset = Some(n),
            Setting::Destination(K::Image, id) => switch(&mut c.task.image_destination, id),
            Setting::Destination(K::Text, id) => switch(&mut c.task.text_destination, id),
            Setting::Destination(K::File, id) => switch(&mut c.task.file_destination, id),
            Setting::Destination(K::Url, id) => switch(&mut c.task.url_shortener, id),
            Setting::ShareService(id) => switch(&mut c.share_service, id),
        }
    }
}

/// Use uploader or sharing service `id`, or none (empty) when it is the one in use.
pub fn switch(current: &mut String, id: String) {
    *current = if *current == id { String::new() } else { id };
}

/// `captare status` as reported by the running instance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InstanceStatus {
    pub pid: u32,
    pub version: String,
    /// The capture backend in use (`None` until it has been created).
    pub capture_backend: Option<String>,
    /// The configured backend (`auto`, `kwin`, …).
    pub capture_backend_setting: String,
    pub recording: bool,
    pub overlay_open: bool,
    /// Global-shortcut backend, when shortcuts are registered.
    pub hotkeys: Option<String>,
    /// Detected session and desktop, screenshot chain, window list and overlay kind.
    #[serde(default)]
    pub desktop: Vec<(String, String)>,
}

/// What `captare record start` records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordTarget {
    Region,
    Fullscreen,
    ActiveWindow,
    CustomRegion,
    LastRegion,
    Audio,
}

/// How a command ended, as sent back to a waiting CLI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplyStatus {
    Ok,
    /// The user dismissed the overlay / editor / dialog.
    Cancelled,
    Error,
}

/// The answer to a command the CLI waits for.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Reply {
    pub status: ReplyStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub data: serde_json::Value,
}

impl Reply {
    pub fn ok() -> Reply {
        Reply { status: ReplyStatus::Ok, message: None, data: serde_json::Value::Null }
    }
    pub fn data(data: impl Serialize) -> Reply {
        Reply { status: ReplyStatus::Ok, message: None, data: serde_json::to_value(data).unwrap_or_default() }
    }
    pub fn cancelled() -> Reply {
        Reply { status: ReplyStatus::Cancelled, message: None, data: serde_json::Value::Null }
    }
    pub fn error(message: impl std::fmt::Display) -> Reply {
        Reply { status: ReplyStatus::Error, message: Some(message.to_string()), data: serde_json::Value::Null }
    }
}

/// Where a command's [`Reply`] goes. Dropping it unanswered replies "ok", so commands
/// that have nothing to report need no special handling.
pub struct Responder(Option<futures::channel::oneshot::Sender<Reply>>);

impl Responder {
    pub fn new() -> (Responder, futures::channel::oneshot::Receiver<Reply>) {
        let (tx, rx) = futures::channel::oneshot::channel();
        (Responder(Some(tx)), rx)
    }

    pub fn send(mut self, r: Reply) {
        if let Some(tx) = self.0.take() {
            let _ = tx.send(r);
        }
    }
}

impl Drop for Responder {
    fn drop(&mut self) {
        if let Some(tx) = self.0.take() {
            let _ = tx.send(Reply::ok());
        }
    }
}

/// Send `r` to an optional responder.
pub fn reply(to: Option<Responder>, r: Reply) {
    if let Some(to) = to {
        to.send(r);
    }
}

impl Command {
    pub fn run(action: HotkeyAction) -> Command {
        Command::Run { action, workflow: None }
    }
}

/// What it does, for the log: never clipboard text or whole links.
impl std::fmt::Display for Command {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let wf = |w: &Option<String>| crate::trail::workflow(w.as_deref());
        match self {
            Command::Run { action, workflow } => write!(f, "run {}{}", action.id(), wf(workflow)),
            Command::UploadPaths { paths, workflow } => match &paths[..] {
                [p] => write!(f, "upload {}{}", p.display(), wf(workflow)),
                _ => write!(f, "upload {} files or folders{}", paths.len(), wf(workflow)),
            },
            Command::FromBrowser { ask } => match ask {
                crate::browser::Ask::UploadLink(u) => write!(f, "upload {} from the browser", crate::trail::link(u)),
                crate::browser::Ask::UploadText(t) => write!(f, "upload text from the browser ({} characters)", t.chars().count()),
                crate::browser::Ask::Shorten(u) => write!(f, "shorten {} from the browser", crate::trail::link(u)),
            },
            Command::EditImage { path } => write!(f, "edit {}", path.display()),
            Command::PinImage { path } => write!(f, "pin {}", path.display()),
            Command::ImportUploaders { paths } => write!(f, "import {} custom uploader file(s)", paths.len()),
            Command::OpenUrl { url } => write!(f, "open {}", crate::trail::link(url)),
            Command::OpenPath { path } => write!(f, "open {}", path.display()),
            Command::RevealPath { path } => write!(f, "show {} in its folder", path.display()),
            Command::RetrySave { id, save_as: false } => write!(f, "try again to save unsaved capture {id}"),
            Command::RetrySave { id, save_as: true } => write!(f, "save unsaved capture {id} as"),
            Command::RetryUpload { .. } => f.write_str("send an unsent upload again"),
            Command::DiscardUpload { .. } => f.write_str("discard an unsent upload"),
            Command::AcceptFile { path } => write!(f, "take the hash of {} again", path.display()),
            Command::CopyText { text } => write!(f, "copy text ({} characters)", text.chars().count()),
            Command::ShowMain { page: Some(p) } => write!(f, "show the main window ({p:?})"),
            Command::ShowMain { page: None } => f.write_str("show the main window"),
            Command::ShowTaskSettings { page: Some(p) } => write!(f, "show the task settings ({p:?})"),
            Command::ShowTaskSettings { page: None } => f.write_str("show the task settings"),
            Command::ShowMessage { heading, .. } => write!(f, "show the message \"{heading}\""),
            Command::Toast { .. } => f.write_str("show a notification"),
            Command::SetAfterCapture { tasks } => write!(f, "set the after-capture tasks to {tasks:?}"),
            Command::Capture { kind, workflow, delay, cursor } => {
                write!(f, "capture {}{}", HotkeyAction::Capture(*kind).id(), wf(workflow))?;
                delay.map_or(Ok(()), |d| write!(f, ", delay {d} s"))?;
                cursor.map_or(Ok(()), |c| write!(f, ", cursor {}", if c { "on" } else { "off" }))
            }
            Command::Select { kind, .. } => write!(f, "select {}", HotkeyAction::Capture(*kind).id()),
            Command::RecordStart { gif, target, workflow } => write!(f, "start recording {target:?}{}{}", if *gif { " as GIF" } else { "" }, wf(workflow)),
            Command::OpenWith { action, paths } => write!(f, "open {} with {} file(s)", action.id(), paths.len()),
            // Only a name, numbers or settings.
            Command::ShowStats
            | Command::ShowArchive
            | Command::ShowDebugLog
            | Command::ShowDisplayDiagnostics
            | Command::ReloadConfig
            | Command::TrayClick
            | Command::TrayMiddleClick
            | Command::TrayMenu { .. }
            | Command::Welcome
            | Command::SetTrayStyle { .. }
            | Command::Set { .. }
            | Command::Entry { .. }
            | Command::CaptureWindow { .. }
            | Command::RestartAsAdmin
            | Command::ShowSetting { .. }
            | Command::Quit
            | Command::ReloadSecrets
            | Command::Status
            | Command::RecordStop { .. }
            | Command::RecordPause { .. }
            | Command::PickColor
            | Command::WaitForOverlay => write!(f, "{self:?}"),
        }
    }
}

/// A command on its way to the UI thread: where its reply goes, and who sent it.
pub type Sent = (Command, Option<Responder>, &'static str);

/// Cloneable, thread-safe sender used by every integration.
#[derive(Clone)]
pub struct Commands {
    tx: UnboundedSender<Sent>,
    from: &'static str,
}

impl Commands {
    pub fn new(tx: UnboundedSender<Sent>) -> Commands {
        Commands { tx, from: "a window" }
    }

    /// The same for another sender (named in the log).
    pub fn from(&self, from: &'static str) -> Commands {
        Commands { tx: self.tx.clone(), from }
    }

    pub fn send(&self, c: Command) {
        if let Err(e) = self.tx.unbounded_send((c, None, self.from)) {
            log::warn!("Captare is closing; dropped a command from {}: {}", self.from, e.into_inner().0);
        }
    }

    /// Send a command whose [`Reply`] goes to `r`.
    pub fn send_with_reply(&self, c: Command, r: Responder) {
        if let Err(e) = self.tx.unbounded_send((c, Some(r), self.from)) {
            // Dropping the responder here would answer "ok"; say what happened instead.
            if let (_, Some(r), _) = e.into_inner() {
                r.send(Reply::error("Captare is shutting down"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choosing_what_is_on_turns_it_off() {
        use captare_upload::DataKind as K;
        let mut c = captare_core::Config::default();
        c.task.image_destination = "catbox".into();
        for want in ["", "catbox"] {
            Setting::Destination(K::Image, "catbox".into()).apply(&mut c);
            assert_eq!(c.task.image_destination, want);
        }
        Setting::Destination(K::Image, "imgur".into()).apply(&mut c);
        assert_eq!(c.task.image_destination, "imgur", "another one is switched to");
        c.share_service = "email".into();
        Setting::ShareService("email".into()).apply(&mut c);
        assert_eq!(c.share_service, "");
        for want in [3.0, 0.0] {
            Setting::Delay(3).apply(&mut c);
            assert_eq!(c.task.capture_delay, want);
        }
    }
}
