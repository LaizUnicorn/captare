//! Application bootstrap and command dispatch.

use gpui::AppContext as _;
use std::sync::{Arc, Mutex};

use captare_core::config::Secrets;
use captare_core::history::History;
use captare_core::{CaptureKind, Config, HotkeyAction};
use futures::StreamExt;
use gpui::{App, Global, QuitMode};
use gpui_ce_elements::editable_text::actions::{DEFAULT_INPUT_CONTEXT, default_bindings};

use crate::command::{Command, Commands, Page};
use crate::i18n::tr;
use crate::state::AppState;
use crate::theme::Theme;
use crate::{pipeline, ui};

pub(crate) struct TrayGlobal(pub(crate) Option<crate::tray::TrayHandle>);
impl Global for TrayGlobal {}

/// Bring the tray menu up to date (after settings, the recording or the history changed).
pub fn sync_tray(cx: &App) {
    if let Some(Some(t)) = cx.try_global::<TrayGlobal>().map(|g| g.0.as_ref()) {
        if t.has_native_menu() {
            t.set_menu(crate::tray::native_menu(cx));
        }
        t.set_click_hint(tray_click_hint(cx));
    }
}

/// The tray icon's tooltip line for a click: the action chosen in Settings.
fn tray_click_hint(cx: &App) -> String {
    trf!("Click: {action}", action = crate::i18n::action_label(&AppState::config(cx).general.tray_click_action))
}

/// Keys for text fields, without Escape: as a binding it blurred the field and stopped
/// there, so the window never saw Escape (closing a dialog, finishing a text, clearing a
/// search) and was left with no focus, and so no shortcuts, until clicked.
fn text_field_bindings() -> Vec<gpui::KeyBinding> {
    default_bindings()
        .as_keybindings(Some(DEFAULT_INPUT_CONTEXT))
        .filter(|b| !b.action().as_any().is::<gpui_ce_elements::editable_text::actions::Escape>())
        .collect()
}

/// Run the app (tray, hotkeys, IPC). `background`: never open the main window on start.
/// `replace`: another instance may still run (only for the log). The caller has claimed the
/// instance (see [`crate::ipc::claim`]).
pub fn run(initial: Option<Command>, background: bool, replace: bool) {
    captare_core::logs::is_app();
    crate::trail::is_app();
    let started = std::time::Instant::now();
    let about = crate::diagnostics::about();
    log::info!("{about}\nStarted {}{}", if background { "in the background" } else { "by the user" }, if replace { ", replacing the running copy" } else { "" });
    let (tx, mut rx) = futures::channel::mpsc::unbounded::<crate::command::Sent>();
    let commands = Commands::new(tx);
    // First of all: others started at the same moment wait to hand over their commands,
    // which are run once everything is ready.
    if let Err(e) = crate::ipc::serve(commands.clone()) {
        log::error!("IPC unavailable, `captare <action>` can't reach this instance: {e:#}");
    }

    // Graphics card or CPU Only: the platform layer needs it before it is created.
    crate::render::apply();
    gpui_platform::application().with_assets(ui::widgets::Assets).with_quit_mode(QuitMode::Explicit).run(move |cx: &mut App| {
        cx.bind_keys(text_field_bindings());

        let had_settings = captare_core::paths::config_file().exists();
        let config = Config::load();
        let t0 = std::time::Instant::now();
        let lang = crate::i18n::set_language(&config.general.language);
        log::debug!("UI language {lang} ({:.1} ms)", t0.elapsed().as_secs_f64() * 1000.0);
        let secrets = Secrets::load();
        let mut problems: Vec<String> = config.load_error.iter().chain(&secrets.load_error).map(unreadable_text).collect();
        let history = History::open_default()
            .or_else(|e| {
                log::error!("history database unavailable ({e:#}); using an in-memory history");
                problems.push(trf!("The history can't be opened ({error}). New entries are kept only until Captare closes, and nothing is archived.", error = e));
                History::open_in_memory()
            })
            .expect("in-memory sqlite");
        std::thread::spawn(crate::import::cleanup_old);
        let registry = Arc::new(captare_upload::Registry::load(&config));

        cx.set_global(Theme::of(&config.general, cx.window_appearance()));

        crate::icon_theme::set(&config.general.icon_theme);
        set_file_manager(&config.general.file_manager);
        let show_tray = config.general.show_tray_icon;
        let start_in_tray = config.general.start_in_tray;
        captare_capture::webcam::set_blocked(config.general.block_webcam);
        cx.set_global(AppState {
            config,
            secrets,
            registry,
            history: Arc::new(Mutex::new(history)),
            capturer: Arc::new(Mutex::new(None)),
            commands: commands.clone(),
            hotkeys: None,
            main_window: None,
            overlay_open: false,
            auto_capture_running: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            _watcher: None,
        });

        // Dark mode, accent and icon theme from the desktop's settings where the portal
        // doesn't say (off the UI thread; re-applied when it answers).
        crate::theme::probe(cx);
        // Learn early whether a notification server runs (Settings warns when none does).
        cx.background_spawn(async { captare_capture::notify::supports_actions() }).detach();
        // Windows drops notifications from an unregistered app ID: register Captare's
        // (per user), with the icon its notifications show.
        #[cfg(windows)]
        cx.background_spawn(async {
            let icon = saved_icon(&captare_core::paths::data_dir().join("notification-icon.png"));
            if icon.is_none() {
                log::warn!("Windows notifications have no icon: it can't be written to {}", captare_core::paths::data_dir().display());
            }
            if let Err(e) = captare_capture::notify::register_app_id(icon.as_deref()) {
                log::warn!("cannot register for Windows notifications: {e:#}");
            }
        })
        .detach();
        crate::shell_integration::repair(cx);
        // Also for a browser that is new, or Captare in another place.
        if AppState::config(cx).general.browser_extension && crate::browser::supported() {
            cx.background_spawn(async { crate::trail::failed("cannot set up the browser extension", crate::browser::set(true)) }).detach();
        }

        // Only now: a second copy that just hands over a command isn't a run of its own.
        let last_run = crate::crash::begin(&about);
        crate::debug_hooks::crash_soon();
        log::info!("settings in use:\n{}", crate::diagnostics::settings(AppState::config(cx)));
        {
            let config = AppState::config(cx).clone();
            cx.background_spawn(async move {
                log::info!("surroundings:\n{}", crate::diagnostics::surroundings(&config));
                captare_core::logs::clean_up(config.logging.keep_days);
            })
            .detach();
        }

        cx.set_global(TrayGlobal(None));
        set_tray_visible(show_tray, cx);
        let has_tray = cx.global::<TrayGlobal>().0.is_some();

        // Early: the main window may open next.
        #[cfg(target_os = "linux")]
        std::thread::spawn(ui::placement_kwin::load);
        start_hotkeys(cx);
        start_watchers(cx);
        warm_up_capturer(cx);

        // Command loop.
        cx.spawn(async move |cx| {
            while let Some((cmd, reply, from)) = rx.next().await {
                cx.update(|cx| dispatch(cmd, reply, from, cx));
            }
        })
        .detach();

        // The tray is wanted but there is none (yet): at login the panel may start after
        // us, so keep looking for a while before telling the user how to get one.
        let wait_for_tray = show_tray && !has_tray;
        let nothing_to_show = background && initial.is_none();
        // The first start after installing or updating opens the window, whatever
        // "Start Minimized to Tray" says, so a new install doesn't seem to do nothing.
        let first_run = crate::updater::first_run_of_this_version();
        #[cfg(target_os = "linux")]
        crate::icon_refresh::start(cx);
        crate::updater::start(cx);
        crate::media::remove_old_ffmpeg();
        ui::recording::warm_up(cx);
        #[cfg(windows)]
        cx.set_reduce_motion(!captare_capture::animations_enabled());
        crate::archiving::start(cx);
        crate::backup::start(cx);
        crate::integrity::start(cx);
        crate::unsent::start(cx);
        crate::found_files::look(std::time::Duration::from_secs(20), cx);
        crate::menu_model::refresh(cx);
        if AppState::config(cx).actions_toolbar.open_at_start {
            ui::actions_toolbar::open(cx);
        }
    #[cfg(debug_assertions)]
    if let Some((x, y)) = crate::debug_hooks::value(crate::debug_hooks::TRAY_MENU).and_then(|v| {
        let (x, y) = v.split_once(',')?;
        Some((x.trim().parse::<f64>().ok()?, y.trim().parse::<f64>().ok()?))
    }) {
        #[cfg(windows)]
        let (x, y) = crate::tray::to_logical(x, y);
        #[cfg(not(windows))]
        let (x, y) = (x as i32, y as i32);
        AppState::get(cx).commands.send(Command::TrayMenu { x, y });
    }
        if !problems.is_empty() {
            commands.send(Command::ShowMessage { heading: tr("Captare Couldn't Read Its Files").into(), message: problems.join("\n\n") });
        }
        match initial {
            Some(c) => commands.from("the command line").send(c),
            None if first_run => {
                // After an update the window comes to the front, also when the user went on
                // working while it was installed: they asked for it. Only a full-screen
                // program (a game, a presentation) keeps its place; a notification then
                // says where the window is.
                let updated = crate::updater::updated_from().is_some();
                // Never for someone who has settings already.
                let welcome = !updated && !had_settings;
                crate::updater::mark_first_run_done();
                let busy = updated && ui::toast::fullscreen_in_front();
                if busy {
                    log::debug!("a full-screen program is in front: the window opens behind it");
                    ui::main_window::open_next_behind();
                    #[cfg(windows)]
                    ui::main_window::keep_behind(captare_capture::foreground_window(), cx);
                    pipeline::notify_text(
                        trf!("Captare was updated to {version}", version = crate::updater::current()),
                        tr("Its window is open behind your work."),
                        cx,
                    );
                }
                commands.send(Command::ShowMain { page: None });
                if !busy {
                    ui::main_window::bring_to_front_when_open(updated, cx);
                }
                if welcome {
                    commands.send(Command::Welcome);
                }
            }
            // `--background` (autostart) opens no window while a tray icon can appear; if
            // none does, the window opens after all, or the app would be unreachable.
            None if background => {
                if !show_tray {
                    log::info!("running in the background without a tray icon; open the window with `captare open`");
                }
            }
            // Opened by the user: in front of the other windows.
            None if !start_in_tray || !has_tray => {
                commands.send(Command::ShowMain { page: None });
                ui::main_window::bring_to_front_when_open(false, cx);
            }
            None => {}
        }
        if wait_for_tray {
            watch_for_tray(nothing_to_show, cx);
        }
        crate::stall::start(cx);
        crate::debug_hooks::freeze_soon(cx);
        if let Some(captare_core::logs::LastRun::Crashed(report) | captare_core::logs::LastRun::Froze(report)) = last_run {
            ui::debug::tell_about_crash(report, cx);
        }
        log::info!("ready after {} ms", started.elapsed().as_millis());
    });
}

