//! Application settings page.

use super::setting_rows::{self, Query, Rows, block, card, row, segmented};
use captare_core::config::{HomeClick, HomeNames};
use crate::ui::main_window::*;
use crate::ui::motion::fold;
use captare_core::config::RenderMode;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// When a slow lookup was made, and its answer.
type LookupCache<T> = Mutex<Option<(Instant, T)>>;

/// A slow lookup (a `PATH` walk, a folder scan) reused for a few seconds instead of being
/// repeated on every frame, like About's tool check. Installing something shows up within
/// seconds, while the page is open.
fn cached<T: Clone>(cache: &LookupCache<T>, look_up: impl FnOnce() -> T) -> T {
    let mut c = cache.lock().unwrap_or_else(|e| e.into_inner());
    match &*c {
        Some((at, v)) if at.elapsed() < Duration::from_secs(10) => v.clone(),
        _ => {
            let v = look_up();
            *c = Some((Instant::now(), v.clone()));
            v
        }
    }
}

/// The installed icon themes (see [`cached`]).
fn installed_icon_themes() -> Vec<(String, String)> {
    static CACHE: LookupCache<Vec<(String, String)>> = Mutex::new(None);
    cached(&CACHE, crate::icon_theme::installed)
}

/// Whether text in pictures can be read here (looked up again after a while).
fn recognizer_ready(engine: captare_core::config::OcrEngine) -> bool {
    static CACHE: LookupCache<bool> = Mutex::new(None);
    cached(&CACHE, || captare_tools::ocr::engine_available(engine))
}

/// Under a setting that an administrator decided.
fn managed(t: &Theme) -> gpui::Div {
    div().pb_2().text_xs().text_color(t.warning).child(tr("Turned off by the administrator of this computer, whatever is chosen here"))
}

