//! Global application state, stored as a gpui `Global`.

use std::sync::{Arc, Mutex};

use captare_capture::Capturer;
use captare_core::Config;
use captare_core::config::Secrets;
use captare_core::history::History;
use captare_upload::Registry;
use gpui::{AnyWindowHandle, App, Global};

use crate::command::Commands;

pub struct AppState {
    pub config: Config,
    pub secrets: Secrets,
    pub registry: Arc<Registry>,
    pub history: Arc<Mutex<History>>,
    /// Lazily created on a background thread; capture backends can block on D-Bus.
    pub capturer: Arc<Mutex<Option<Capturer>>>,
    pub commands: Commands,
    pub recorder: Arc<Mutex<Option<captare_capture::record::Recorder>>>,
    pub hotkeys: Option<Arc<captare_capture::hotkeys::HotkeyManager>>,
    pub main_window: Option<AnyWindowHandle>,
    /// A capture overlay is open; ignore repeated triggers until it closes.
    pub overlay_open: bool,
    pub auto_capture_running: Arc<std::sync::atomic::AtomicBool>,
    pub _watcher: Option<captare_tools::watch::FolderWatcher>,
}

impl Global for AppState {}

impl AppState {
    pub fn get(cx: &App) -> &AppState {
        cx.global::<AppState>()
    }

    pub fn config(cx: &App) -> &Config {
        &cx.global::<AppState>().config
    }

    /// Mutate the config and persist it.
    pub fn update_config(cx: &mut App, f: impl FnOnce(&mut Config)) {
        let st = cx.global_mut::<AppState>();
        let before = log::log_enabled!(log::Level::Info).then(|| st.config.clone());
        let logging_before = st.config.logging.clone();
        let integrity_before = st.config.integrity.clone();
        f(&mut st.config);
        let integrity_after = (st.config.integrity != integrity_before).then(|| st.config.integrity.clone());
        if st.config.logging != logging_before {
            captare_core::logs::configure(st.config.logging.clone());
        }
        if let Some(b) = before {
            for c in st.config.changes_from(&b) {
                log::info!("setting changed: {c}");
            }
        }
        // Before the file is written: a camera in use is let go at once.
        captare_capture::webcam::set_blocked(st.config.general.block_webcam);
        let saved = st.config.save();
        crate::app::report_save(&saved, cx);
        crate::app::sync_tray(cx);
        if let Some(after) = integrity_after {
            crate::integrity::settings_changed(&integrity_before, &after, cx);
        }
        // A setting shown in several windows (Task Settings, Settings, the recording bar,
        // menus) shows the new value in all of them, not only where it was changed. After
        // this frame: History saves its view options while drawing (only when they changed,
        // so this can't redraw in a loop).
        cx.defer(|cx| cx.refresh_windows());
    }

    /// Run `f` with the capturer on the calling (background) thread, creating it on first use.
    pub fn with_capturer<R>(
        cap: &Arc<Mutex<Option<Capturer>>>,
        backend: captare_core::config::CaptureBackend,
        f: impl FnOnce(&Capturer) -> anyhow::Result<R>,
    ) -> anyhow::Result<R> {
        let mut guard = cap.lock().map_err(|_| anyhow::anyhow!("capturer lock poisoned"))?;
        if guard.is_none() {
            *guard = Some(Capturer::new(backend)?);
        }
        f(guard.as_ref().expect("initialized above"))
    }
}