/// What to tell the user about a settings or secrets file that can't be read.
fn unreadable_text(u: &captare_core::config::Unreadable) -> String {
    let mut s = trf!(
        "{file} can't be read, so Captare started without it: {reason}\nThe file is left as it is and changes are not saved. Repair it, or rename or delete it to start over, then start Captare again.",
        file = u.file.display(),
        reason = u.reason
    );
    if let Some(c) = &u.copy {
        s.push('\n');
        s.push_str(&trf!("A copy is in {path}", path = c.display()));
    }
    s
}

/// Tell the user when the settings or secrets can't be saved: once, until saving works again.
pub(crate) fn report_save(saved: &captare_core::Result<()>, cx: &App) {
    report_save_for(saved, false, cx);
}

/// Same as [`report_save`], with a separate "already told" flag for `secrets.toml`.
pub(crate) fn report_save_secrets(saved: &captare_core::Result<()>, cx: &App) {
    report_save_for(saved, true, cx);
}

fn report_save_for(saved: &captare_core::Result<()>, secrets: bool, cx: &App) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static TOLD_CONFIG: AtomicBool = AtomicBool::new(false);
    static TOLD_SECRETS: AtomicBool = AtomicBool::new(false);
    let told = if secrets { &TOLD_SECRETS } else { &TOLD_CONFIG };
    match saved {
        Ok(()) => told.store(false, Ordering::Relaxed),
        Err(e) => {
            log::error!("saving {}: {e}", if secrets { "secrets" } else { "settings" });
            if !told.swap(true, Ordering::Relaxed) {
                AppState::get(cx).commands.send(Command::ShowMessage { heading: tr("Settings Not Saved").into(), message: e.to_string() });
            }
        }
    }
}

/// Create the capture backend early so the first screenshot is instant.
fn warm_up_capturer(cx: &mut App) {
    let st = AppState::get(cx);
    let cap = st.capturer.clone();
    let backend = st.config.capture.backend;
    cx.background_spawn(async move {
        // Also learn the true monitor layout, so windows fit the screen (gpui reports
        // physical sizes with fractional scaling).
        match AppState::with_capturer(&cap, backend, |c| Ok((c.backend_name(), c.layout()))) {
            Ok((name, layout)) => {
                log::debug!("capture backend ready: {name}");
                match layout {
                    Ok(l) => {
                        log::info!("capture backend {name}, monitors:
{}", crate::diagnostics::monitors(&l));
                        crate::ui::window::remember_layout(&l)
                    }
                    Err(e) => log::debug!("monitor layout unavailable: {e:#}"),
                }
            }
            Err(e) => log::warn!("capture backend unavailable: {e:#}"),
        }
    })
    .detach();
}

/// Changes of the shortcut registration, one after another. Two at once would leave the older
/// keys in place when the older one ends last, and a registration that is dropped releases
/// keys a newer one has just taken.
struct Turns {
    /// The change asked for last: one before it that hasn't begun is left out.
    newest: std::sync::atomic::AtomicU64,
    one_at_a_time: smol::lock::Mutex<()>,
}

static HOTKEY_TURNS: Turns = Turns::new();

impl Turns {
    const fn new() -> Turns {
        Turns { newest: std::sync::atomic::AtomicU64::new(0), one_at_a_time: smol::lock::Mutex::new(()) }
    }

    /// Ask for a change: the ones before it are superseded.
    fn ask(&self) -> u64 {
        self.newest.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1
    }

    fn is_newest(&self, turn: u64) -> bool {
        self.newest.load(std::sync::atomic::Ordering::SeqCst) == turn
    }

    /// Wait until the change before `turn` has ended; `None` when `turn` was superseded.
    async fn wait(&self, turn: u64) -> Option<smol::lock::MutexGuard<'_, ()>> {
        let guard = self.one_at_a_time.lock().await;
        self.is_newest(turn).then_some(guard)
    }
}

/// Why the shortcut backend couldn't start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HotkeyError {
    /// The desktop has no GlobalShortcuts portal: only its own config can bind keys.
    NoPortal,
    /// Anything else (the portal refused, no X server…), as reported.
    Other(String),
}

static HOTKEY_ERROR: Mutex<Option<HotkeyError>> = Mutex::new(None);

fn set_hotkey_error(e: Option<HotkeyError>) {
    if let Ok(mut g) = HOTKEY_ERROR.lock() {
        *g = e;
    }
}

/// The last shortcut registration error, if registration failed.
pub fn hotkey_error() -> Option<HotkeyError> {
    HOTKEY_ERROR.lock().ok().and_then(|g| g.clone())
}

/// The bindings last handed to the shortcut backend (empty while shortcuts are off), so
/// Hotkey Settings can tell edits that aren't applied yet.
static APPLIED_BINDINGS: Mutex<Vec<captare_capture::hotkeys::Binding>> = Mutex::new(Vec::new());

fn set_applied(b: Vec<captare_capture::hotkeys::Binding>) {
    if let Ok(mut g) = APPLIED_BINDINGS.lock() {
        *g = b;
    }
}

/// Whether the workflows' shortcuts differ from the registered ones.
pub fn hotkeys_pending(cx: &App) -> bool {
    let cfg = AppState::config(cx);
    if cfg.general.hotkey_backend == captare_core::config::HotkeyBackend::None || !cfg.general.hotkeys_enabled {
        return false;
    }
    APPLIED_BINDINGS.lock().map(|g| *g != hotkey_bindings(&cfg.workflows)).unwrap_or(false)
}

/// Turn hotkeys on or off (ShareX "Disable hotkeys"), registering them if needed.
pub fn set_hotkeys_enabled(on: bool, cx: &mut App) {
    AppState::update_config(cx, |c| c.general.hotkeys_enabled = on);
    log::info!("global shortcuts turned {}", if on { "on" } else { "off" });
    let portal = AppState::get(cx).hotkeys.as_ref().map(|h| h.backend_name()) == Some("portal");
    if let Some(h) = &AppState::get(cx).hotkeys {
        h.set_enabled(on);
    } else if on {
        start_hotkeys(cx);
    }
    // Shortcuts changed while paused (through the portal they are applied on request).
    if on && !portal && hotkeys_pending(cx) {
        start_hotkeys(cx);
    }
}

/// The global shortcuts for the config: enabled workflows, one per workflow name (the
/// first wins, as for `workflow:<name>`: a key that ran a later workflow of the same name
/// would start the first one's action). Workflows without a key come with an empty
/// accelerator: KDE Plasma lists them in System Settings so a key can be set there too;
/// the other backends skip them.
pub fn hotkey_bindings(workflows: &[captare_core::task::Workflow]) -> Vec<captare_capture::hotkeys::Binding> {
    let mut seen = std::collections::HashSet::new();
    workflows
        .iter()
        .filter(|w| !w.name.trim().is_empty())
        .filter(|w| seen.insert(w.name.as_str()))
        .filter(|w| w.enabled)
        .map(|w| {
            let s = w.shortcut.as_deref().map(str::trim).unwrap_or_default();
            captare_capture::hotkeys::Binding { id: w.name.clone(), label: w.name.clone(), accelerator: s.to_string() }
        })
        .collect()
}

/// Keys changed in the desktop's shortcut settings (KDE System Settings): write them to
/// the workflows, so Hotkey Settings shows what the desktop uses.
fn apply_desktop_key_changes(changes: Vec<captare_capture::hotkeys::KeyChange>, cx: &mut App) {
    let mut changed = false;
    AppState::update_config(cx, |c| {
        for ch in &changes {
            // The first workflow of that name owns the shortcut (see hotkey_bindings).
            if let Some(w) = c.workflows.iter_mut().find(|w| w.name == ch.id)
                && w.shortcut.as_deref().map(str::trim).filter(|s| !s.is_empty()) != ch.accelerator.as_deref()
            {
                w.shortcut = ch.accelerator.clone();
                changed = true;
            }
        }
    });
    if !changed {
        return;
    }
    report_save(&AppState::config(cx).save(), cx);
    // The desktop already has these keys: nothing left to apply.
    set_applied(hotkey_bindings(&AppState::config(cx).workflows));
    cx.refresh_windows();
}