impl MainWindow {
    pub(in crate::ui::main_window) fn page_settings(&mut self, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        // Copy only the sections shown here; the closures below need `cx` mutably.
        let (general, capture, upload, history) = {
            let c = AppState::config(cx);
            (c.general.clone(), c.capture.clone(), c.upload.clone(), c.history.clone())
        };
        let unsent = crate::unsent::count();
        let update_time_ok = crate::updater::parse_check_time(&general.update_check_time).is_some();
        let update_time = self.bound_text("update-time", general.update_check_time.clone(), "00:00", |c, v| c.general.update_check_time = v.trim().to_string(), window, cx);
        let ent = cx.entity();
        let refresh = move |cx: &mut App| ent.update(cx, |_, cx| cx.notify());
        let r1 = refresh.clone();
        let r2 = refresh.clone();
        let r7 = refresh.clone();
        let r8 = refresh.clone();
        let r9 = refresh.clone();
        let r10 = refresh.clone();
        let r11 = refresh.clone();
        let proxy = self.bound_text(
            "proxy",
            upload.proxy.clone().unwrap_or_default(),
            "http://127.0.0.1:8080",
            |c, v| c.upload.proxy = (!v.trim().is_empty()).then(|| v.trim().to_string()),
            window,
            cx,
        );
        // Busy (being created, or capturing): "Starting…"; none after a failure.
        let backend_name = match AppState::get(cx).capturer.try_lock() {
            Ok(g) => g.as_ref().map(|c| pretty_backend(c.backend_name())).unwrap_or_else(|| tr("Not available").into()),
            Err(_) => tr("Starting…").into(),
        };
        let proxy_error = upload.proxy.as_deref().and_then(|p| ureq::Proxy::new(p).err()).map(|e| trf!("Invalid proxy: {error}", error = e));
        let autostart_on = crate::ui::autostart::is_enabled().unwrap_or(general.autostart);
        let updates_fold = fold("set-updates", general.check_updates, window, cx);
        let ocr_ready = !history.read_text || recognizer_ready(AppState::config(cx).ocr.engine);
        let accent = accent_picker(&general, t, window, cx);
        let mut cards: Vec<Rows> = Vec::new();
        cards.push(
            card(Some(tr("General")), t)
                .child(row(
                    tr("Language"),
                    Some(tr("System follows your desktop's language")),
                    self.language_picker(t, cx),
                    t,
                ))
                .child(row(
                    tr("Theme"),
                    Some(tr("System follows your desktop's color scheme and accent")),
                    segmented(
                        "theme",
                        &[(ThemePref::System, tr("System")), (ThemePref::Light, tr("Light")), (ThemePref::Dark, tr("Dark"))],
                        &general.theme,
                        move |v, cx| {
                            AppState::update_config(cx, |c| c.general.theme = v);
                            crate::theme::apply(cx);
                        },
                        t,
                    ),
                    t,
                ))
                .child(row(tr("Accent Color"), Some(tr("The color of switches, buttons and selections. Automatic follows your desktop")), accent, t))
                .child(row(
                    tr("Compact Mode"),
                    Some(tr("Less space between settings, menu entries and pages, so more fits on the screen")),
                    switch("compact", general.compact, t).on_click(|_, _, cx| {
                        AppState::update_config(cx, |c| c.general.compact = !c.general.compact);
                        crate::theme::apply(cx);
                    }),
                    t,
                ))
                .child(row(
                    tr("Remember Window Size"),
                    Some(tr("Windows open at the size they were left at")),
                    self.toggle("win-size", general.remember_window_size, |c| c.general.remember_window_size = !c.general.remember_window_size, t),
                    t,
                ))
                .child(row(
                    tr("Remember Window Position"),
                    Some(tr("Windows open where they were left")),
                    self.toggle("win-pos", general.remember_window_position, |c| c.general.remember_window_position = !c.general.remember_window_position, t),
                    t,
                ))
                .when(cfg!(windows), |d| {
                    d.child(row(
                        tr("Main Window on Top"),
                        Some(tr("Captare's main window stays above the other windows")),
                        switch("main-top", general.main_window_on_top, t).on_click(|_, _, cx| {
                            AppState::update_config(cx, |c| c.general.main_window_on_top = !c.general.main_window_on_top);
                            #[cfg(windows)]
                            crate::ui::main_window::apply_on_top(cx);
                            cx.refresh_windows();
                        }),
                        t,
                    ))
                })
                .child(row(
                    tr("Progress on the Taskbar"),
                    Some(tr("Show how far uploads are on Captare's taskbar button")),
                    self.toggle("bar-progress", general.taskbar_progress, |c| c.general.taskbar_progress = !c.general.taskbar_progress, t),
                    t,
                ))
                .child(row(tr("Icons"), Some(tr("Use Captare's own icons, your desktop's icon theme, or any installed theme")), self.icon_theme_picker(t, cx), t))
                .child(row(
                    tr("Tray Icon"),
                    Some(tr("Show Captare in the panel's system tray")),
                    switch("tray", general.show_tray_icon, t).on_click(|_, _, cx| {
                        let on = !AppState::config(cx).general.show_tray_icon;
                        AppState::update_config(cx, |c| c.general.show_tray_icon = on);
                        crate::app::set_tray_visible(on, cx);
                        cx.refresh_windows();
                    }),
                    t,
                ))
                .when(general.show_tray_icon && crate::app::tray_missing(), |d| d.child(div().pb_2().text_xs().text_color(t.warning).child(crate::tray::no_tray_hint())))
                .when(cfg!(target_os = "linux"), |d| {
                    d.child(row(tr("File Manager"), Some(tr("Opens folders: Screenshots Folder, Show in Folder")), self.file_manager_picker(t, cx), t))
                })
                .child(row(
                    tr("Sidebar Logo"),
                    Some(tr("Show the Captare logo and name above the Home tab")),
                    self.toggle("sidebar-logo", general.sidebar_logo, |c| c.general.sidebar_logo = !c.general.sidebar_logo, t),
                    t,
                ))
                .child(row(
                    tr("Start Minimized to Tray"),
                    Some(tr("Opening Captare shows only its tray icon. Starting when you log in always does.")),
                    self.toggle("min", general.start_in_tray, |c| c.general.start_in_tray = !c.general.start_in_tray, t),
                    t,
                ))
                .child(row(
                    tr("Close to Tray"),
                    Some(tr("Closing the main window keeps Captare running in the tray; when off, it quits Captare")),
                    self.toggle("close-tray", general.close_to_tray, |c| c.general.close_to_tray = !c.general.close_to_tray, t),
                    t,
                ))
                .child(row(
                    tr("Start with the Desktop"),
                    Some(tr("Runs in the background after you log in")),
                    switch("autostart", autostart_on, t).on_click(|_, _, cx| crate::app::toggle_autostart(cx)),
                    t,
                ))
                .when_some(autostart_on.then(crate::ui::autostart::wm_startup_here).flatten(), |d, (desktop, file, line)| {
                    d.child(div().text_xs().text_color(t.text_muted).child(trf!("{desktop} doesn't run autostart entries by itself. Add this to {file}:", desktop, file)))
                        .child(div().pb_2().child(crate::ui::dialogs::code_block("autostart-line", line, t)))
                })
                .child(row(
                    tr("Global Shortcuts"),
                    Some(tr("Register the shortcuts from Hotkey Settings, or bind `captare <action>` in your desktop instead")),
                    segmented(
                        "hkb",
                        &[(HotkeyBackend::Auto, tr("Automatic")), (HotkeyBackend::None, tr("Off (Use Desktop Settings)"))],
                        &general.hotkey_backend,
                        move |v, cx| {
                            AppState::update_config(cx, |c| c.general.hotkey_backend = v);
                            // Apply now: drop the registered shortcuts, or register them.
                            if v == HotkeyBackend::None {
                                crate::app::stop_hotkeys(cx);
                            } else {
                                crate::app::start_hotkeys(cx);
                            }
                            r1(cx);
                        },
                        t,
                    ),
                    t,
                ))
                // Only Windows says whether a program fills the screen.
                .when(cfg!(windows), |d| {
                    d.child(row(
                        tr("Pause Shortcuts During Full Screen"),
                        Some(tr("Shortcuts do nothing while a game, video or presentation fills the screen, except during a recording")),
                        self.toggle("hk-fullscreen", general.pause_hotkeys_in_fullscreen, |c| c.general.pause_hotkeys_in_fullscreen = !c.general.pause_hotkeys_in_fullscreen, t),
                        t,
                    ))
                })
                .child(row(
                    tr("Ignore Repeated Shortcuts"),
                    Some(tr("The same shortcut pressed again within this time does nothing")),
                    segmented(
                        "hk-repeat",
                        &[(0u32, tr("Off")), (250, "0.25 s"), (500, "0.5 s"), (1000, tr("1 s"))],
                        &general.hotkey_repeat_ms,
                        |v, cx| {
                            AppState::update_config(cx, |c| c.general.hotkey_repeat_ms = v);
                            crate::app::REPEAT_MS.store(v, std::sync::atomic::Ordering::Relaxed);
                            cx.refresh_windows();
                        },
                        t,
                    ),
                    t,
                ))
                .when(crate::render::SUPPORTED, |d| d.child(row(
                    tr("Rendering"),
                    Some(tr("Automatic uses the graphics card when there is one. CPU Only draws everything on the processor: it looks the same but uses more processor time. Applies after restarting Captare.")),
                    segmented(
                        "render",
                        &[(RenderMode::Automatic, tr("Automatic")), (RenderMode::Cpu, tr("CPU Only"))],
                        &general.render,
                        |v, cx| {
                            AppState::update_config(cx, |c| c.general.render = v);
                            cx.refresh_windows();
                        },
                        t,
                    ),
                    t,
                )))
                .when(crate::render::overridden(), |d| {
                    d.child(div().pb_2().text_xs().text_color(t.text_muted).child(trf!("The {variable} environment variable chooses the rendering while it is set.", variable = crate::render::OVERRIDE_ENV)))
                })
                .when(crate::render::restart_needed(general.render), |d| {
                    d.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .pb_2()
                            .child(div().text_xs().text_color(t.warning).child(tr("Restart Captare to use the new rendering setting.")))
                            .when(crate::render::can_restart(), |d| d.child(button("render-restart", tr("Restart Now"), ButtonKind::Normal, t).on_click(|_, _, cx| crate::app::ask_then_restart(cx)))),
                    )
                }),
        );
        cards.push(
            card(Some(tr("Updates")), t)
                .child(row(
                    tr("Check for Updates Automatically"),
                    Some(tr("Once a day and when you open Captare. Captare asks before it updates itself")),
                    self.toggle("updates", general.check_updates, |c| c.general.check_updates = !c.general.check_updates, t),
                    t,
                ))
                .when(captare_core::policy::get().no_updates, |d| d.child(managed(t)))
                .group(updates_fold, false, |d| {
                    d.child(row(tr("Check At"), Some(tr("24-hour time, e.g. 00:00 for midnight; if the computer is off then, Captare checks when it next runs")), div().w(px(90.0)).child(update_time), t))
                        .when(!update_time_ok, |d| d.child(div().pb_2().text_xs().text_color(t.warning).child(tr("Not a valid time; checking at 00:00 instead."))))
                })
                .child(row(
                    tr("Update Badge"),
                    Some(tr("Show a \"!\" on the tray icon while an update is available")),
                    switch("update-badge", general.update_badge, t).on_click(|_, _, cx| {
                        AppState::update_config(cx, |c| c.general.update_badge = !c.general.update_badge);
                        crate::updater::apply_badge(cx);
                        cx.refresh_windows();
                    }),
                    t,
                ))
                .child(row(
                    tr("Check Now"),
                    Some(&if crate::updater::update_available() {
                        trf!("Installed: Captare {version}. A newer version is available.", version = crate::updater::current())
                    } else {
                        trf!("Installed: Captare {version}", version = crate::updater::current())
                    }),
                    button(
                        "check-updates",
                        if crate::updater::busy() { tr("Checking…") } else { tr("Check for Updates") },
                        ButtonKind::Normal,
                        t,
                    )
                    .on_click(|_, _, cx| {
                        if !crate::updater::busy() {
                            crate::updater::check_now(cx);
                        }
                    }),
                    t,
                )),
        );
        let integrity = AppState::config(cx).integrity.clone();
        let integrity_fold = fold("set-integrity", integrity.enabled, window, cx);
        cards.push(
            card(Some(tr("File Integrity")), t)
                .child(row(
                    tr("Check File Integrity"),
                    Some(tr("A hash of every capture, recording, archive and backup is taken when it is saved; files changed or damaged since are marked with an exclamation mark")),
                    self.toggle("integrity-on", integrity.enabled, |c| c.integrity.enabled = !c.integrity.enabled, t),
                    t,
                ))
                .group(integrity_fold, false, |d| {
                    use captare_core::integrity::HashAlgorithm as H;
                    d.child(row(
                        tr("Hash Function"),
                        Some(tr("All of them stay safe against quantum computers. SHA3-256 is the family of the post-quantum standards; BLAKE3 is the lightest on the processor. Files saved earlier keep the hash they were saved with")),
                        segmented(
                            "integrity-hash",
                            &H::ALL.map(|a| (a, a.label())),
                            &integrity.algorithm,
                            |v, cx| {
                                AppState::update_config(cx, |c| c.integrity.algorithm = v);
                                cx.refresh_windows();
                            },
                            t,
                        ),
                        t,
                    ))
                    .child(row(
                        tr("Full Check"),
                        Some(tr("How often each file is read again and compared with its hash, one at a time in the background. Size and date are compared every time a file is shown")),
                        segmented(
                            "integrity-days",
                            &[(7u32, tr("Every Week")), (30, tr("Every Month")), (0, tr("Only When Asked"))],
                            &integrity.recheck_days,
                            |v, cx| {
                                AppState::update_config(cx, |c| c.integrity.recheck_days = v);
                                cx.refresh_windows();
                            },
                            t,
                        ),
                        t,
                    ))
                    .child(row(
                        tr("Check All Files Now"),
                        None,
                        button("integrity-now", tr("Check Now"), ButtonKind::Normal, t).on_click(|_, _, cx| crate::integrity::check_all_now(cx)),
                        t,
                    ))
                }),
        );
        let logging = AppState::config(cx).logging.clone();
        let log_fold = fold("set-logging", logging.enabled, window, cx);
        cards.push(
            card(Some(tr("Debug Log")), t)
                .child(row(
                    tr("Write Log Files"),
                    Some(tr("What Captare does and what goes wrong, to look into problems. They stay on this computer, without passwords, keys or tokens")),
                    self.toggle("log-files", logging.enabled, |c| c.logging.enabled = !c.logging.enabled, t),
                    t,
                ))
                .group(log_fold, false, |d| {
                    let presets = [7u32, 14, 30, 60, 90];
                    let is_custom = self.custom_log_days || !presets.contains(&logging.keep_days);
                    let selected_preset = if is_custom { 0u32 } else { logging.keep_days };
                    let ent = cx.entity();
                    let d = d.child(row(
                        tr("Keep Log Files"),
                        Some(tr("Older logs and crash reports are deleted")),
                        segmented(
                            "log-days",
                            &[(7u32, tr("1 Week")), (14, tr("2 Weeks")), (30, tr("30 Days")), (60, tr("60 Days")), (90, tr("90 Days")), (0, tr("Custom"))],
                            &selected_preset,
                            move |v, cx| {
                                ent.update(cx, |mw, cx| {
                                    if v == 0 {
                                        mw.custom_log_days = true;
                                        mw.log_days_draft = AppState::config(cx).logging.keep_days.to_string();
                                    } else {
                                        mw.custom_log_days = false;
                                        mw.log_days_draft.clear();
                                        AppState::update_config(cx, |c| c.logging.keep_days = v);
                                    }
                                    cx.refresh_windows();
                                });
                            },
                            t,
                        ),
                        t,
                    ));
                    if !is_custom {
                        return d;
                    }
                    if !self.custom_log_days {
                        self.custom_log_days = true;
                        self.log_days_draft = logging.keep_days.to_string();
                    }
                    let (edited, field) = edited_text_field(ElementId::Name("log-days-custom".into()), &self.log_days_draft, "14".into(), window, cx);
                    if let Some(now) = edited {
                        let digits: String = now.chars().filter(|c| c.is_ascii_digit()).take(4).collect();
                        if let Ok(n) = digits.parse::<u32>() {
                            let clamped = n.clamp(1, 3650);
                            self.log_days_draft = clamped.to_string();
                            AppState::update_config(cx, |c| c.logging.keep_days = clamped);
                        } else {
                            self.log_days_draft = digits;
                        }
                    }
                    let cur = logging.keep_days.max(1);
                    d.child(row(
                        tr("Custom Log Retention"),
                        Some(tr("Exact number of days to keep log files and crash reports (1–3650)")),
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().w(px(72.0)).child(field))
                            .child(stepper("log-days-step", trn!("{n} day", "{n} days", cur), 84.0, false, t, cx, |mw, delta, shift, cx| {
                                let next = (AppState::config(cx).logging.keep_days as i64 + delta * if shift { 10 } else { 1 }).clamp(1, 3650) as u32;
                                mw.log_days_draft = next.to_string();
                                AppState::update_config(cx, |c| c.logging.keep_days = next);
                                cx.notify();
                            })),
                        t,
                    ))
                })
                .child(row(
                    tr("Level of Detail"),
                    Some(tr("Detailed adds every request and decision; Everything also what repeats many times a second")),
                    segmented(
                        "log-detail",
                        &[(captare_core::logs::Detail::Normal, tr("Normal")), (captare_core::logs::Detail::Detailed, tr("Detailed")), (captare_core::logs::Detail::Everything, tr("Everything"))],
                        &logging.detail,
                        |v, cx| {
                            AppState::update_config(cx, |c| c.logging.detail = v);
                            cx.refresh_windows();
                        },
                        t,
                    ),
                    t,
                ))
                .child(row(tr("Debug Log"), None, button("open-debug-log", tr("Open"), ButtonKind::Normal, t).on_click(|_, _, cx| crate::ui::debug::open_log(cx)), t)),
        );
        cards.push(
            card(Some(tr("Capture")), t)
                .child(row(
                    tr("Capture Backend"),
                    Some(&trf!("In use: {backend}", backend = backend_name)),
                    // Only one choice (Windows): no switch to flip.
                    if capture_backend_choices(capture.backend).len() < 2 { setting_rows::only_choice(tr("Automatic"), t) } else { segmented(
                        "cb",
                        &capture_backend_choices(capture.backend),
                        &capture.backend,
                        move |v, cx| {
                            AppState::update_config(cx, |c| c.capture.backend = v);
                            // Recreate the capturer with the new backend. Dropping it waits for
                            // any capture in progress, so never on the UI thread.
                            let cap = AppState::get(cx).capturer.clone();
                            let r2b = r2.clone();
                            cx.spawn(async move |cx| {
                                let made = cx
                                    .background_spawn(async move {
                                        if let Ok(mut g) = cap.lock() {
                                            *g = None;
                                        }
                                        AppState::with_capturer(&cap, v, |_| Ok(()))
                                    })
                                    .await;
                                cx.update(|cx| {
                                    if let Err(e) = made {
                                        crate::pipeline::error(tr("Capture backend unavailable"), &e, cx);
                                    }
                                    r2b(cx);
                                });
                            })
                            .detach();
                            r2(cx);
                        },
                        t,
                    ) },
                    t,
                ))
                .child(row(
                    tr("Task Settings"),
                    Some(tr("How captures, recordings, uploads and notifications work, for all of them or for one hotkey")),
                    button("open-task-settings", tr("Open"), ButtonKind::Normal, t).on_click(|_, _, cx| crate::ui::task_settings::open(None, cx)),
                    t,
                )),
        );
        cards.push(
            card(Some(tr("Uploads & Privacy")), t)
                .child(row(
                    tr("Disable Uploads"),
                    Some(tr("Nothing is sent to upload destinations, URL shorteners or sharing services, and the upload actions are greyed out. Captures that were only going to be uploaded are saved instead.")),
                    self.toggle("uploads-off", upload.disabled, |c| c.upload.disabled = !c.upload.disabled, t),
                    t,
                ))
                .when(captare_core::policy::get().no_uploads, |d| d.child(managed(t)))
                .child(row(
                    tr("Block the Webcam"),
                    Some(tr("Captare never opens a webcam or looks for one, whatever recordings are set to show. Turning this on also ends a webcam in use.")),
                    self.toggle("webcam-block", general.block_webcam, |c| c.general.block_webcam = !c.general.block_webcam, t),
                    t,
                ))
                .child(row(
                    tr("Metadata in Outside Images"),
                    Some(tr("GPS location, camera and dates in images you drag in, open or paste. Captures never contain any. Originals are not changed.")),
                    segmented(
                        "import-meta",
                        &ImportMetadata::ALL.map(|m| (m, tr(m.label()))),
                        &general.import_metadata,
                        move |v, cx| {
                            AppState::update_config(cx, |c| c.general.import_metadata = v);
                            r7(cx);
                        },
                        t,
                    ),
                    t,
                ))
                .child(row(
                    tr("Simultaneous Uploads"),
                    Some(tr("More uploads wait until one finishes")),
                    segmented(
                        "max-parallel",
                        &[(1u32, "1"), (2, "2"), (3, "3"), (5, "5"), (10, "10")],
                        &upload.max_parallel,
                        move |v, cx| {
                            AppState::update_config(cx, |c| c.upload.max_parallel = v);
                            r8(cx);
                        },
                        t,
                    ),
                    t,
                ))
                .child(row(
                    tr("Upload Timeout"),
                    Some(tr("Give up on an upload that makes no progress for this long")),
                    segmented(
                        "timeout",
                        &[(30u64, tr("30 s")), (60, tr("1 min")), (120, tr("2 min")), (300, tr("5 min")), (900, tr("15 min"))],
                        &upload.timeout_secs,
                        move |v, cx| {
                            AppState::update_config(cx, |c| c.upload.timeout_secs = v);
                            r9(cx);
                        },
                        t,
                    ),
                    t,
                ))
                .child(row(
                    tr("Retry Failed Uploads"),
                    Some(tr("Try again before reporting a failure: after 2 seconds, then 10, then 30")),
                    segmented(
                        "retries",
                        &[(0u32, tr("Off")), (1, "1×"), (2, "2×"), (3, "3×")],
                        &upload.retries,
                        |v, cx| {
                            AppState::update_config(cx, |c| c.upload.retries = v);
                            cx.refresh_windows();
                        },
                        t,
                    ),
                    t,
                ))
                .child(row(
                    tr("Send Failed Uploads Later"),
                    Some(tr("When the connection or the server was the problem: Captare keeps the upload and sends it by itself once that works again, also after a restart")),
                    switch("send-later", upload.send_later, t).on_click(|_, _, cx| {
                        AppState::update_config(cx, |c| c.upload.send_later = !c.upload.send_later);
                        crate::unsent::plan(cx);
                        cx.refresh_windows();
                    }),
                    t,
                ))
                .when(unsent > 0, |c| {
                    c.child(row(
                        tr("Unsent Uploads"),
                        Some(&trn!("{n} upload failed and is kept until it is sent or discarded", "{n} uploads failed and are kept until they are sent or discarded", unsent)),
                        div()
                            .flex()
                            .gap_2()
                            .child(button("unsent-errors", tr("Show Errors"), ButtonKind::Normal, t).on_click(|_, _, cx| {
                                if let Some(text) = crate::unsent::errors(None) {
                                    crate::ui::tools::open_text_result(tr("Unsent Uploads"), text, cx);
                                }
                            }))
                            .child(button("unsent-send", tr("Send Now"), ButtonKind::Normal, t).on_click(|_, _, cx| crate::unsent::send_all(cx)))
                            .child(button("unsent-discard", tr("Discard All"), ButtonKind::Danger, t).on_click(|_, _, cx| crate::unsent::discard_all(cx))),
                        t,
                    ))
                })
                .child(row(
                    tr("Ask Before Uploading Many Files"),
                    Some(tr("When more files than this are uploaded at once")),
                    segmented(
                        "confirm-count",
                        &[(0u32, tr("Never")), (5, "5"), (10, "10"), (20, "20"), (50, "50")],
                        &upload.confirm_file_count,
                        |v, cx| {
                            AppState::update_config(cx, |c| c.upload.confirm_file_count = v);
                            cx.refresh_windows();
                        },
                        t,
                    ),
                    t,
                ))
                .child(row(
                    tr("Ask Before Uploading Large Files"),
                    Some(tr("When a file is larger than this")),
                    segmented(
                        "confirm-size",
                        &[(0u32, tr("Never")), (10, "10 MB"), (50, "50 MB"), (100, "100 MB"), (500, "500 MB")],
                        &upload.confirm_file_size_mb,
                        |v, cx| {
                            AppState::update_config(cx, |c| c.upload.confirm_file_size_mb = v);
                            cx.refresh_windows();
                        },
                        t,
                    ),
                    t,
                ))
                .child(row(
                    tr("Ask Before Uploading the Clipboard"),
                    Some(tr("When you press Ctrl+V on Home")),
                    self.toggle("confirm-paste", upload.confirm_paste, |c| c.upload.confirm_paste = !c.upload.confirm_paste, t),
                    t,
                ))
                .child(row(
                    tr("Allow Insecure HTTP"),
                    Some(tr("Not recommended: credentials and files travel unencrypted")),
                    self.toggle("http", upload.allow_insecure_http, |c| c.upload.allow_insecure_http = !c.upload.allow_insecure_http, t),
                    t,
                ))
                .child(row(
                    tr("Proxy"),
                    Some(proxy_error.as_deref().unwrap_or(tr("For uploads and downloads: http://, https:// or socks5:// address"))),
                    div().w(px(300.0)).max_w_full().child(proxy),
                    t,
                )),
        );
        cards.push(
            card(Some(tr("History")), t)
                .child(row(
                    tr("Keep History"),
                    Some(tr("Remember captures and uploads in History")),
                    self.toggle("hist", history.enabled, |c| c.history.enabled = !c.history.enabled, t),
                    t,
                ))
                .child(row(
                    tr("Keep Thumbnails"),
                    Some(tr("Save small previews of captures. Turning this off deletes the saved ones; Home then shows the image files")),
                    switch("keep-thumbs", history.keep_thumbnails, t).on_click(|_, _, cx| {
                        let keep = !AppState::config(cx).history.keep_thumbnails;
                        AppState::update_config(cx, |c| c.history.keep_thumbnails = keep);
                        if keep {
                            crate::ui::main_window::refresh_history(cx);
                        } else {
                            // Refresh once the files are gone, so Home shows the images instead.
                            cx.spawn(async move |cx| {
                                cx.background_spawn(async { crate::pipeline::remove_all_thumbnails() }).await;
                                cx.update(crate::ui::main_window::refresh_history);
                            })
                            .detach();
                        }
                        cx.refresh_windows();
                    }),
                    t,
                ))
                .child(row(
                    tr("Search Text in Screenshots"),
                    Some(tr("Reads the text in each new capture on this computer, so a search in History finds it. Uses some processor time after every capture")),
                    self.toggle("read-text", history.read_text, |c| c.history.read_text = !c.history.read_text, t),
                    t,
                ))
                .when(history.read_text && !ocr_ready, |d| d.child(div().pb_2().text_xs().text_color(t.warning).child(tr("No text recognizer is available. Install Tesseract, or a language with text recognition in Windows."))))
                .child(row(
                    tr("Note Program and Window Title"),
                    Some(tr("Keeps them with each capture, on this computer only, so History can search and filter by them")),
                    self.toggle("note-windows", history.note_windows, |c| c.history.note_windows = !c.history.note_windows, t),
                    t,
                ))
                .child(row(
                    tr("Remember Search"),
                    Some(tr("The History window opens with the last search")),
                    self.toggle("remember-search", history.remember_search, |c| {
                        c.history.remember_search = !c.history.remember_search;
                        c.history.window.search.clear();
                    }, t),
                    t,
                ))
                .child(row(
                    tr("Import a Folder"),
                    Some(tr("Lists its pictures and videos in History. The files stay where they are, and ones already listed are skipped")),
                    button("import-folder", tr("Choose Folder…"), ButtonKind::Normal, t).on_click(|_, _, cx| crate::found_files::import(cx)),
                    t,
                ))
                .child(row(
                    tr("Show File Type"),
                    Some(tr("Mark thumbnails with their file type, such as PNG or MP4, as a faint watermark")),
                    self.toggle("show-file-type", history.show_file_type, |c| c.history.show_file_type = !c.history.show_file_type, t),
                    t,
                ))
                .child(row(
                    tr("Maximum Entries"),
                    Some(tr("The oldest entries are removed beyond this. All has no limit, and also lists the other files in the folders Captare saves to")),
                    segmented(
                        "hist-max",
                        &[(1_000u32, "1,000"), (5_000, "5,000"), (10_000, "10,000"), (50_000, "50,000"), (100_000, "100,000"), (0, tr("All"))],
                        &history.max_entries,
                        move |v, cx| {
                            let was = AppState::config(cx).history.max_entries;
                            AppState::update_config(cx, |c| c.history.max_entries = v);
                            if v == 0 && was != 0 {
                                crate::found_files::look_at_everything(cx);
                            }
                            r10(cx);
                        },
                        t,
                    ),
                    t,
                ))
                .child(row(
                    tr("Click on Home"),
                    Some(tr("What a click on an entry does. Where it can't, such as without a link, it opens the preview")),
                    segmented(
                        "home-click",
                        &[(HomeClick::Preview, tr("Preview")), (HomeClick::OpenFile, tr("File")), (HomeClick::OpenFolder, tr("Folder")), (HomeClick::OpenLink, tr("Link")), (HomeClick::Edit, tr("Edit"))],
                        &history.home_click,
                        |v, cx| {
                            AppState::update_config(cx, |c| c.history.home_click = v);
                            cx.refresh_windows();
                        },
                        t,
                    ),
                    t,
                ))
                .child(row(
                    tr("Names on Home"),
                    Some(tr("In the icon views")),
                    segmented(
                        "home-names",
                        &[(HomeNames::Below, tr("Below")), (HomeNames::Above, tr("Above")), (HomeNames::Hidden, tr("Hidden"))],
                        &history.home_names,
                        |v, cx| {
                            AppState::update_config(cx, |c| c.history.home_names = v);
                            cx.refresh_windows();
                        },
                        t,
                    ),
                    t,
                ))
                .child(row(
                    tr("Image Preview"),
                    Some(tr("How clicking an item in History shows it")),
                    segmented(
                        "preview-mode",
                        &[(captare_core::config::PreviewMode::Fullscreen, tr("Full Screen")), (captare_core::config::PreviewMode::InWindow, tr("Inside the Window"))],
                        &history.preview_mode,
                        move |v, cx| {
                            AppState::update_config(cx, |c| c.history.preview_mode = v);
                            r11(cx);
                        },
                        t,
                    ),
                    t,
                ))
                .child(row(
                    tr("Preview Background"),
                    Some(tr("The dark area around the picture. See-Through lets what is behind it show faintly")),
                    segmented(
                        "preview-background",
                        &[(true, tr("See-Through")), (false, tr("Solid"))],
                        &history.preview_see_through,
                        move |v, cx| {
                            AppState::update_config(cx, |c| c.history.preview_see_through = v);
                            cx.refresh_windows();
                        },
                        t,
                    ),
                    t,
                ))
                .child(row(
                    tr("Preview Quality"),
                    Some(tr("High: a picture shrunk to fit is resized carefully, as sharp as the file. Fast: the graphics card shrinks it, which is quicker but can make text look rough")),
                    segmented(
                        "preview-quality",
                        &[(captare_core::config::PreviewQuality::High, tr("High")), (captare_core::config::PreviewQuality::Fast, tr("Fast"))],
                        &history.preview_quality,
                        move |v, cx| {
                            AppState::update_config(cx, |c| c.history.preview_quality = v);
                            cx.refresh_windows();
                        },
                        t,
                    ),
                    t,
                ))
                .child(row(
                    tr("Zoomed-In Pixels"),
                    Some(tr("How a picture zoomed in past twice its size looks: Sharp shows each pixel as a crisp block; Smooth blends them")),
                    segmented(
                        "preview-zoom-pixels",
                        &[(captare_core::config::ResolutionFilter::Sharp, tr("Sharp")), (captare_core::config::ResolutionFilter::Smooth, tr("Smooth"))],
                        &history.preview_zoom_pixels,
                        move |v, cx| {
                            AppState::update_config(cx, |c| c.history.preview_zoom_pixels = v);
                            cx.refresh_windows();
                        },
                        t,
                    ),
                    t,
                ))
                .child({
                    let (title, label) = crate::ui::confirm::word_label(tr("Type {word} to Clear History"), crate::ui::main_window::history::clear_history_word(), t);
                    setting_rows::styled_row(
                        title,
                        label,
                        Some(tr("Clear History on Home asks for the word to be typed first, so a slip can't empty it. Off: a plain yes or no")),
                        self.toggle("type-to-clear", history.type_to_clear, |c| c.history.type_to_clear = !c.history.type_to_clear, t),
                        t,
                    )
                }),
        );
        cards.push(self.archive_settings(t, window, cx));
        cards.push(self.backup_settings(t, window, cx));
        cards.extend(self.extra_settings(t, cx));
        if captare_capture::shell::supported() {
            cards.push(shell_settings(t));
        }
        if crate::browser::supported() {
            cards.push(browser_settings(AppState::config(cx).general.browser_extension, t));
        }
        cards.push(
            card(Some(tr("Files")), t)
                .child(row(
                    if cfg!(windows) { tr("Move Deleted Files to the Recycle Bin") } else { tr("Move Deleted Files to the Trash") },
                    Some(tr("Files deleted from Home and History, or after their upload, can be restored. Off: they are deleted for good")),
                    self.toggle("to-trash", general.delete_to_trash, |c| c.general.delete_to_trash = !c.general.delete_to_trash, t),
                    t,
                ))
                .child(block(
                format!("{} {}", tr("Open Config Folder"), tr("Reload Config")),
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        button("cfgdir", tr("Open Config Folder"), ButtonKind::Normal, t)
                            .on_click(|_, _, cx| AppState::get(cx).commands.send(Command::OpenPath { path: captare_core::paths::config_dir() })),
                    )
                    .child(button("reload", tr("Reload Config"), ButtonKind::Normal, t).on_click(|_, _, cx| AppState::get(cx).commands.send(Command::ReloadConfig)))
                    .child(div().flex_1().min_w_0().truncate().text_xs().text_color(t.text_muted).child(captare_core::paths::config_file().display().to_string())),
            )),
        );
        self.search_page(cards, t, window, cx)
    }

    /// The Settings page: the search box, then every card or only what matches.
    fn search_page(&self, cards: Vec<Rows>, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        let (state, field) = crate::ui::widgets::search_field(ElementId::Name(format!("settings-search-{}", self.settings_search.0).into()), self.settings_search.1.clone(), tr("Search settings"), window, cx);
        let search = state.read(cx).as_str().to_string();
        let searching = !search.trim().is_empty();
        // The sections: all cards, or one group of them (a search looks through all of them).
        let section = self.settings_section.clone().filter(|_| !searching);
        let sections = {
            let mut d = div().flex().flex_wrap().gap(px(2.0)).p(px(2.0)).rounded(px(t.radius)).bg(t.bg_alt).border_1().border_color(t.border);
            for (k, key) in std::iter::once(None).chain(SECTIONS.iter().map(|(s, _)| Some(*s))).enumerate() {
                let name = key.map(str::to_string);
                let on = !searching && section == name;
                let label = key.map_or(tr("All"), tr);
                d = d.child(
                    div()
                        .id(ElementId::Name(format!("set-section-{k}").into()))
                        .px_3()
                        .py_1()
                        .rounded(px((t.radius - 2.0).max(2.0)))
                        .text_sm()
                        .whitespace_nowrap()
                        .cursor_pointer()
                        .when(on, |d| d.bg(t.accent).text_color(t.accent_text))
                        .when(!on, |d| d.text_color(t.text_muted).hover(|s| s.bg(t.surface_hover).text_color(t.text)))
                        .child(label)
                        .on_click(cx.listener(move |mw, _, _, cx| {
                            log::debug!("settings section: {}", name.as_deref().unwrap_or("all"));
                            mw.settings_section = name.clone();
                            cx.notify();
                        })),
                );
            }
            d
        };
        let cards: Vec<Rows> = cards.into_iter().filter(|c| section.as_deref().is_none_or(|s| section_of(c.title().unwrap_or("")) == s)).collect();
        let shown = setting_rows::render(cards, &search, t);
        let elsewhere = if searching { self.settings_elsewhere(&search, t, cx) } else { None };
        let none = shown.is_empty() && elsewhere.is_none();
        div()
            .flex()
            .flex_col()
            .gap_3()
            .when_some(crate::debug_hooks::parse::<f32>(crate::debug_hooks::PAGE_OFFSET), |d, y| d.mt(px(-y)))
            .child(heading(tr("Settings"), t))
            .child(
                div().flex().items_center().gap_2().child(icon("search", t.text_muted, 16.0)).child(div().flex_1().min_w_0().child(field)).child(search_help("settings-search-help", &search, t)),
            )
            .child(sections)
            .children(shown)
            .children(elsewhere)
            .when(none, |d| d.child(muted(search_problem(&search).unwrap_or_else(|| tr("No settings match your search.").into()), t)))
    }

    /// Matching settings that live on other pages, with a button to go there.
    fn settings_elsewhere(&self, search: &str, t: &Theme, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let plain = |s: &'static str| s.trim_end_matches('…');
        let pages: [(Page, &str, Vec<&str>); 4] = [
            (Page::Workflows, plain(tr("Hotkey Settings…")), vec![tr("Global Shortcuts"), tr("Workflows")]),
            (Page::Destinations, plain(tr("Destination Settings…")), vec![tr("Destinations"), tr("Cloud Accounts"), tr("URL Shorteners")]),
            (Page::CustomUploaders, plain(tr("Custom Uploaders…")), vec![tr("Import .sxcu…")]),
            (Page::Effects, plain(tr("Image Effects…")), vec![]),
        ];
        let mut q = Query::new(search);
        let hit = |q: &Query, page: &str, items: &[&str]| q.matches(page) || items.iter().any(|i| q.matches(&format!("{page}\n{i}")));
        let tasks: Vec<(String, Vec<&str>)> = crate::ui::task_settings::TaskPage::all(false).map(|p| (format!("{} › {}", plain(tr("Task Settings…")), p.label()), p.settings())).collect();
        q.anywhere = !pages.iter().any(|(_, name, items)| hit(&q, name, items)) && !tasks.iter().any(|(name, items)| hit(&q, name, items));
        // In the Task Settings window: opened with the same search.
        let tasks: Vec<_> = tasks.into_iter().filter(|(name, items)| hit(&q, name, items)).collect();
        let found: Vec<_> = pages.into_iter().filter(|(_, name, items)| hit(&q, name, items)).collect();
        if tasks.is_empty() && found.is_empty() {
            return None;
        }
        let in_tasks = tasks.into_iter().enumerate().map(|(k, (name, items))| {
            let which: Vec<&str> = items.into_iter().filter(|i| q.matches(&format!("{name}\n{i}"))).collect();
            let text = search.to_string();
            crate::ui::widgets::row(
                name,
                (!which.is_empty()).then(|| which.join(" · ")).as_deref(),
                button(ElementId::Name(format!("set-go-task-{k}").into()), tr("Open"), ButtonKind::Normal, t).on_click(move |_, _, cx| crate::ui::task_settings::open_search(text.clone(), cx)),
                t,
            )
        });
        Some(crate::ui::widgets::card(Some(tr("On Other Pages")), t).children(in_tasks).children(found.into_iter().map(|(page, name, items)| {
            let which: Vec<&str> = items.into_iter().filter(|i| q.matches(&format!("{name}\n{i}"))).collect();
            crate::ui::widgets::row(
                name.to_string(),
                (!which.is_empty()).then(|| which.join(" · ")).as_deref(),
                button(ElementId::Name(format!("set-go-{page:?}").into()), tr("Open"), ButtonKind::Normal, t).on_click(cx.listener(move |mw, _, _, cx| mw.go(page, cx))),
                t,
            )
        })))
    }

    /// A drop-down button for one of the [`ChoiceMenu`] settings.
    pub(in crate::ui::main_window) fn choice_picker(&self, which: ChoiceMenu, label: impl Into<SharedString>, t: &Theme, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let label = label.into();
        let open = self.menu.open == Some(MenuKey::Choice(which));
        button(ElementId::Name(format!("choice-{which:?}").into()), "", if open { ButtonKind::Primary } else { ButtonKind::Normal }, t)
            .min_w(px(170.0))
            .max_w(px(280.0))
            .justify_between()
            .child(div().min_w_0().truncate().child(label))
            .child(icon("chevron-down", if open { t.accent_text } else { t.text_muted }, 14.0))
            .on_click(cx.listener(move |mw, ev: &gpui::ClickEvent, window, cx| {
                if mw.menu.open == Some(MenuKey::Choice(which)) {
                    mw.menu.close();
                } else {
                    mw.menu.show(MenuKey::Choice(which), Anchor::Point(ev.position()));
                    mw.focus.focus(window, cx);
                }
                cx.notify();
            }))
    }

    /// Items of a [`ChoiceMenu`] drop-down.
    pub(in crate::ui::main_window) fn choice_menu(&self, which: ChoiceMenu, cx: &mut Context<Self>) -> Vec<MenuItem> {
        match which {
            ChoiceMenu::ArchiveFormat => self.archive_format_menu(cx),
            ChoiceMenu::BackupPlace => self.backup_place_menu(cx),
            ChoiceMenu::TrayClick(n) => super::workflows::action_menu(Some(tray_click(&mut AppState::config(cx).general.clone(), n)), workflow_names(cx), move |a, cx| {
                AppState::update_config(cx, |c| *tray_click(&mut c.general, n) = a);
                cx.refresh_windows();
            }),
            ChoiceMenu::AddAction(list) => super::workflows::action_menu(None, workflow_names(cx), move |a, cx| list.edit(cx, |l| l.push(a))),
        }
    }

    /// Settings → Language: a drop-down button.
    fn language_picker(&self, t: &Theme, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let setting = AppState::config(cx).general.language.clone();
        let label = language_choice_label(&setting);
        let open = self.menu.open == Some(MenuKey::Language);
        button("language", "", if open { ButtonKind::Primary } else { ButtonKind::Normal }, t)
            .min_w(px(170.0))
            .max_w(px(280.0))
            .justify_between()
            .child(div().min_w_0().truncate().child(label))
            .child(icon("chevron-down", if open { t.accent_text } else { t.text_muted }, 14.0))
            .on_click(cx.listener(|mw, ev: &gpui::ClickEvent, window, cx| {
                if mw.menu.open == Some(MenuKey::Language) {
                    mw.menu.close();
                } else {
                    mw.menu.show(MenuKey::Language, Anchor::Point(ev.position()));
                    mw.focus.focus(window, cx);
                }
                cx.notify();
            }))
    }

    /// Settings → File Manager: a drop-down button.
    fn file_manager_picker(&self, t: &Theme, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let label = file_manager_label(&AppState::config(cx).general.file_manager);
        let open = self.menu.open == Some(MenuKey::FileManager);
        button("file-manager", "", if open { ButtonKind::Primary } else { ButtonKind::Normal }, t)
            .min_w(px(170.0))
            .max_w(px(280.0))
            .justify_between()
            .child(div().min_w_0().truncate().child(label))
            .child(icon("chevron-down", if open { t.accent_text } else { t.text_muted }, 14.0))
            .on_click(cx.listener(|mw, ev: &gpui::ClickEvent, window, cx| {
                if mw.menu.open == Some(MenuKey::FileManager) {
                    mw.menu.close();
                } else {
                    // Installed or removed since the list was read.
                    file_managers(true);
                    mw.menu.show(MenuKey::FileManager, Anchor::Point(ev.position()));
                    mw.focus.focus(window, cx);
                }
                cx.notify();
            }))
    }

    /// Items of the File Manager drop-down: the system default, then every installed
    /// file manager.
    pub(in crate::ui::main_window) fn file_manager_menu(&self, cx: &mut Context<Self>) -> Vec<MenuItem> {
        let setting = AppState::config(cx).general.file_manager.clone();
        let (list, _) = file_managers(false);
        let item = |label: String, id: String| {
            let checked = id == setting;
            MenuItem::action(label, move |_, cx| {
                crate::app::set_file_manager(&id);
                let v = id.clone();
                AppState::update_config(cx, move |c| c.general.file_manager = v);
                cx.refresh_windows();
            })
            .checked(checked)
        };
        let mut items = vec![item(file_manager_label(""), String::new())];
        if !list.is_empty() {
            items.push(MenuItem::Separator);
        }
        items.extend(list.into_iter().map(|(id, label)| item(label, id)));
        items
    }

    /// Items of the Language drop-down.
    pub(in crate::ui::main_window) fn language_menu(&self, cx: &mut Context<Self>) -> Vec<MenuItem> {
        let setting = AppState::config(cx).general.language.clone();
        let item = |label: SharedString, value: &'static str| {
            let checked = if value == crate::i18n::SYSTEM { setting.eq_ignore_ascii_case(value) } else { crate::i18n::resolve(&setting) == value && !setting.eq_ignore_ascii_case(crate::i18n::SYSTEM) };
            MenuItem::action(label, move |_, cx| crate::app::set_language(value, cx)).checked(checked)
        };
        let mut items = vec![item(language_choice_label(crate::i18n::SYSTEM).into(), crate::i18n::SYSTEM), MenuItem::Separator];
        items.extend(crate::i18n::LANGUAGES.iter().map(|l| item(l.native.into(), l.code)));
        if crate::debug_hooks::flag(crate::debug_hooks::PSEUDO_LANGUAGE) {
            items.push(MenuItem::Separator);
            items.push(item("Pseudo (qps)".into(), crate::i18n::PSEUDO));
        }
        items
    }

    pub(in crate::ui::main_window) fn icon_theme_picker(&self, t: &Theme, _cx: &mut Context<Self>) -> gpui::Div {
        let current = AppState::config(_cx).general.icon_theme.clone();
        let sys = crate::icon_theme::system_theme_cached().map(|s| trf!("System ({theme})", theme = s)).unwrap_or_else(|| tr("System").into());
        let mut opts: Vec<(String, String)> = vec![(crate::icon_theme::BUILTIN.into(), "Captare".into()), (crate::icon_theme::SYSTEM.into(), sys)];
        opts.extend(installed_icon_themes());
        // One strip, like the other switches (Theme just above).
        let mut d = div().flex().flex_wrap().justify_end().max_w_full().p(px(2.0)).gap(px(2.0)).rounded(px(t.radius)).bg(t.bg_alt).border_1().border_color(t.border);
        for (id, label) in opts {
            let sel = id == current;
            d = d.child(
                div()
                    .id(ElementId::Name(format!("it-{id}").into()))
                    .px_3()
                    .py_1()
                    .rounded(px((t.radius - 2.0).max(2.0)))
                    .text_sm()
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .when(sel, |d| d.bg(t.accent).text_color(t.accent_text))
                    .when(!sel, |d| d.hover(|s| s.bg(t.surface_hover)))
                    .child(label)
                    .on_click(move |_, _, cx| {
                        let v = id.clone();
                        crate::icon_theme::set(&v);
                        AppState::update_config(cx, |c| c.general.icon_theme = v);
                        cx.refresh_windows();
                    }),
            );
        }
        d
    }

    /// Edit a row of action buttons: move, remove, add, back to the default ones.
    fn action_list(&self, list: ActionList, title: &'static str, hint: &'static str, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let actions = list.get(AppState::config(cx)).clone();
        let n = actions.len();
        let id = |what: &str, i: usize| ElementId::Name(format!("{list:?}-{what}-{i}").into());
        let mut rows = div().flex().flex_col().gap_0p5();
        for (i, a) in actions.iter().enumerate() {
            let step = |ic: &'static str, tip: &'static str, what: &str, on: bool, to: usize| {
                bare_icon_button(ic, id(what, i), t).tooltip(tooltip_text(tip)).when(!on, |b| b.opacity(0.3)).when(on, |b| b.on_click(move |_, _, cx| list.edit(cx, |l| if i.max(to) < l.len() { l.swap(i, to) })))
            };
            rows = rows.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .rounded(px(t.radius))
                    .bg(with_alpha(t.surface_hover, 0.5))
                    .child(icon(action_icon(a), t.accent, 16.0))
                    .child(div().flex_1().min_w_0().truncate().text_sm().child(crate::i18n::action_label(a)))
                    .child(step("chevron-up", tr("Move Up"), "up", i > 0, i.saturating_sub(1)))
                    .child(step("chevron-down", tr("Move Down"), "down", i + 1 < n, i + 1))
                    .child(bare_icon_button("trash", id("remove", i), t).tooltip(tooltip_text(tr("Remove"))).on_click(move |_, _, cx| {
                        list.edit(cx, |l| if i < l.len() { drop(l.remove(i)) })
                    })),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap_2()
            .py_2()
            .child(div().flex().flex_col().child(div().text_sm().child(title)).child(div().text_xs().text_color(t.text_muted).child(hint)))
            .child(rows)
            .child(
                div()
                    .flex()
                    .gap_2()
                    .when(n < MAX_BUTTONS, |d| d.child(self.choice_picker(ChoiceMenu::AddAction(list), tr("Add Button"), t, cx)))
                    .when(actions != list.defaults(), |d| d.child(button(id("reset", 0), tr("Reset"), ButtonKind::Ghost, t).on_click(move |_, _, cx| list.edit(cx, |l| *l = list.defaults())))),
            )
    }

    pub(in crate::ui::main_window) fn extra_settings(&mut self, t: &Theme, cx: &mut Context<Self>) -> Vec<Rows> {
        let general = AppState::config(cx).general.clone();
        let mut cards: Vec<Rows> = Vec::new();
        cards.push(
            card(Some(tr("Tray Icon")), t)
                .child(row(
                    tr("Icon Style"),
                    Some(tr("Monochrome matches your panel's other icons and follows the desktop theme")),
                    segmented(
                        "tray-style",
                        &[(captare_core::config::TrayIconStyle::Color, tr("Color")), (captare_core::config::TrayIconStyle::Monochrome, tr("Monochrome"))],
                        &general.tray_icon_style,
                        |v, cx| {
                            AppState::get(cx).commands.send(crate::command::Command::SetTrayStyle { style: v });
                        },
                        t,
                    ),
                    t,
                ))
                .child(row(
                    tr("Progress on the Tray Icon"),
                    Some(tr("Show how far uploads are as a small bar on the icon")),
                    self.toggle("tray-progress", general.tray_progress, |c| c.general.tray_progress = !c.general.tray_progress, t),
                    t,
                ))
                .children([tr("Left Click"), tr("Double Click"), tr("Triple Click"), tr("Middle Click")].into_iter().enumerate().map(|(n, label)| {
                    let n = n as u8;
                    let mut g = general.clone();
                    row(label, None, self.choice_picker(ChoiceMenu::TrayClick(n), crate::i18n::action_label(tray_click(&mut g, n)), t, cx), t)
                }))
                .child(row(
                    tr("Recent Items"),
                    Some(tr("The latest captures and uploads in the tray menu")),
                    segmented(
                        "recent",
                        &[(0u32, tr("None")), (5, "5"), (10, "10"), (20, "20")],
                        &general.recent_items,
                        |v, cx| {
                            AppState::update_config(cx, |c| c.general.recent_items = v);
                            crate::menu_model::refresh(cx);
                            cx.refresh_windows();
                        },
                        t,
                    ),
                    t,
                ))
                .when(general.recent_items > 0, |d| {
                    d.child(row(
                        tr("Oldest Recent Item First"),
                        None,
                        switch("recent-order", general.recent_oldest_first, t).on_click(|_, _, cx| {
                            AppState::update_config(cx, |c| c.general.recent_oldest_first = !c.general.recent_oldest_first);
                            crate::menu_model::refresh(cx);
                            cx.refresh_windows();
                        }),
                        t,
                    ))
                })
                .child(block(
                    format!("{} {}", tr("Tray Menu Buttons"), tr("Customize Buttons…")),
                    self.action_list(ActionList::Tray, tr("Tray Menu Buttons"), tr("The big buttons at the top of the tray menu"), t, cx),
                )),
        );
        let bar = AppState::config(cx).actions_toolbar.clone();
        cards.push(
            card(Some(tr("Actions Toolbar")), t)
                .child(row(
                    tr("Show Toolbar"),
                    Some(tr("A small bar on the screen with a button for each action. Files dropped on it are uploaded.")),
                    switch("bar-show", crate::ui::actions_toolbar::is_open(cx), t).on_click(|_, _, cx| {
                        AppState::get(cx).commands.send(Command::run(HotkeyAction::ActionsToolbar));
                    }),
                    t,
                ))
                .child(row(tr("Open at Start"), None, self.toggle("bar-start", bar.open_at_start, |c| c.actions_toolbar.open_at_start = !c.actions_toolbar.open_at_start, t), t))
                .child(row(tr("Stay on Top"), None, self.toggle("bar-top", bar.stay_on_top, |c| c.actions_toolbar.stay_on_top = !c.actions_toolbar.stay_on_top, t), t))
                .child(row(tr("Lock Position"), None, self.toggle("bar-lock", bar.lock_position, |c| c.actions_toolbar.lock_position = !c.actions_toolbar.lock_position, t), t))
                .child(block(tr("Toolbar Buttons"), self.action_list(ActionList::Toolbar, tr("Toolbar Buttons"), tr("A line separates different kinds of actions"), t, cx))),
        );
        if let Some(d) = captare_core::paths::portable_dir() {
            cards.push(card(Some(tr("Portable Copy")), t).child(muted(trf!("This copy keeps everything in {path}. Saved passwords work only on the computer and account they were typed on", path = d.display()), t)));
        } else if crate::portable::possible() {
            cards.push(card(Some(tr("Portable Copy")), t).child(row(
                tr("Make a Portable Copy"),
                Some(tr("A new folder with Captare that keeps its settings, history and captures in itself, for a USB stick. It starts with the default settings; Export Settings takes yours along")),
                button("portable", tr("Choose a Folder…"), ButtonKind::Normal, t).on_click(|_, _, cx| crate::portable::ask(cx)),
                t,
            )));
        }
        cards.push(
            card(Some(tr("Export and Import")), t).child(row(
                tr("Reset Settings"),
                Some(tr("Every setting and hotkey back to its default. Files, history, accounts and folders stay, and the settings used now are saved in a file first")),
                button("reset-cfg", tr("Reset…"), ButtonKind::Danger, t).on_click(|_, _, cx| ask_reset(cx)),
                t,
            )).child(block(
                format!("{} {}", tr("Export Settings…"), tr("Import Settings…")),
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(button("export-cfg", tr("Export Settings…"), ButtonKind::Normal, t).on_click(|_, _, cx| {
                        let cfg = toml::to_string_pretty(AppState::config(cx)).unwrap_or_default();
                        cx.spawn(async move |cx| {
                            let r = cx
                                .background_spawn(async move {
                                    let p = crate::ui::dialogs::save_file_dialog(tr("Export Settings"), "captare-settings.toml", crate::ui::dialogs::TOML_FILTER)?;
                                    if let Some(p) = &p {
                                        captare_core::fsutil::atomic_write(p, cfg.as_bytes(), 0o600)?;
                                    }
                                    anyhow::Ok(p)
                                })
                                .await;
                            cx.update(|cx| match r {
                                Ok(Some(p)) => crate::pipeline::notify_text(tr("Settings exported"), p.display().to_string(), cx),
                                Ok(None) => {}
                                Err(e) => crate::pipeline::error(tr("Cannot export the settings"), &e, cx),
                            });
                        })
                        .detach();
                    }))
                    .child(button("import-cfg", tr("Import Settings…"), ButtonKind::Normal, t).on_click(|_, _, cx| {
                        cx.spawn(async move |cx| {
                            let r = cx
                                .background_spawn(async {
                                    let f = crate::ui::dialogs::open_file_dialog(tr("Import Settings"), false, false, crate::ui::dialogs::TOML_FILTER)?;
                                    let Some(f) = f.into_iter().next() else { return anyhow::Ok(None) };
                                    let meta = std::fs::metadata(&f)?;
                                    anyhow::ensure!(meta.len() < 4 * 1024 * 1024, "{}", tr("The file is too large"));
                                    let text = std::fs::read_to_string(&f)?;
                                    Ok(Some(Config::parse(&text)?))
                                })
                                .await;
                            cx.update(|cx| match r {
                                Ok(Some(mut c)) => {
                                    // Imported files may come from someone else: never let them
                                    // enable programs or redirect stored tokens on their own.
                                    let st = AppState::get(cx);
                                    let notes = c.sanitize_import(&st.config, &|id| st.secrets.has_any_for(id));
                                    let before = AppState::config(cx).clone();
                                    c.load_error = before.load_error.clone();
                                    AppState::update_config(cx, |cfg| *cfg = c);
                                    crate::app::apply_config(&before, cx);
                                    let body = if notes.is_empty() { String::new() } else { trf!("Please review: {notes}", notes = notes.join("; ")) };
                                    crate::pipeline::notify_text(tr("Settings imported"), body, cx);
                                }
                                Ok(None) => {}
                                Err(e) => crate::pipeline::error(tr("Import failed"), &e, cx),
                            });
                        })
                        .detach();
                    }))
                    .child(div().min_w_0().child(muted(tr("Secrets (API keys, tokens) are never exported."), t))),
            )),
        );
        cards
    }
}

