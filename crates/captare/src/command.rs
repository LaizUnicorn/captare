//! Commands that reach the UI thread from the tray, hotkeys, IPC, notifications and the
//! command line.

use std::path::PathBuf;

use captare_core::HotkeyAction;
use futures::channel::mpsc::UnboundedSender;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Page {
    Capture,
    Upload,
    Tools,
    History,
    Workflows,
    Tasks,
    AfterUpload,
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
    CopyText {
        text: String,
    },
    ShowMain {
        page: Option<Page>,
    },
    /// The history window's statistics view.
    ShowStats,
    /// Open the Archive viewer.
    ShowArchive,
    ReloadConfig,
    /// Tray icon primary click: runs the configured tray action.
    TrayClick,
    /// Tray icon middle click.
    TrayMiddleClick,
    /// Right click on the tray icon (XEmbed on X11, and Windows): open Captare's tray
    /// menu at this screen position (logical pixels). Never sent by the command line.
    #[serde(skip)]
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

/// Cloneable, thread-safe sender used by every integration.
#[derive(Clone)]
pub struct Commands(pub UnboundedSender<(Command, Option<Responder>)>);

impl Commands {
    pub fn send(&self, c: Command) {
        if self.0.unbounded_send((c, None)).is_err() {
            log::warn!("command channel closed");
        }
    }

    /// Send a command whose [`Reply`] goes to `r`.
    pub fn send_with_reply(&self, c: Command, r: Responder) {
        if let Err(e) = self.0.unbounded_send((c, Some(r))) {
            // Dropping the responder here would answer "ok"; say what happened instead.
            if let (_, Some(r)) = e.into_inner() {
                r.send(Reply::error("Captare is shutting down"));
            }
        }
    }
}