/// "Ignore Repeated Shortcuts", for the thread the shortcuts come from.
pub static REPEAT_MS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Register the workflows' shortcuts (or update them), per the config. Does nothing when
/// shortcuts are off; see [`stop_hotkeys`].
pub fn start_hotkeys(cx: &mut App) {
    let st = AppState::get(cx);
    let cfg = &st.config;
    REPEAT_MS.store(cfg.general.hotkey_repeat_ms, std::sync::atomic::Ordering::Relaxed);
    if cfg.general.hotkey_backend == captare_core::config::HotkeyBackend::None {
        log::info!("global shortcuts are off (backend \"None\")");
        stop_hotkeys(cx);
        return;
    }
    if !cfg.general.hotkeys_enabled {
        log::info!("global shortcuts are paused; not registered");
        return;
    }
    let bindings = hotkey_bindings(&cfg.workflows);
    log::debug!("global shortcuts to register ({:?}): {}", cfg.general.hotkey_backend, bindings.iter().map(|b| format!("{} = {}", b.accelerator, b.id)).collect::<Vec<_>>().join(", "));
    set_applied(bindings.clone());
    let backend = cfg.general.hotkey_backend;
    let commands = st.commands.from(SHORTCUT);
    let turn = HOTKEY_TURNS.ask();
    cx.spawn(async move |cx| {
        // Held until the registration is in place, or dropped again.
        let Some(_turn) = HOTKEY_TURNS.wait(turn).await else {
            return log::debug!("a shortcut registration was superseded before it began");
        };
        match cx.update(|cx| AppState::get(cx).hotkeys.clone().filter(|h| !h.has_ended())) {
            Some(h) => rebind_hotkeys(h, bindings, cx).await,
            None => register_hotkeys(turn, backend, bindings, commands, cx).await,
        }
        cx.update(|cx| cx.refresh_windows());
    })
    .detach();
}

async fn rebind_hotkeys(h: Arc<captare_capture::hotkeys::HotkeyManager>, bindings: Vec<captare_capture::hotkeys::Binding>, cx: &mut gpui::AsyncApp) {
    // The portal may show a dialog: never wait for it on the UI thread. The windows are drawn
    // again once it answered, so Hotkey Settings shows the keys the desktop actually kept.
    #[cfg(target_os = "linux")]
    let r = cx.background_spawn(async move { h.rebind(bindings) }).await;
    #[cfg(not(target_os = "linux"))]
    let r = cx.update(|_| h.rebind(bindings));
    if let Err(e) = r {
        log::warn!("rebinding hotkeys: {e:#}");
    }
}

async fn register_hotkeys(
    turn: u64,
    backend: captare_core::config::HotkeyBackend,
    bindings: Vec<captare_capture::hotkeys::Binding>,
    commands: crate::command::Commands,
    cx: &mut gpui::AsyncApp,
) {
    // Keys changed in the desktop's settings (KDE) come from the backend's thread.
    let last = std::sync::Mutex::new((String::new(), None::<std::time::Instant>));
    let (changes_tx, changes_rx) = smol::channel::unbounded::<Vec<captare_capture::hotkeys::KeyChange>>();
    cx.spawn(async move |cx| {
        while let Ok(changes) = changes_rx.recv().await {
            cx.update(|cx| apply_desktop_key_changes(changes, cx));
        }
    })
    .detach();
    let start = move || {
        captare_capture::hotkeys::HotkeyManager::start_with_changes(
            backend,
            bindings,
            move |id| {
                let every = std::time::Duration::from_millis(REPEAT_MS.load(std::sync::atomic::Ordering::Relaxed).into());
                if !every.is_zero()
                    && let Ok(mut l) = last.lock()
                {
                    let now = std::time::Instant::now();
                    if l.0 == id && l.1.is_some_and(|at| now.duration_since(at) < every) {
                        return log::debug!("the same shortcut again too soon: ignored");
                    }
                    *l = (id.clone(), Some(now));
                }
                commands.send(Command::Run { action: HotkeyAction::RunWorkflow(id), workflow: None });
            },
            move |changes| {
                let _ = changes_tx.send_blocking(changes);
            },
        )
    };
    // Registration may block on a portal dialog; do it off the UI thread. macOS only takes
    // hotkeys from that thread, which this task is on, and never waits.
    #[cfg(not(target_os = "macos"))]
    let registered = cx.background_spawn(async move { start() }).await;
    #[cfg(target_os = "macos")]
    let registered = start();
    cx.update(|cx| match registered {
        // Turned off, or asked for again, while the portal or the desktop was answering. Its
        // error says nothing about the one that counts either.
        _ if !HOTKEY_TURNS.is_newest(turn) => log::debug!("dropping a shortcut registration that was superseded"),
        Ok(m) => {
            m.set_enabled(AppState::config(cx).general.hotkeys_enabled);
            log::info!("global shortcuts: {}", m.backend_name());
            set_hotkey_error(None);
            AppState::get_mut(cx).hotkeys = Some(Arc::new(m));
        }
        Err(e) => {
            log::warn!("global shortcuts unavailable ({e:#}); bind `captare <action>` in your desktop's shortcut settings");
            let error = if e.downcast_ref::<captare_capture::hotkeys::NoShortcutPortal>().is_some() { HotkeyError::NoPortal } else { HotkeyError::Other(format!("{e:#}")) };
            set_hotkey_error(Some(error));
        }
    });
}

/// Unregister all shortcuts (backend "Off"), including a registration still in progress.
pub fn stop_hotkeys(cx: &mut App) {
    HOTKEY_TURNS.ask();
    set_applied(Vec::new());
    set_hotkey_error(None);
    AppState::get_mut(cx).hotkeys = None;
}

/// Set when the tray icon is wanted but the desktop has no tray to show it in.
static TRAY_MISSING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether the tray icon is on but no tray host was found (Settings explains why).
pub fn tray_missing() -> bool {
    TRAY_MISSING.load(std::sync::atomic::Ordering::Relaxed)
}

/// Whether a tray icon is on screen now (a way back to a hidden window).
pub fn tray_shown(cx: &App) -> bool {
    cx.try_global::<TrayGlobal>().is_some_and(|g| g.0.is_some())
}

/// Set while [`watch_for_tray`] runs, so only one watcher looks at a time.
static TRAY_WATCH: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Keep probing for a tray host (StatusNotifierWatcher or X11 tray) for ~30 s after
/// start; show the icon as soon as one appears. If none does, open the main window
/// when nothing else would (`open_main`) and explain once how to get a tray.
fn watch_for_tray(open_main: bool, cx: &mut App) {
    if TRAY_WATCH.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    // Cleared however the watcher ends (done, turned off, or the app quitting).
    struct Watching;
    impl Drop for Watching {
        fn drop(&mut self) {
            TRAY_WATCH.store(false, std::sync::atomic::Ordering::SeqCst);
        }
    }
    cx.spawn(async move |cx| {
        let _watching = Watching;
        for _ in 0..15 {
            cx.background_executor().timer(std::time::Duration::from_secs(2)).await;
            let wanted = cx.update(|cx| AppState::config(cx).general.show_tray_icon && cx.global::<TrayGlobal>().0.is_none());
            if !wanted {
                return;
            }
            if cx.background_spawn(async { crate::tray::host_available() }).await {
                let shown = cx.update(|cx| {
                    set_tray_visible(true, cx);
                    cx.global::<TrayGlobal>().0.is_some()
                });
                if shown {
                    cx.update(|cx| cx.refresh_windows());
                    return;
                }
            }
        }
        cx.update(|cx| {
            if !AppState::config(cx).general.show_tray_icon || cx.global::<TrayGlobal>().0.is_some() {
                return;
            }
            log::warn!("no system tray found; the tray icon stays hidden");
            if open_main {
                ui::main_window::show(None, cx);
            }
            show_no_tray_hint_once(cx);
        });
        // A bar started (or restarted) later still gets the icon: keep checking, slowly.
        loop {
            cx.background_executor().timer(std::time::Duration::from_secs(10)).await;
            let wanted = cx.update(|cx| AppState::config(cx).general.show_tray_icon && cx.global::<TrayGlobal>().0.is_none());
            if !wanted {
                return;
            }
            if cx.background_spawn(async { crate::tray::host_available() }).await {
                log::info!("a system tray appeared; showing the tray icon");
                cx.update(|cx| {
                    set_tray_visible(true, cx);
                    cx.refresh_windows();
                });
            }
        }
    })
    .detach();
}

/// The "how to get a system tray" message, once per installation.
fn show_no_tray_hint_once(cx: &mut App) {
    let marker = captare_core::paths::data_dir().join("no-tray-hint-shown");
    if marker.exists() {
        return log::debug!("the hint about a missing system tray was shown before");
    }
    if let Some(dir) = marker.parent() {
        let _ = captare_core::fsutil::ensure_dir(dir, 0o700);
    }
    if let Err(e) = std::fs::write(&marker, b"") {
        log::warn!("cannot write {} (the hint will show again): {e}", marker.display());
    }
    ui::dialogs::show_message(tr("No System Tray"), &crate::tray::no_tray_hint(), cx);
}

/// Re-apply the monochrome tray icon's color (after the desktop's look was probed).
pub fn refresh_tray_color(cx: &mut App) {
    let mono = AppState::config(cx).general.tray_icon_style == captare_core::config::TrayIconStyle::Monochrome;
    if mono && let Some(t) = &cx.global::<TrayGlobal>().0 {
        t.set_mono(Some(crate::tray::mono_color()));
    }
}

/// Draw the tray icon again (its progress changed).
pub fn refresh_tray_icon(cx: &App) {
    if let Some(Some(t)) = cx.try_global::<TrayGlobal>().map(|g| g.0.as_ref()) {
        t.refresh_icon();
    }
}