/// The colors offered for the accent.
const ACCENTS: [u32; 9] = [0x2563eb, 0x0891b2, 0x16a34a, 0xca8a04, 0xea580c, 0xdc2626, 0xdb2777, 0x7c3aed, 0x64748b];

fn set_accent(a: Option<captare_core::effects::Rgba>, cx: &mut App) {
    AppState::update_config(cx, |c| c.general.accent = a.map_or(captare_core::config::General::default().accent, crate::theme::stored_accent));
    crate::theme::apply(cx);
}

/// Automatic, a few colors, or any other one: typed, or picked from the screen.
fn accent_picker(g: &captare_core::config::General, t: &Theme, window: &mut Window, cx: &mut App) -> gpui::Div {
    use captare_core::effects::Rgba;
    let own = crate::theme::own_accent(g);
    let hex = own.map(|c| format!("#{:02x}{:02x}{:02x}", c.0[0], c.0[1], c.0[2])).unwrap_or_default();
    let (typed, field) = edited_text_field("accent-hex".into(), &hex, "#2563eb".into(), window, cx);
    if let Some(c) = typed.and_then(|s| Rgba::parse(&s)).map(crate::theme::stored_accent)
        && own != Some(c)
    {
        // Not while this is being drawn.
        cx.defer(move |cx| set_accent(Some(c), cx));
    }
    let auto = button("accent-auto", tr("Automatic"), if own.is_none() { ButtonKind::Primary } else { ButtonKind::Normal }, t).on_click(|_, _, cx| set_accent(None, cx));
    let swatches = ACCENTS.map(|c| {
        let c = Rgba([(c >> 16) as u8, (c >> 8) as u8, c as u8, 255]);
        let on = own == Some(c);
        crate::ui::widgets::color_swatch(ElementId::Name(format!("accent-{:?}", c.0).into()), crate::theme::from_core(c), 22.0, on, if on { t.text } else { t.border }).on_click(move |_, _, cx| set_accent(Some(c), cx))
    });
    let pick = crate::ui::widgets::icon_button("color", tr("Pick from Screen"), t).on_click(|_, _, cx| {
        cx.spawn(async move |cx| {
            if let Some(c) = crate::ui::tools::pick_screen_color(cx).await {
                cx.update(|cx| set_accent(Some(Rgba(c)), cx));
            }
        })
        .detach();
    });
    div().flex().flex_wrap().items_center().justify_end().gap_2().child(auto).children(swatches).child(div().w(px(100.0)).child(field)).child(pick)
}