/// Show or remove the tray icon now.
pub fn set_tray_visible(on: bool, cx: &mut App) {
    let shown = cx.global::<TrayGlobal>().0.is_some();
    if !on {
        TRAY_MISSING.store(false, std::sync::atomic::Ordering::Relaxed);
    }
    if on == shown {
        return;
    }
    if !on {
        log::info!("tray icon removed");
        cx.global_mut::<TrayGlobal>().0 = None;
        return;
    }
    let cfg = AppState::config(cx);
    let mono = (cfg.general.tray_icon_style == captare_core::config::TrayIconStyle::Monochrome).then(crate::tray::mono_color);
    let menu = if cfg!(windows) { Vec::new() } else { crate::tray::native_menu(cx) };
    match crate::tray::spawn(AppState::get(cx).commands.from("the tray icon"), menu, mono) {
        Ok(t) => {
            log::info!("tray icon shown ({}{})", t.kind(), if mono.is_some() { ", monochrome" } else { "" });
            if ui::recording::is_recording(cx) {
                t.set_recording(true);
            }
            t.set_click_hint(tray_click_hint(cx));
            cx.global_mut::<TrayGlobal>().0 = Some(t);
            TRAY_MISSING.store(false, std::sync::atomic::Ordering::Relaxed);
            // The "No System Tray" hint (shown when none was found at start) is moot now.
            ui::dialogs::close_message(tr("No System Tray"), cx);
        }
        Err(e) => {
            log::warn!("tray icon unavailable: {e:#}");
            TRAY_MISSING.store(true, std::sync::atomic::Ordering::Relaxed);
            // Turned on in Settings before the panel is up (or after it went away): keep
            // looking, as at start. Deferred, so at start the startup's own watcher (which
            // may open the window) is the one that runs.
            cx.defer(|cx| watch_for_tray(false, cx));
        }
    }
}

/// Switch the UI language (`general.language`: "system" or a code) and save it.
pub fn set_language(setting: &str, cx: &mut App) {
    let setting = setting.to_string();
    AppState::update_config(cx, |c| c.general.language = setting);
    apply_language(cx);
}

/// Apply `general.language` now: every window re-renders and the tray menu is rebuilt.
fn apply_language(cx: &mut App) {
    let setting = AppState::config(cx).general.language.clone();
    let before = crate::i18n::current();
    let now = crate::i18n::set_language(&setting);
    if now != before {
        log::info!("UI language: {now}");
        cx.global_mut::<Theme>().font_fallbacks = crate::i18n::font_fallbacks(now);
        sync_tray(cx);
    }
    cx.refresh_windows();
}

/// The file manager folders open in (empty: the desktop's default).
pub fn set_file_manager(id: &str) {
    #[cfg(target_os = "linux")]
    captare_capture::file_manager::set_preferred(Some(id.to_string()));
    #[cfg(not(target_os = "linux"))]
    let _ = id;
}

/// Apply a config that was replaced as a whole (Reload Config, Import Settings): theme,
/// icons, tray, destinations, shortcuts and watch folders follow it without a restart.
/// `before`: the one it replaced.
pub fn apply_config(before: &Config, cx: &mut App) {
    captare_core::logs::configure(AppState::config(cx).logging.clone());
    captare_capture::webcam::set_blocked(AppState::config(cx).general.block_webcam);
    // Extra accounts of a destination are destinations of their own.
    let registry = captare_upload::Registry::load(AppState::config(cx));
    AppState::get_mut(cx).registry = Arc::new(registry);
    let g = AppState::config(cx).general.clone();
    cx.set_global(Theme::of(&g, cx.window_appearance()));
    crate::icon_theme::set(&g.icon_theme);
    set_file_manager(&g.file_manager);
    apply_language(cx);
    set_tray_visible(g.show_tray_icon, cx);
    if let Some(t) = &cx.global::<TrayGlobal>().0 {
        t.set_mono((g.tray_icon_style == captare_core::config::TrayIconStyle::Monochrome).then(crate::tray::mono_color));
    }
    sync_tray(cx);
    REPEAT_MS.store(g.hotkey_repeat_ms, std::sync::atomic::Ordering::Relaxed);
    crate::updater::apply_badge(cx);
    #[cfg(windows)]
    crate::ui::main_window::apply_on_top(cx);
    crate::unsent::plan(cx);
    crate::menu_model::refresh(cx);
    let (ib, ia) = (before.integrity.clone(), AppState::config(cx).integrity.clone());
    if ib != ia {
        crate::integrity::settings_changed(&ib, &ia, cx);
    }
    if before.general.hotkey_backend != g.hotkey_backend {
        // Running shortcuts keep the backend they were started with.
        stop_hotkeys(cx);
    }
    if let Some(h) = &AppState::get(cx).hotkeys {
        h.set_enabled(g.hotkeys_enabled);
    }
    start_hotkeys(cx);
    restart_watchers(cx);
    // The capture backend may have changed: recreate the capturer.
    let st = AppState::get(cx);
    let (cap, backend) = (st.capturer.clone(), st.config.capture.backend);
    cx.background_spawn(async move {
        if let Ok(mut g) = cap.lock() {
            *g = None;
        }
        if let Err(e) = AppState::with_capturer(&cap, backend, |_| Ok(())) {
            log::warn!("capture backend unavailable: {e:#}");
        }
    })
    .detach();
    cx.refresh_windows();
}

/// Watch the configured folders again (after they changed).
/// [`restart_watchers`] once nothing was typed for a moment.
pub fn restart_watchers_soon(cx: &mut App) {
    static TYPED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mine = TYPED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    cx.spawn(async move |cx| {
        cx.background_executor().timer(std::time::Duration::from_secs(1)).await;
        if TYPED.load(std::sync::atomic::Ordering::Relaxed) == mine {
            cx.update(restart_watchers);
        }
    })
    .detach();
}

pub fn restart_watchers(cx: &mut App) {
    AppState::get_mut(cx)._watcher = None;
    start_watchers(cx);
}

fn start_watchers(cx: &mut App) {
    let folders = AppState::config(cx).watch_folders.clone();
    if folders.is_empty() {
        return log::debug!("no watch folders");
    }
    let commands = AppState::get(cx).commands.from("a watch folder");
    let (missing_tx, mut missing) = futures::channel::mpsc::unbounded::<std::path::PathBuf>();
    let on_missing = move |p| {
        let _ = missing_tx.unbounded_send(p);
    };
    let (new_tx, mut new_files) = futures::channel::mpsc::unbounded::<std::path::PathBuf>();
    let on_new = move |p| {
        let _ = new_tx.unbounded_send(p);
    };
    match captare_tools::watch::FolderWatcher::start(folders, on_new, on_missing) {
        Ok(w) => AppState::get_mut(cx)._watcher = Some(w),
        Err(e) => return pipeline::error(tr("Watch folders aren't working"), &e, cx),
    }
    // New files: moved to the screenshots folder first where their folder says so (with
    // the settings of that moment), then uploaded. Ends with the watcher.
    cx.spawn(async move |cx| {
        while let Some(p) = new_files.next().await {
            let (target, workflow) = cx.update(|cx| {
                let c = AppState::config(cx);
                (crate::headless::watch_move_target(c, &p), c.watch_folder_of(&p).and_then(|w| w.workflow.clone()))
            });
            let p = match target {
                Some(dir) => {
                    let from = p.clone();
                    match cx.background_spawn(async move { crate::headless::move_into(&from, &dir) }).await {
                        Ok(moved) => moved,
                        // Uploaded from where it is.
                        Err(e) => {
                            log::warn!("{e:#}");
                            cx.update(|cx| pipeline::error(tr("Cannot move the file to the screenshots folder"), &e, cx));
                            p
                        }
                    }
                }
                None => p,
            };
            commands.send(Command::UploadPaths { paths: vec![p], workflow });
        }
    })
    .detach();
    // Ends with the watcher, which holds the sender.
    cx.spawn(async move |cx| {
        while let Some(p) = missing.next().await {
            log::warn!("watch folder {} is missing; it is watched once it is there", p.display());
            cx.update(|cx| pipeline::notify_text(tr("Watch folder not found"), trf!("{path} will be watched once it is there.", path = p.display()), cx));
        }
    })
    .detach();
}

impl AppState {
    pub fn get_mut(cx: &mut App) -> &mut AppState {
        cx.global_mut::<AppState>()
    }
}

/// Who sends the commands of global shortcuts.
const SHORTCUT: &str = "a global shortcut";

/// Whether a shortcut does nothing now: a program fills the screen, and Settings says to
/// stay out of its way then. While recording they always work (one of them stops it), and so
/// does the one that turns shortcuts on and off.
fn held_back(cmd: &Command, cx: &App) -> bool {
    let c = AppState::config(cx);
    if !c.general.pause_hotkeys_in_fullscreen || ui::recording::is_busy(cx) || !ui::toast::fullscreen_in_front() {
        return false;
    }
    let Command::Run { action: HotkeyAction::RunWorkflow(name), .. } = cmd else { return false };
    !c.workflows.iter().any(|w| w.name == *name && w.action == HotkeyAction::ToggleHotkeys)
}

/// `from`: who sent it, for the log.
pub fn dispatch(cmd: Command, reply: Option<crate::command::Responder>, from: &str, cx: &mut App) {
    if from == SHORTCUT && held_back(&cmd, cx) {
        return log::info!("shortcut ignored, a program fills the screen: {cmd}");
    }
    crate::ui::window::mark_command();
    crate::stall::awake();
    // What Captare does by itself, and what a script asks again and again, only in detail.
    let quiet = matches!(cmd, Command::Toast { .. } | Command::ShowMessage { .. } | Command::TrayMenu { .. } | Command::Status | Command::WaitForOverlay);
    log::log!(if quiet { log::Level::Debug } else { log::Level::Info }, "command from {from}: {cmd}");
    let started = std::time::Instant::now();
    // Without an open window nothing said that the system switched to dark or light.
    if matches!(cmd, Command::Toast { .. } | Command::TrayMenu { .. } | Command::Run { .. } | Command::Capture { .. } | Command::Select { .. } | Command::RecordStart { .. }) {
        Theme::follow_system(cx.window_appearance(), cx);
    }
    dispatch_inner(cmd, reply, cx);
    let took = started.elapsed();
    if took > std::time::Duration::from_millis(1000) {
        log::warn!(target: "captare::timing", "a command kept the windows from reacting for {} ms", took.as_millis());
    } else {
        log::debug!(target: "captare::timing", "command handled on the UI thread in {:.1} ms", took.as_secs_f64() * 1000.0);
    }
}