/// Ask, then put every setting back to its default (see [`Config::reset`]).
fn ask_reset(cx: &mut App) {
    cx.spawn(async move |cx| {
        let answer = crate::ui::confirm::ask(
            crate::ui::confirm::Confirm {
                title: tr("Reset Settings").into(),
                heading: tr("Put every setting and hotkey back to its default?").into(),
                warning: Vec::new(),
                // Not among the details: those are cut at the window's edge.
                message: format!(
                    "{}\n\n{}",
                    tr("The settings used now are saved in a file first; Import Settings brings them back."),
                    tr("These stay: your files, History, accounts and destinations, folders, effect presets, custom actions, copy formats, watch folders, archives and backups.")
                ),
                details: Vec::new(),
                changes: Vec::new(),
                confirm: tr("Reset Settings").into(),
                cancel: tr("Cancel").into(),
                danger: true,
                checkbox: None,
                type_to_confirm: None,
            },
            cx,
        )
        .await;
        if !answer.confirmed {
            return log::info!("settings not reset: cancelled");
        }
        let r = cx.update(|cx| {
            // What was typed just now belongs in the copy.
            crate::ui::main_window::flush_edits(cx);
            let before = AppState::config(cx).clone();
            let copy = save_copy(&before, &captare_core::paths::config_dir())?;
            let after = before.reset();
            AppState::update_config(cx, |c| *c = after);
            crate::app::apply_config(&before, cx);
            log::info!("settings reset; the earlier ones are in {}", copy.display());
            anyhow::Ok(copy)
        });
        cx.update(|cx| match r {
            Ok(copy) => {
                let show = vec![(Command::RevealPath { path: copy.clone() }, tr("Show in Folder"))];
                crate::pipeline::notify(tr("Settings reset"), trf!("The earlier settings are in {path}", path = copy.display()), None, show, cx)
            }
            // Nothing was changed: the copy comes first.
            Err(e) => crate::pipeline::error(tr("The settings were not reset"), &e, cx),
        });
    })
    .detach();
}