/// Do `work` in the background and say so when it fails, so a click never does nothing.
pub fn report_failure(title: &'static str, work: impl FnOnce() -> anyhow::Result<()> + Send + 'static, cx: &mut App) {
    cx.spawn(async move |cx| {
        if let Err(e) = cx.background_spawn(async move { work() }).await {
            cx.update(|cx| pipeline::error(title, &e, cx));
        }
    })
    .detach();
}

/// Handle a command. `reply` (from a waiting CLI) is answered by the scripted commands;
/// for the others, dropping it answers "ok" once the command has been dispatched.
fn dispatch_inner(cmd: Command, reply: Option<crate::command::Responder>, cx: &mut App) {
    use crate::command::Reply;
    match cmd {
        // Asked for by a script: run a workflow, reporting a capture's result.
        Command::Run { action: HotkeyAction::RunWorkflow(name), .. } if reply.is_some() => run_workflow_reply(name, reply, cx),
        Command::Run { action, workflow } => run_action(action, workflow, cx),
        Command::UploadPaths { paths, workflow } => pipeline::upload_files(paths, workflow, cx),
        Command::FromBrowser { ask } => pipeline::from_browser(ask, cx),
        Command::OpenWith { action, paths } => {
            for p in &paths {
                if let Err(e) = crate::opened_copies::note(p) {
                    return pipeline::error(tr("Cannot open the file or folder"), &e, cx);
                }
            }
            open_with(action, paths, cx)
        }
        Command::EditImage { path } => match crate::opened_copies::note(&path) {
            Ok(()) => ui::editor::open_file(path, cx),
            Err(e) => pipeline::error(tr("Cannot open the file or folder"), &e, cx),
        },
        Command::ImportUploaders { paths } => ui::main_window::import_uploaders(paths, cx),
        // Decoded off the UI thread: a large picture must not freeze every window meanwhile.
        Command::PinImage { path } => {
            cx.spawn(async move |cx| {
                let p = path.clone();
                let r = cx.background_spawn(async move { captare_image::encode::open(&p) }).await;
                cx.update(|cx| match r {
                    Ok(img) => ui::pin::open(img, Some(path), cx),
                    Err(e) => pipeline::error(tr("Cannot open image"), &e, cx),
                })
            })
            .detach();
        }
        Command::OpenUrl { url } => {
            report_failure(tr("Cannot open the link"), move || captare_capture::portal::open_uri(&url), cx);
        }
        Command::OpenPath { path } => {
            report_failure(tr("Cannot open the file or folder"), move || crate::opened_copies::note(&path).and_then(|()| captare_capture::portal::open_path(&path)).map_err(|e| e.context(path.display().to_string())), cx);
        }
        Command::RevealPath { path } => {
            report_failure(tr("Cannot open the file or folder"), move || crate::opened_copies::note(&path).and_then(|()| captare_capture::portal::open_directory(&path)).map_err(|e| e.context(path.display().to_string())), cx);
        }
        Command::RetrySave { id, save_as } => pipeline::retry_save(id, save_as, cx),
        Command::RetryUpload { id } => crate::unsent::try_again(id, cx),
        Command::DiscardUpload { id } => crate::unsent::discard(&id, cx),
        Command::AcceptFile { path } => crate::integrity::accept(path, cx),
        Command::CopyText { text } => {
            report_failure(tr("Cannot copy to the clipboard"), move || captare_capture::clipboard::set_text(text), cx);
        }
        Command::ShowMain { page } => ui::main_window::show(page, cx),
        Command::ShowTaskSettings { page } => ui::task_settings::open(page, cx),
        Command::ShowStats => ui::history_window::open_stats(cx),
        Command::ShowArchive => ui::archive_window::open(cx),
        Command::ShowDebugLog => ui::debug::open_log(cx),
        Command::ShowDisplayDiagnostics => ui::debug::open_displays(cx),
        Command::ReloadConfig => {
            // A file that can't be read changes nothing: the settings in use stay.
            match Config::load_strict() {
                Ok(c) => {
                    for change in c.changes_from(AppState::config(cx)) {
                        log::info!("setting changed in the file: {change}");
                    }
                    let before = std::mem::replace(&mut AppState::get_mut(cx).config, c);
                    let integrity = AppState::config(cx).integrity.clone();
                    crate::integrity::settings_changed(&before.integrity, &integrity, cx);
                    apply_config(&before, cx);
                }
                Err(e) => pipeline::error(tr("The settings file can't be read; the current settings stay in use"), &e.into(), cx),
            }
        }
        Command::TrayMiddleClick => {
            let a = AppState::config(cx).general.tray_middle_click_action.clone();
            run_action(a, None, cx);
        }
        Command::TrayClick => {
            ui::tray_menu::close(cx);
            tray_click(cx)
        }
        Command::TrayMenu { x, y } => ui::tray_menu::open(x, y, cx),
        Command::Welcome => ui::welcome::open(cx),
        Command::ShowMessage { heading, message } => ui::dialogs::show_message(&heading, &message, cx),
        Command::Toast { spec } => ui::toast::show(*spec, cx),
        Command::SetTrayStyle { style } => {
            AppState::update_config(cx, |c| c.general.tray_icon_style = style);
            if let Some(t) = &cx.global::<TrayGlobal>().0 {
                t.set_mono((style == captare_core::config::TrayIconStyle::Monochrome).then(crate::tray::mono_color));
            }
            cx.refresh_windows();
        }
        Command::SetAfterCapture { tasks } => {
            AppState::update_config(cx, |c| c.task.after_capture = tasks);
            cx.refresh_windows();
        }
        Command::Set { setting } => {
            AppState::update_config(cx, |c| setting.apply(c));
            cx.refresh_windows();
        }
        Command::Entry { id, key } => {
            let entry = AppState::get(cx).history.lock().ok().and_then(|h| h.get(id).ok().flatten());
            if !entry.is_some_and(|e| ui::entry_menu::run(key, &[e], cx)) {
                pipeline::notify_text(tr("Not available any more"), tr("The file or link of this item is gone."), cx);
            }
        }
        Command::CaptureWindow { id } => capture_window(id, cx),
        Command::RestartAsAdmin => restart_as_admin(cx),
        Command::ShowSetting { search } => ui::main_window::show_setting(search, cx),
        Command::Quit => ask_then_quit(cx),
        Command::ReloadSecrets => match Secrets::load_strict() {
            Ok(s) => {
                log::info!("saved passwords and keys read again");
                AppState::get_mut(cx).secrets = s
            }
            Err(e) => pipeline::error(tr("Saved passwords and keys can't be read; the current ones stay in use"), &e.into(), cx),
        },
        Command::Status => {
            let st = AppState::get(cx);
            // Busy while a capture runs; the name is only needed for display.
            let backend = match st.capturer.try_lock() {
                Ok(c) => c.as_ref().map(|c| c.backend_name().to_string()),
                Err(_) => Some("busy".into()),
            };
            let status = crate::command::InstanceStatus {
                pid: std::process::id(),
                version: env!("CARGO_PKG_VERSION").to_string(),
                capture_backend: backend,
                capture_backend_setting: format!("{:?}", st.config.capture.backend).to_lowercase(),
                recording: ui::recording::is_recording(cx),
                overlay_open: st.overlay_open,
                hotkeys: st.hotkeys.as_ref().map(|h| h.backend_name().to_string()),
                desktop: captare_capture::diagnostics().into_iter().map(|(k, v)| (k.to_string(), v)).collect(),
            };
            crate::command::reply(reply, Reply::data(status));
        }
        Command::Capture { kind, workflow, delay, cursor } => pipeline::capture_with(kind, workflow, pipeline::CaptureOverrides { delay, cursor }, reply, cx),
        Command::Select { kind, delay, cursor } => match reply {
            Some(r) => pipeline::select(kind, pipeline::CaptureOverrides { delay, cursor }, r, cx),
            None => log::warn!("selection requested without a reply channel"),
        },
        Command::RecordStart { gif, target, workflow } => {
            use crate::command::RecordTarget as R;
            use ui::recording::Target as T;
            let t = match target {
                R::Region => T::Region,
                R::Fullscreen => T::Fullscreen,
                R::ActiveWindow => T::ActiveWindow,
                R::CustomRegion => T::CustomRegion,
                R::LastRegion => T::LastRegion,
                R::Audio => T::Audio,
            };
            ui::recording::start_with(gif, t, workflow, reply, false, cx);
        }
        Command::RecordStop { abort } => ui::recording::stop_with(abort, reply, cx),
        Command::RecordPause { pause } => ui::recording::pause_with(pause, reply, cx),
        Command::PickColor => ui::tools::pick_color_reply(reply, cx),
        Command::WaitForOverlay => pipeline::reply_when_overlay_gone(reply, cx),
    }
}

/// `captare workflow run NAME`: a capture workflow reports its result; any other
/// workflow answers once started.
fn run_workflow_reply(name: String, reply: Option<crate::command::Responder>, cx: &mut App) {
    let wf = AppState::config(cx).workflows.iter().find(|w| w.name == name).cloned();
    match wf {
        Some(w) if !w.enabled => {
            log::warn!("workflow {name} not run: it is turned off");
            crate::command::reply(reply, crate::command::Reply::error(format!("workflow \"{name}\" is disabled")))
        }
        Some(w) => match w.action {
            HotkeyAction::Capture(kind) => pipeline::capture_with(kind, Some(w.name), pipeline::CaptureOverrides::default(), reply, cx),
            HotkeyAction::RunWorkflow(_) => {
                log::warn!("workflow {name} not run: it runs another workflow");
                crate::command::reply(reply, crate::command::Reply::error(format!("workflow \"{name}\" runs another workflow, which isn't allowed")))
            }
            action => run_action(action, Some(w.name), cx),
        },
        None => {
            log::warn!("no workflow named {name}");
            crate::command::reply(reply, crate::command::Reply::error(format!("no workflow named \"{name}\" (see `captare workflow list`)")))
        }
    }
}