/// Write `c` to a new file in `dir`, readable by the user only, and make sure it reads back
/// as the same.
fn save_copy(c: &Config, dir: &std::path::Path) -> anyhow::Result<std::path::PathBuf> {
    let text = toml::to_string_pretty(c)?;
    let path = dir.join(captare_core::naming::expand("captare-settings-%y-%mo-%d-%h%mi%s.toml", &Default::default()));
    anyhow::ensure!(!path.exists(), "{} is there already", path.display());
    captare_core::fsutil::ensure_private_dir(dir)?;
    captare_core::fsutil::atomic_write(&path, text.as_bytes(), 0o600)?;
    anyhow::ensure!(std::fs::read_to_string(&path)? == text && Config::parse(&text)? == Config { load_error: None, ..c.clone() }, "{} can't be read back", path.display());
    Ok(path)
}

/// The browser extension: on and off, and how to add it.
fn browser_settings(on: bool, t: &Theme) -> Rows {
    card(Some(tr("Browser")), t)
        .child(row(
            tr("Browser Extension"),
            Some(tr("\"Upload with Captare\" in the right-click menu of Chrome, Edge, Brave, Vivaldi, Opera, Chromium and Firefox: for pictures, videos, links and text")),
            switch("browser-extension", on, t).on_click(move |_, _, cx| {
                cx.spawn(async move |cx| {
                    let r = cx.background_spawn(async move { crate::browser::set(!on) }).await;
                    cx.update(|cx| match r {
                        Ok(()) => {
                            AppState::update_config(cx, |c| c.general.browser_extension = !on);
                            cx.refresh_windows();
                        }
                        Err(e) => crate::pipeline::error(tr("Cannot set up the browser extension"), &e, cx),
                    });
                })
                .detach();
            }),
            t,
        ))
        .when(on, |c| {
            c.child(row(
                tr("Add It to the Browser"),
                Some(tr("On the browser's extensions page, turn on Developer Mode, choose Load Unpacked and pick this folder. Firefox: about:debugging > This Firefox > Load Temporary Add-on, until Firefox is closed")),
                icon_text_button("browser-folder", "folder", tr("Open Folder"), ButtonKind::Normal, t)
                    .on_click(|_, _, cx| AppState::get(cx).commands.send(Command::OpenPath { path: crate::browser::folder() })),
                t,
            ))
        })
}