/// Bring a window to the front and capture it, as ShareX's window list does.
fn capture_window(id: String, cx: &mut App) {
    #[cfg(windows)]
    cx.spawn(async move |cx| {
        if !captare_capture::activate_window(&id) {
            let e = anyhow::anyhow!("{}", tr("The window is not open any more."));
            return cx.update(|cx| pipeline::error(tr("Capture failed"), &e, cx));
        }
        // It has to be in front and drawn first.
        cx.background_executor().timer(std::time::Duration::from_millis(250)).await;
        cx.update(|cx| pipeline::capture(CaptureKind::ActiveWindow, None, cx));
    })
    .detach();
    #[cfg(not(windows))]
    {
        let _ = id;
        pipeline::capture(CaptureKind::WindowPick, None, cx);
    }
}

/// Start Captare again as administrator and quit this one, which windows of programs that
/// run as administrator need (their hotkeys and captures don't reach an ordinary one).
fn restart_as_admin(cx: &mut App) {
    #[cfg(windows)]
    {
        fn start_elevated(cx: &mut App) {
            cx.spawn(async move |cx| {
                let started = cx
                    .background_spawn(async move {
                        let exe = captare_core::programs::current_exe()?;
                        captare_capture::run_elevated(&exe)
                    })
                    .await;
                cx.update(|cx| match started {
                    // One begun while Windows asked is still saved.
                    Ok(true) if ui::recording::is_recording(cx) => quit_app(cx),
                    Ok(true) => shut_down(cx),
                    Ok(false) => {
                        log::info!("not restarted as administrator: the user said no");
                        stay_running(cx);
                    }
                    Err(e) => {
                        stay_running(cx);
                        pipeline::error(tr("Captare could not restart"), &e, cx);
                    }
                });
            })
            .detach();
        }
        // A recording is saved first, as in `restart_now`.
        ask_then(
            |cx| {
                crate::ipc::hold_commands(true);
                ui::recording::finish_then(start_elevated, cx);
            },
            cx,
        );
    }
    #[cfg(not(windows))]
    let _ = cx;
}

/// Start Captare again in place of this one (for settings that apply when it starts),
/// asking first when an editor has changes that would be lost.
pub(crate) fn ask_then_restart(cx: &mut App) {
    ask_then(restart_now, cx);
}

fn restart_now(cx: &mut App) {
    // The AppImage itself: its mount goes away when this process ends.
    let exe = match captare_core::programs::appimage().map(Ok).unwrap_or_else(captare_core::programs::current_exe) {
        Ok(exe) => exe,
        Err(e) => return pipeline::error(tr("Captare could not restart"), &anyhow::Error::from(e), cx),
    };
    // A recording is saved first, which can take minutes: a new process started before that
    // gives up waiting for this one (`ipc::START_TIMEOUT`), and then none runs. From now on
    // new `captare` processes wait for this one to exit instead of handing over a command
    // that the end of this one would cut off.
    crate::ipc::hold_commands(true);
    ui::recording::finish_then(move |cx| start_again(&exe, cx), cx);
}

fn start_again(exe: &std::path::Path, cx: &mut App) {
    log::info!("restarting");
    let mut c = std::process::Command::new(exe);
    // The AppImage runtime sets these for this image; the new one sets its own.
    for v in ["APPIMAGE", "APPDIR", "ARGV0", "OWD"] {
        c.env_remove(v);
    }
    match c.spawn() {
        // Without waiting again for a recording that couldn't be finished in time: the new
        // process gives up long before that.
        Ok(_) => shut_down(cx),
        Err(e) => {
            stay_running(cx);
            pipeline::error(tr("Captare could not restart"), &anyhow::Error::from(e), cx);
        }
    }
}

/// A restart failed: take back what it, or a quit it took the place of, had set.
fn stay_running(cx: &mut App) {
    crate::ipc::hold_commands(false);
    crate::ipc::keep_running();
    if crate::integrity::STOP.swap(false, std::sync::atomic::Ordering::Relaxed) {
        crate::integrity::start(cx);
    }
}

/// Quit, asking first when an editor has changes that would be lost.
pub(crate) fn ask_then_quit(cx: &mut App) {
    ask_then(quit_app, cx);
}

/// Do `quit` (which closes every window), asking first when edits would be lost.
fn ask_then(quit: fn(&mut App), cx: &mut App) {
    let Some(editor) = ui::csd::unsaved(cx) else { return quit(cx) };
    // `captare quit` made the instance turn commands away: not while the question is open.
    crate::ipc::keep_running();
    let heading = tr("Discard your changes?");
    if ui::confirm::raise(heading, cx) {
        return;
    }
    log::info!("quitting waits for an answer: there are unsaved edits");
    let _ = editor.update(cx, |_, window, _| ui::window::raise(window));
    let spec = ui::confirm::Confirm {
        title: tr("Quit Captare").into(),
        heading: heading.into(),
        warning: Vec::new(),
        message: tr("Quitting closes every editor, and there are edits that have not been saved, copied or uploaded.").into(),
        details: Vec::new(),
        changes: Vec::new(),
        confirm: tr("Discard").into(),
        cancel: tr("Cancel").into(),
        danger: true,
        checkbox: None,
        type_to_confirm: None,
    };
    cx.spawn(async move |cx| {
        if ui::confirm::ask(spec, cx).await.confirmed {
            cx.update(quit);
        } else {
            log::info!("not quitting: the edits are kept");
        }
    })
    .detach();
}

/// Quit: stop accepting commands first (a `captare` started meanwhile starts its own
/// instance instead of handing its command to this one), then exit. A running recording
/// is stopped and saved before that.
pub(crate) fn quit_app(cx: &mut App) {
    log::info!("quitting");
    crate::integrity::STOP.store(true, std::sync::atomic::Ordering::Relaxed);
    // Now, in case saving a recording takes long, and again for edits made meanwhile.
    ui::main_window::flush_edits(cx);
    ui::recording::finish_then(shut_down, cx);
}

/// The end of [`quit_app`] and of a restart: nothing is waited for any more.
fn shut_down(cx: &mut App) {
    crate::ipc::begin_shutdown();
    ui::main_window::flush_edits(cx);
    // Of uploads that are cut off now: the tokens before these may be spent.
    ui::tools_remote::save_secrets(captare_upload::browse::take_updated_secrets(), cx);
    crate::crash::end();
    #[cfg(target_os = "linux")]
    ui::placement_kwin::unload();
    ui::placement::save();
    cx.quit();
}

/// Count tray clicks that arrive close together and act once they stop:
/// 1 = tray click action, 2 = double-click action, 3+ = triple-click action.
fn tray_click(cx: &mut App) {
    use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
    static COUNT: AtomicU32 = AtomicU32::new(0);
    static GENERATION: AtomicU64 = AtomicU64::new(0);
    COUNT.fetch_add(1, Ordering::SeqCst);
    let generation = GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    let recording = ui::recording::is_recording(cx);
    cx.spawn(async move |cx| {
        cx.background_executor().timer(std::time::Duration::from_millis(350)).await;
        // A later click restarted the timer; let that one decide.
        if GENERATION.load(Ordering::SeqCst) != generation {
            return;
        }
        let clicks = COUNT.swap(0, Ordering::SeqCst);
        log::debug!("tray icon: {clicks} click(s)");
        cx.update(|cx| {
            let action = click_action(recording, clicks, &AppState::config(cx).general);
            run_action(action, None, cx);
        });
    })
    .detach();
}

/// What clicking the tray icon does: while recording it stops that, as the icon shows.
fn click_action(recording: bool, clicks: u32, g: &captare_core::config::General) -> HotkeyAction {
    match clicks {
        _ if recording => HotkeyAction::StopRecording,
        0 | 1 => g.tray_click_action.clone(),
        2 => g.tray_double_click_action.clone(),
        _ => g.tray_triple_click_action.clone(),
    }
}

/// Turn starting with the desktop on or off.
pub fn toggle_autostart(cx: &mut App) {
    let on = !ui::autostart::is_enabled().unwrap_or(AppState::config(cx).general.autostart);
    // Off the UI thread: in a Flatpak this asks the desktop, which may show a dialog.
    cx.spawn(async move |cx| {
        let r = cx.background_spawn(async move { ui::autostart::set(on) }).await;
        cx.update(|cx| {
            match r {
                Ok(()) => AppState::update_config(cx, |c| c.general.autostart = on),
                Err(e) => pipeline::error(tr("Autostart"), &e, cx),
            }
            cx.refresh_windows();
        });
    })
    .detach();
}

pub fn set_tray_recording(recording: bool, cx: &App) {
    if let Some(t) = &cx.global::<TrayGlobal>().0 {
        t.set_recording(recording);
    }
    sync_tray(cx);
}

/// What `captare TOOL FILE…` opens a file with.
enum Opener {
    More(ui::tools_more::MoreTool),
    Extra(ui::tools_extra::ExtraTool),
    Tool(ui::tools::Tool),
    Editor,
    Effects,
    Pin,
}