/// ShareX's Integration settings: Explorer's right-click menu, Send To, `.sxcu` files.
fn shell_settings(t: &Theme) -> Rows {
    use crate::i18n::n_;
    use captare_capture::shell::Integration as I;
    let rows: [(I, &'static str, &'static str, &'static str); 3] = [
        (I::ContextMenu, "shell-menu", n_("Show in Explorer's Right-Click Menu"), n_("\"Upload with Captare\" on files, \"Edit with Captare\" on pictures (Windows 11: under Show more options)")),
        (I::SendTo, "shell-sendto", n_("Show in the Send To Menu"), n_("Uploads the files sent to Captare")),
        (I::Sxcu, "shell-sxcu", n_("Open Custom Uploader Files (.sxcu)"), n_("Double-clicking a ShareX custom uploader file adds it to Captare")),
    ];
    let mut c = card(Some(tr("Windows Integration")), t);
    for (which, id, label, help) in rows {
        let on = crate::shell_integration::is_on(which);
        c = c.child(row(tr(label), Some(tr(help)), switch(ElementId::Name(id.into()), on, t).on_click(move |_, _, cx| crate::shell_integration::set(which, !on, cx)), t));
    }
    c
}

/// "System (Deutsch)" for `system`, else the language's own name.
fn language_choice_label(setting: &str) -> String {
    let native = |code: &str| crate::i18n::language(code).map_or("Pseudo (qps)", |l| l.native);
    if setting.trim().is_empty() || setting.eq_ignore_ascii_case(crate::i18n::SYSTEM) {
        let detected = crate::i18n::system_language().unwrap_or("en");
        trf!("System ({language})", language = native(detected))
    } else {
        native(crate::i18n::resolve(setting)).to_string()
    }
}

/// Capture backends offered on this session (what the desktop can actually use), plus the
/// configured one so it stays visible.
fn capture_backend_choices(current: CaptureBackend) -> Vec<(CaptureBackend, &'static str)> {
    let label = |b: CaptureBackend| -> &'static str {
        match b {
            CaptureBackend::Auto => tr("Auto"),
            CaptureBackend::Kwin => "KWin",
            CaptureBackend::Gnome => "GNOME",
            CaptureBackend::WlrScreencopy => "wlroots",
            CaptureBackend::ExtImageCopy => "ext-image-copy",
            CaptureBackend::Portal => "Portal",
            CaptureBackend::X11 => "X11",
        }
    };
    #[cfg(target_os = "linux")]
    let mut list = captare_capture::relevant_backends();
    #[cfg(not(target_os = "linux"))]
    let mut list = vec![CaptureBackend::Auto];
    if !list.contains(&current) {
        list.push(current);
    }
    list.into_iter().map(|b| (b, label(b))).collect()
}