fn opener(action: &HotkeyAction) -> Option<Opener> {
    use HotkeyAction as A;
    use ui::{tools::Tool, tools_extra::ExtraTool as E, tools_more::MoreTool as M};
    Some(match action {
        A::PhotoEditor => Opener::More(M::PhotoEditor),
        A::PixelEditor => Opener::More(M::PixelEditor),
        A::BackgroundRemover => Opener::More(M::BackgroundRemover),
        A::AnimatedGifTrimmer => Opener::More(M::AnimatedGifTrimmer),
        A::VideoPlayer => Opener::More(M::VideoPlayer),
        A::AnalyzeImage => Opener::More(M::AnalyzeImage),
        A::ImageResizer => Opener::Extra(E::ImageResizer),
        A::ImageConverter => Opener::Extra(E::ImageConverter),
        A::ImageWatermark => Opener::Extra(E::ImageWatermark),
        A::ImageBeautifier => Opener::Extra(E::ImageBeautifier),
        A::ImageComparer => Opener::Extra(E::ImageComparer),
        A::IconConverter => Opener::Extra(E::IconConverter),
        A::ImageMetadata => Opener::Extra(E::ImageMetadata),
        A::StripMetadata => Opener::Extra(E::StripMetadata),
        A::AnimatedGifMaker => Opener::Extra(E::AnimatedGifMaker),
        A::VideoTrimmer => Opener::Extra(E::VideoTrimmer),
        A::ImageCombiner => Opener::Tool(Tool::Combiner),
        A::ImageSplitter => Opener::Tool(Tool::Splitter),
        A::ImageThumbnailer => Opener::Tool(Tool::Thumbnailer),
        A::VideoConverter => Opener::Tool(Tool::VideoConverter),
        A::VideoThumbnailer => Opener::Tool(Tool::VideoThumbnailer),
        A::HashChecker => Opener::Tool(Tool::HashChecker),
        A::DirectoryIndexer => Opener::Tool(Tool::DirectoryIndexer),
        A::ImageEditor => Opener::Editor,
        A::ImageEffects => Opener::Effects,
        A::PinToScreenFromFile | A::ImageViewer => Opener::Pin,
        _ => return None,
    })
}

/// Whether `captare ACTION FILE…` opens the files in the tool.
pub fn opens_files(action: &HotkeyAction) -> bool {
    opener(action).is_some()
}

fn open_with(action: HotkeyAction, paths: Vec<std::path::PathBuf>, cx: &mut App) {
    let Some(first) = paths.first().cloned() else { return run_action(action, None, cx) };
    match opener(&action) {
        Some(Opener::More(tool)) => ui::tools_more::open_file(tool, Some(first), cx),
        Some(Opener::Extra(tool)) => ui::tools_extra::open_files(tool, paths, cx),
        Some(Opener::Tool(tool)) => ui::tools::open_files(tool, paths, cx),
        Some(Opener::Editor) => ui::editor::open_file(first, cx),
        Some(Opener::Effects) => ui::effects::open(first, cx),
        Some(Opener::Pin) => AppState::get(cx).commands.send(Command::PinImage { path: first }),
        None => run_action(action, None, cx),
    }
}

pub fn run_action(action: HotkeyAction, workflow: Option<String>, cx: &mut App) {
    use HotkeyAction as A;
    if !matches!(action, A::RunWorkflow(_)) {
        log::info!("action {}{}", action.id(), crate::trail::workflow(workflow.as_deref()));
    }
    if action.uploads() && pipeline::uploads_off(cx) {
        return;
    }
    match action {
        A::Capture(kind) => pipeline::capture(kind, workflow, cx),
        A::AutoCapture => ui::tools::set_auto_capture(None, workflow, cx),
        A::StartAutoCapture => ui::tools::set_auto_capture(Some(true), workflow, cx),
        A::StopAutoCapture => ui::tools::set_auto_capture(Some(false), None, cx),
        A::ScrollingCapture => ui::tools::scrolling_capture(workflow, cx),
        // Debug builds only: a picture file instead of a region, for visual checks.
        #[cfg(debug_assertions)]
        A::Ocr if !crate::debug_hooks::files().is_empty() => {
            if let Some(p) = crate::debug_hooks::files().into_iter().next() {
                ui::entry_menu::recognize_file(p, cx);
            }
        }
        A::Ocr => ui::tools::region_then(ui::tools::RegionUse::Ocr, workflow, cx),
        A::ScreenRecord => ui::recording::start(false, ui::recording::Target::Region, workflow, cx),
        A::ScreenRecordGif => ui::recording::start(true, ui::recording::Target::Region, workflow, cx),
        A::ScreenRecordActiveWindow => ui::recording::start(false, ui::recording::Target::ActiveWindow, workflow, cx),
        A::ScreenRecordFullscreen => ui::recording::start(false, ui::recording::Target::Fullscreen, workflow, cx),
        A::ScreenRecordCustomRegion => ui::recording::start(false, ui::recording::Target::CustomRegion, workflow, cx),
        A::ScreenRecordGifCustomRegion => ui::recording::start(true, ui::recording::Target::CustomRegion, workflow, cx),
        A::ScreenRecordGifActiveWindow => ui::recording::start(true, ui::recording::Target::ActiveWindow, workflow, cx),
        A::StartScreenRecordLastRegion => ui::recording::start(false, ui::recording::Target::LastRegion, workflow, cx),
        A::StopRecording => ui::recording::stop(false, cx),
        A::AbortRecording => ui::recording::discard(ui::recording::Ask::Discard, cx),
        A::RestartRecording => ui::recording::discard(ui::recording::Ask::Restart, cx),
        A::RecordAudio => ui::recording::start(false, ui::recording::Target::Audio, workflow, cx),
        A::PauseRecording => ui::recording::pause_with(None, None, cx),
        A::ScreenRecordGifLastRegion => ui::recording::start(true, ui::recording::Target::LastRegion, workflow, cx),
        A::UploadFile | A::UploadFolder => {
            let folder = action == A::UploadFolder;
            cx.spawn(async move |cx| {
                let picked = cx
                    .background_spawn(async move { crate::ui::dialogs::open_file_dialog(if folder { tr("Upload Folder") } else { tr("Upload Files") }, !folder, folder, &[]) })
                    .await;
                match picked {
                    Ok(paths) if !paths.is_empty() => cx.update(|cx| {
                        pipeline::upload_files(paths, workflow, cx)
                    }),
                    Ok(_) => log::info!("nothing uploaded: no file was chosen"),
                    Err(e) => cx.update(|cx| pipeline::error(tr("File dialog failed"), &e, cx)),
                }
            })
            .detach();
        }
        A::UploadClipboard => pipeline::upload_clipboard(workflow, cx),
        A::UploadClipboardWithViewer => ui::tools::open_for(ui::tools::Tool::ClipboardViewer, workflow, cx),
        A::StopUploads => {
            pipeline::cancel_uploads();
            pipeline::notify_text(tr("Uploads stopped"), "", cx);
        }
        A::UploadText => ui::tools::open_for(ui::tools::Tool::UploadText, workflow, cx),
        A::UploadUrl => ui::tools::open_for(ui::tools::Tool::UploadUrl, workflow, cx),
        A::DragDropUpload => ui::tools::open_for(ui::tools::Tool::DropZone, workflow, cx),
        A::ShortenUrl => ui::tools::open_for(ui::tools::Tool::ShortenUrl, workflow, cx),
        A::ColorPicker => ui::tools::open(ui::tools::Tool::ColorPicker, cx),
        A::ScreenColorPicker => ui::tools::screen_color_picker(cx),
        A::Ruler => ui::tools::region_then(ui::tools::RegionUse::Ruler, workflow, cx),
        A::PinToScreen => ui::tools::region_then(ui::tools::RegionUse::Pin, workflow, cx),
        A::PinToScreenFromClipboard => ui::tools::pin_clipboard(cx),
        A::PinToScreenFromFile => ui::tools::pick_image_then(ui::tools::ImageUse::View, cx),
        A::PinToScreenCloseAll => ui::pin::close_all(cx),
        A::ClassicRuler => ui::tools_extra::open(ui::tools_extra::ExtraTool::ClassicRuler, cx),
        A::ImageEditor => ui::tools::pick_image_then(ui::tools::ImageUse::Edit, cx),
        A::ImageEffects => ui::tools::pick_image_then(ui::tools::ImageUse::Effects, cx),
        A::ImageViewer => ui::tools::pick_image_then(ui::tools::ImageUse::View, cx),
        A::ImageCombiner => ui::tools::open(ui::tools::Tool::Combiner, cx),
        A::ImageSplitter => ui::tools::open(ui::tools::Tool::Splitter, cx),
        A::ImageThumbnailer => ui::tools::open(ui::tools::Tool::Thumbnailer, cx),
        A::ImageResizer => ui::tools_extra::open(ui::tools_extra::ExtraTool::ImageResizer, cx),
        A::ImageConverter => ui::tools_extra::open(ui::tools_extra::ExtraTool::ImageConverter, cx),
        A::ImageWatermark => ui::tools_extra::open(ui::tools_extra::ExtraTool::ImageWatermark, cx),
        A::ImageBeautifier => ui::tools_extra::open(ui::tools_extra::ExtraTool::ImageBeautifier, cx),
        A::ImageComparer => ui::tools_extra::open(ui::tools_extra::ExtraTool::ImageComparer, cx),
        A::IconConverter => ui::tools_extra::open(ui::tools_extra::ExtraTool::IconConverter, cx),
        A::ImageMetadata => ui::tools_extra::open(ui::tools_extra::ExtraTool::ImageMetadata, cx),
        A::StripMetadata => ui::tools_extra::open(ui::tools_extra::ExtraTool::StripMetadata, cx),
        A::AnimatedGifMaker => ui::tools_extra::open(ui::tools_extra::ExtraTool::AnimatedGifMaker, cx),
        A::VideoConverter => ui::tools::open(ui::tools::Tool::VideoConverter, cx),
        A::VideoThumbnailer => ui::tools::open(ui::tools::Tool::VideoThumbnailer, cx),
        A::QrCode => ui::tools::open(ui::tools::Tool::QrCode, cx),
        A::QrCodeScanScreen => ui::tools::scan_screen_qr(cx),
        A::QrCodeScanRegion => ui::tools::region_then(ui::tools::RegionUse::Qr, workflow, cx),
        A::HashChecker => ui::tools::open(ui::tools::Tool::HashChecker, cx),
        A::DirectoryIndexer => ui::tools::open(ui::tools::Tool::DirectoryIndexer, cx),
        A::MonitorTest => ui::tools::monitor_test(cx),
        A::NetworkMonitor => ui::tools_more::open(ui::tools_more::MoreTool::NetworkMonitor, cx),
        A::ToggleTheme => {
            use captare_core::config::Theme as T;
            let to = if Theme::get(cx).dark { T::Light } else { T::Dark };
            AppState::update_config(cx, |c| c.general.theme = to);
            crate::theme::apply(cx);
        }
        A::ActiveWindowBorderless => ui::tools_more::toggle_active_window("border", cx),
        A::ActiveWindowOnTop => ui::tools_more::toggle_active_window("above", cx),
        A::ToggleTrayMenu => {
            let st = AppState::get(cx);
            let (cap, commands) = (st.capturer.clone(), st.commands.clone());
            // Where the system doesn't tell the pointer's place: the middle of the first screen.
            let middle = cx.primary_display().map(|d| d.bounds().center()).map_or((0, 0), |p| (f32::from(p.x) as i32, f32::from(p.y) as i32));
            cx.background_spawn(async move {
                let at = cap.lock().ok().and_then(|c| c.as_ref()?.cursor_position_physical());
                #[cfg(windows)]
                let at = at.map(|(x, y)| crate::tray::to_logical(f64::from(x), f64::from(y)));
                let (x, y) = at.unwrap_or(middle);
                commands.send(Command::TrayMenu { x, y });
            })
            .detach();
        }
        A::ClipboardViewer => ui::tools::open(ui::tools::Tool::ClipboardViewer, cx),
        A::VideoTrimmer => ui::tools_extra::open(ui::tools_extra::ExtraTool::VideoTrimmer, cx),
        A::MouseHighlighter => ui::tools_more::open(ui::tools_more::MoreTool::MouseHighlighter, cx),
        A::BackgroundRemover => ui::tools_more::open(ui::tools_more::MoreTool::BackgroundRemover, cx),
        A::PhotoEditor => ui::tools_more::open(ui::tools_more::MoreTool::PhotoEditor, cx),
        A::PixelEditor => ui::tools_more::open(ui::tools_more::MoreTool::PixelEditor, cx),
        A::AnimatedGifTrimmer => ui::tools_more::open(ui::tools_more::MoreTool::AnimatedGifTrimmer, cx),
        A::VideoPlayer => ui::tools_more::open(ui::tools_more::MoreTool::VideoPlayer, cx),
        A::AnalyzeImage => ui::tools_more::open(ui::tools_more::MoreTool::AnalyzeImage, cx),
        A::RemoteStorageBrowser => ui::tools_more::open(ui::tools_more::MoreTool::RemoteStorageBrowser, cx),
        A::BorderlessWindow => ui::tools_more::open(ui::tools_more::MoreTool::BorderlessWindow, cx),
        A::InspectWindow => ui::tools_more::open(ui::tools_more::MoreTool::InspectWindow, cx),
        A::OpenMainWindow => ui::main_window::show(None, cx),
        A::OpenHistory | A::OpenImageHistory => ui::history_window::open(cx),
        A::OpenSettings => ui::main_window::show(Some(Page::Settings), cx),
        A::ActionsToolbar => ui::actions_toolbar::toggle(cx),
        A::OpenScreenshotsFolder => {
            // Created when missing (a fresh install has no screenshots yet); failures are
            // reported instead of doing nothing.
            let dir = AppState::config(cx).output.screenshots_dir.clone();
            cx.spawn(async move |cx| {
                let d = dir.clone();
                let r = cx.background_spawn(async move { captare_core::fsutil::ensure_dir(&d, 0o755).map_err(anyhow::Error::from).and_then(|()| captare_capture::portal::open_path(&d)) }).await;
                if let Err(e) = r {
                    cx.update(|cx| {
                        pipeline::error(tr("Cannot open the screenshots folder"), &e, cx);
                        ui::main_window::show_notice(trf!("Cannot open the screenshots folder {path}: {error}", path = dir.display(), error = format!("{e:#}")), cx);
                    });
                }
            })
            .detach();
        }
        A::ToggleHotkeys => {
            let on = !AppState::config(cx).general.hotkeys_enabled;
            set_hotkeys_enabled(on, cx);
            cx.refresh_windows();
            pipeline::notify_text(if on { tr("Hotkeys enabled") } else { tr("Hotkeys disabled") }, "", cx);
        }
        A::RunWorkflow(name) => {
            let wf = AppState::config(cx).workflows.iter().find(|w| w.name == name).cloned();
            match wf {
                Some(w) if !w.enabled => {
                    log::info!("workflow {name} is turned off");
                    crate::pipeline::notify_text(trf!("Workflow \"{name}\" is turned off", name), tr("Turn it back on in Workflows."), cx);
                }
                Some(w) if !matches!(w.action, A::RunWorkflow(_)) => run_action(w.action, Some(w.name), cx),
                Some(_) => {
                    log::error!("workflow {name} can't run: it runs another workflow");
                    crate::pipeline::notify_text(trf!("Workflow \"{name}\" can't run", name), tr("It runs another workflow, which isn't allowed."), cx)
                }
                None => {
                    // Bindings registered before a rename: treat the id as an action id.
                    if let Some(a) = HotkeyAction::from_id(&name).filter(|a| !matches!(a, A::RunWorkflow(_))) {
                        log::debug!("no workflow {name}; it is the name of an action");
                        run_action(a, None, cx);
                    } else {
                        log::error!("no workflow named {name}");
                        crate::pipeline::notify_text(trf!("No workflow named \"{name}\"", name), tr("Check the name in Workflows."), cx);
                    }
                }
            }
        }
        A::Exit => ask_then_quit(cx),
    }
    let _ = CaptureKind::Region;
}

/// Captare's icon as a file at `path`, written again when it isn't the current drawing (the
/// one an earlier version left there stayed for good).
#[cfg(any(windows, test))]
fn saved_icon(path: &std::path::Path) -> Option<std::path::PathBuf> {
    let png = captare_image::encode::encode_png(&crate::icon::draw(256, false)).ok()?;
    if std::fs::read(path).is_ok_and(|old| old == png) {
        return Some(path.to_path_buf());
    }
    std::fs::create_dir_all(path.parent()?).ok()?;
    captare_core::fsutil::atomic_write(path, &png, 0o644).ok()?;
    Some(path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::{Turns, click_action, hotkey_bindings, saved_icon};
    use captare_core::task::Workflow;
    use captare_core::{CaptureKind, HotkeyAction};

    #[test]
    fn an_icon_file_of_an_earlier_version_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data/icon.png");
        assert_eq!(saved_icon(&path).as_deref(), Some(path.as_path()));
        let current = std::fs::read(&path).unwrap();
        std::fs::write(&path, b"an older drawing").unwrap();
        saved_icon(&path).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), current);
    }

    #[test]
    fn shortcut_registrations_take_turns_and_only_the_newest_counts() {
        use smol::future::{block_on, poll_once};
        let turns = Turns::new();
        block_on(async {
            let first = turns.ask();
            let registering = turns.wait(first).await.expect("nothing before it");
            // The keys are changed twice while the desktop is still answering.
            let (second, third) = (turns.ask(), turns.ask());
            let mut waiting = Box::pin(turns.wait(second));
            let mut last = Box::pin(turns.wait(third));
            assert!(poll_once(&mut waiting).await.is_none() && poll_once(&mut last).await.is_none(), "one at a time");
            assert!(!turns.is_newest(first), "dropped when it ends");
            drop(registering);
            assert!(waiting.await.is_none(), "never begins");
            assert!(last.await.is_some() && turns.is_newest(third));
        });
    }

    #[test]
    fn clicking_the_tray_icon_stops_a_recording() {
        let g = captare_core::config::General::default();
        for clicks in 1..=3 {
            assert_eq!(click_action(true, clicks, &g), HotkeyAction::StopRecording);
        }
        assert_eq!(click_action(false, 1, &g), g.tray_click_action);
        assert_eq!(click_action(false, 2, &g), g.tray_double_click_action);
    }

    #[test]
    fn bindings_skip_disabled_and_duplicate_workflows() {
        let mut off = Workflow::new(HotkeyAction::Ocr, Some("Meta+T"));
        off.enabled = false;
        let mut dup = Workflow::new(HotkeyAction::Capture(CaptureKind::Region), Some("Ctrl+1"));
        dup.name = "Region".into();
        let mut first = Workflow::new(HotkeyAction::Capture(CaptureKind::Fullscreen), Some(" Print "));
        first.name = "Region".into();
        let mut blank = Workflow::new(HotkeyAction::ScreenColorPicker, Some("Ctrl+2"));
        blank.name = " ".into();
        let unbound = Workflow::new(HotkeyAction::ScreenRecord, None);
        let unbound_name = unbound.name.clone();
        // A later workflow named like a turned-off one: its key would run the first one.
        let mut shadowed = Workflow::new(HotkeyAction::ScreenRecordGif, Some("Ctrl+3"));
        shadowed.name = off.name.clone();
        let b = hotkey_bindings(&[off, first, dup, blank, unbound, shadowed]);
        assert_eq!(b.len(), 2, "{b:?}");
        assert_eq!((b[0].id.as_str(), b[0].accelerator.as_str()), ("Region", "Print"));
        // Listed without a key (KDE shows it in System Settings; other backends skip it).
        assert_eq!((b[1].id.as_str(), b[1].accelerator.as_str()), (unbound_name.as_str(), ""));
    }
}