/// Installed file managers (id, label) and the system default's label, read once and
/// again when `refresh` (the drop-down opens).
#[cfg(target_os = "linux")]
fn file_managers(refresh: bool) -> (Vec<(String, String)>, Option<String>) {
    type Found = (Vec<(String, String)>, Option<String>);
    static CACHE: std::sync::Mutex<Option<Found>> = std::sync::Mutex::new(None);
    let mut g = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if refresh || g.is_none() {
        use captare_capture::file_manager as fm;
        *g = Some((fm::installed().into_iter().map(|f| (f.id.clone(), f.label())).collect(), fm::system_default().map(|f| f.label())));
    }
    g.clone().unwrap_or_default()
}

#[cfg(not(target_os = "linux"))]
fn file_managers(_refresh: bool) -> (Vec<(String, String)>, Option<String>) {
    (Vec::new(), None)
}

/// "System Default (Dolphin)", or the picked file manager's name (its id when it is no
/// longer installed).
fn file_manager_label(id: &str) -> String {
    let (list, default) = file_managers(false);
    if id.is_empty() {
        return match default {
            Some(d) => trf!("System Default ({name})", name = d).to_string(),
            None => tr("System Default").to_string(),
        };
    }
    list.into_iter().find(|(i, _)| i == id).map(|(_, l)| l).unwrap_or_else(|| id.trim_end_matches(".desktop").to_string())
}

/// The groups of cards on the Settings page, by their (English) titles.
const SECTIONS: [(&str, &[&str]); 4] = [
    (crate::i18n::n_("General"), &[crate::i18n::n_("General"), crate::i18n::n_("Updates"), crate::i18n::n_("Tray Icon"), crate::i18n::n_("Actions Toolbar"), crate::i18n::n_("Windows Integration"), crate::i18n::n_("Browser"), crate::i18n::n_("Files"), crate::i18n::n_("Debug Log")]),
    (crate::i18n::n_("Capture"), &[crate::i18n::n_("Capture")]),
    (crate::i18n::n_("Uploads"), &[crate::i18n::n_("Uploads & Privacy")]),
    (crate::i18n::n_("History & Storage"), &[crate::i18n::n_("History"), crate::i18n::n_("Archive"), crate::i18n::n_("Backup"), crate::i18n::n_("Export and Import")]),
];

/// The section a card (by its shown title) is in; General for any not listed.
fn section_of(title: &str) -> &'static str {
    SECTIONS.iter().find(|(_, cards)| cards.iter().any(|c| tr(c) == title)).map_or(SECTIONS[0].0, |(s, _)| s)
}

/// Most buttons in a row of them: more than the tray menu's header or a bar has room for.
const MAX_BUTTONS: usize = 16;

impl ActionList {
    fn get(self, c: &Config) -> &Vec<HotkeyAction> {
        match self {
            ActionList::Tray => &c.general.tray_buttons,
            ActionList::Toolbar => &c.actions_toolbar.actions,
        }
    }

    fn defaults(self) -> Vec<HotkeyAction> {
        match self {
            ActionList::Tray => captare_core::config::General::default_tray_buttons(),
            ActionList::Toolbar => captare_core::config::ActionsToolbar::default_actions(),
        }
    }

    fn edit(self, cx: &mut App, f: impl FnOnce(&mut Vec<HotkeyAction>)) {
        AppState::update_config(cx, |c| {
            f(match self {
                ActionList::Tray => &mut c.general.tray_buttons,
                ActionList::Toolbar => &mut c.actions_toolbar.actions,
            })
        });
        cx.refresh_windows();
    }
}

/// The action of a click on the tray icon ([`ChoiceMenu::TrayClick`]).
fn tray_click(g: &mut captare_core::config::General, n: u8) -> &mut HotkeyAction {
    match n {
        0 => &mut g.tray_click_action,
        1 => &mut g.tray_double_click_action,
        2 => &mut g.tray_triple_click_action,
        _ => &mut g.tray_middle_click_action,
    }
}

fn workflow_names(cx: &App) -> Vec<String> {
    AppState::config(cx).workflows.iter().filter(|w| w.enabled).map(|w| w.name.clone()).collect()
}

#[cfg(test)]
mod lookup_cache_tests {
    use super::cached;
    use std::cell::Cell;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    #[test]
    fn slow_lookups_are_reused_for_a_while() {
        let cache = Mutex::new(None);
        let calls = Cell::new(0);
        let look = || {
            calls.set(calls.get() + 1);
            calls.get()
        };
        assert_eq!(cached(&cache, look), 1);
        assert_eq!(cached(&cache, look), 1, "a second frame reuses the answer");
        // Ten seconds on, it is looked up again.
        let Some(old) = Instant::now().checked_sub(Duration::from_secs(11)) else { return };
        cache.lock().unwrap().as_mut().unwrap().0 = old;
        assert_eq!(cached(&cache, look), 2);
    }

    #[test]
    fn the_settings_are_kept_before_a_reset() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = super::Config::default();
        c.output.jpeg_quality = 61;
        let copy = super::save_copy(&c, dir.path()).unwrap();
        assert_eq!(super::Config::parse(&std::fs::read_to_string(&copy).unwrap()).unwrap(), c);
        // Never over an earlier copy.
        if super::save_copy(&c, dir.path()).is_ok() {
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
        }
    }

    #[test]
    fn an_accent_is_never_taken_for_the_desktops() {
        let mut g = captare_core::config::General::default();
        assert_eq!(crate::theme::own_accent(&g), None);
        g.accent = crate::theme::stored_accent(g.accent);
        assert!(crate::theme::own_accent(&g).is_some());
        // Never see-through.
        assert_eq!(crate::theme::stored_accent(captare_core::effects::Rgba([1, 2, 3, 4])).0, [1, 2, 3, 255]);
    }
}
