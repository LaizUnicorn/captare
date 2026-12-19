//! Application settings page.

use super::setting_rows::{self, Query, Rows, block, card, row, segmented};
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

/// Whether Tesseract is installed (see [`cached`]).
fn tesseract_installed() -> bool {
    static CACHE: LookupCache<bool> = Mutex::new(None);
    cached(&CACHE, captare_tools::ocr::is_available)
}

/// The installed icon themes (see [`cached`]).
fn installed_icon_themes() -> Vec<(String, String)> {
    static CACHE: LookupCache<Vec<(String, String)>> = Mutex::new(None);
    cached(&CACHE, crate::icon_theme::installed)
}

/// The video encoders offered here (each system has its own).
fn encoders() -> Vec<(VideoEncoder, &'static str)> {
    let mut v = vec![(VideoEncoder::Auto, tr("Auto")), (VideoEncoder::Software, tr("Software"))];
    #[cfg(windows)]
    v.extend([(VideoEncoder::Nvenc, "NVIDIA"), (VideoEncoder::Amf, "AMD"), (VideoEncoder::Qsv, "Intel")]);
    #[cfg(target_os = "linux")]
    v.extend([(VideoEncoder::Vaapi, "VA-API"), (VideoEncoder::Nvenc, "NVENC")]);
    v
}

impl MainWindow {
    pub(in crate::ui::main_window) fn page_settings(&mut self, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        // Copy only the sections shown here; the closures below need `cx` mutably.
        let (general, capture, region, recording, upload, ocr, history) = {
            let c = AppState::config(cx);
            (c.general.clone(), c.capture.clone(), c.region.clone(), c.recording.clone(), c.upload.clone(), c.ocr.clone(), c.history.clone())
        };
        let ocr_languages = ocr.languages.clone();
        let scrolling = AppState::config(cx).scrolling.clone();
        let update_time_ok = crate::updater::parse_check_time(&general.update_check_time).is_some();
        let update_time = self.bound_text("update-time", general.update_check_time.clone(), "00:00", |c, v| c.general.update_check_time = v.trim().to_string(), window, cx);
        let ent = cx.entity();
        let refresh = move |cx: &mut App| ent.update(cx, |_, cx| cx.notify());
        let r1 = refresh.clone();
        let r2 = refresh.clone();
        let r3 = refresh.clone();
        let r4 = refresh.clone();
        let r5 = refresh.clone();
        let r6 = refresh.clone();
        let r7 = refresh.clone();
        let r8 = refresh.clone();
        let r9 = refresh.clone();
        let r10 = refresh.clone();
        let r11 = refresh.clone();
        let langs = self.bound_text("ocr-langs", ocr_languages, "eng", |c, v| c.ocr.languages = v, window, cx);
        let proxy = self.bound_text(
            "proxy",
            upload.proxy.clone().unwrap_or_default(),
            "http://127.0.0.1:8080",
            |c, v| c.upload.proxy = (!v.trim().is_empty()).then(|| v.trim().to_string()),
            window,
            cx,
        );
        let rec_dir = self.bound_text(
            "rec-dir",
            recording.output_dir.display().to_string(),
            "~/Videos/Captare",
            |c, v| {
                // Empty: back to the default folder (never the working directory).
                c.recording.output_dir = if v.trim().is_empty() { captare_core::paths::default_recordings_dir() } else { captare_core::fsutil::expand_home(v.trim()) }
            },
            window,
            cx,
        );
        // Busy (being created, or capturing): "Starting…"; none after a failure.
        let backend_name = match AppState::get(cx).capturer.try_lock() {
            Ok(g) => g.as_ref().map(|c| pretty_backend(c.backend_name())).unwrap_or_else(|| tr("Not available").into()),
            Err(_) => tr("Starting…").into(),
        };
        let proxy_error = upload.proxy.as_deref().and_then(|p| ureq::Proxy::new(p).err()).map(|e| trf!("Invalid proxy: {error}", error = e));
        let langs_ok = captare_tools::ocr::valid_languages(&ocr.languages);
        let autostart_on = crate::ui::autostart::is_enabled().unwrap_or(general.autostart);
        let notif_fold = fold("set-notif", general.show_notifications, window, cx);
        let updates_fold = fold("set-updates", general.check_updates, window, cx);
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
                            let appearance = cx.window_appearance();
                            let st = AppState::config(cx).general.clone();
                            let def = captare_core::config::General::default().accent;
                            cx.set_global(Theme::detect(st.theme, appearance, (st.accent != def).then(|| crate::theme::from_core(st.accent))));
                            cx.refresh_windows();
                        },
                        t,
                    ),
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
                    switch("autostart", autostart_on, t).on_click(move |_, _, cx| {
                        let on = !crate::ui::autostart::is_enabled().unwrap_or(AppState::config(cx).general.autostart);
                        // Off the UI thread: in a Flatpak this asks the desktop, which may
                        // show a dialog.
                        cx.spawn(async move |cx| {
                            let r = cx.background_spawn(async move { crate::ui::autostart::set(on) }).await;
                            cx.update(|cx| {
                                match r {
                                    Ok(()) => AppState::update_config(cx, |c| c.general.autostart = on),
                                    Err(e) => crate::pipeline::error(tr("Autostart"), &e, cx),
                                }
                                cx.refresh_windows();
                            });
                        })
                        .detach();
                    }),
                    t,
                ))
                .when_some(autostart_on.then(crate::ui::autostart::wm_startup_here).flatten(), |d, (desktop, file, line)| {
                    d.child(div().text_xs().text_color(t.text_muted).child(trf!("{desktop} doesn't run autostart entries by itself. Add this to {file}:", desktop, file)))
                        .child(div().pb_2().child(crate::ui::dialogs::code_block("autostart-line", line, t)))
                })
                .child(row(tr("Notifications"), Some(tr("Desktop notifications after captures, uploads and errors")), self.toggle("notif", general.show_notifications, |c| c.general.show_notifications = !c.general.show_notifications, t), t))
                .when(captare_capture::notify::cached_available() == Some(false), |d| {
                    d.child(div().pb_2().text_xs().text_color(t.warning).child(tr("No notification server is running, so notifications can't be shown; errors open in a window instead. Install one (dunst, mako or swaync) if your desktop has none.")))
                })
                .group(notif_fold, true, |g| self.notification_settings(g, t, window, cx))
                .child(row(tr("Sounds"), Some(tr("Play a sound when a capture or upload finishes")), self.toggle("sounds", general.play_sounds, |c| c.general.play_sounds = !c.general.play_sounds, t), t))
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
                            .when(crate::render::can_restart(), |d| d.child(button("render-restart", tr("Restart Now"), ButtonKind::Normal, t).on_click(|_, _, cx| crate::render::restart(cx)))),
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
                    d.child(row(
                        tr("Keep Log Files"),
                        Some(tr("Older logs and crash reports are deleted")),
                        segmented(
                            "log-days",
                            &[(7u32, tr("1 Week")), (14, tr("2 Weeks")), (30, tr("30 Days")), (90, tr("90 Days"))],
                            &logging.keep_days,
                            |v, cx| {
                                AppState::update_config(cx, |c| c.logging.keep_days = v);
                                cx.refresh_windows();
                            },
                            t,
                        ),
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
                    tr("Window Decorations"),
                    Some(tr("Include the title bar when capturing windows")),
                    self.toggle("deco", capture.window_decorations, |c| c.capture.window_decorations = !c.capture.window_decorations, t),
                    t,
                ))
                .child(row(
                    tr("Window Shadow"),
                    Some(tr("Include the window's drop shadow in window captures (KDE Plasma)")),
                    self.toggle("shadow", capture.window_shadow, |c| c.capture.window_shadow = !c.capture.window_shadow, t),
                    t,
                ))
                .child(row(
                    tr("Shutter Sound"),
                    Some(tr("Play a camera sound after each capture (when Sounds is on)")),
                    self.toggle("shutter", capture.play_shutter_sound, |c| c.capture.play_shutter_sound = !c.capture.play_shutter_sound, t),
                    t,
                ))
                .child(row(
                    tr("Capture Animation"),
                    Some(tr("Briefly flash what was captured (full screen, monitor and window captures)")),
                    self.toggle("capture-anim", capture.capture_animation, |c| c.capture.capture_animation = !c.capture.capture_animation, t),
                    t,
                ))
                .child(row(tr("Crosshair"), None, self.toggle("cross", region.show_crosshair, |c| c.region.show_crosshair = !c.region.show_crosshair, t), t))
                .child(row(
                    tr("Magnifier Shape"),
                    None,
                    segmented(
                        "magshape",
                        &[(MagnifierShape::Square, tr("Square")), (MagnifierShape::Circle, tr("Circle"))],
                        &region.magnifier_shape,
                        move |v, cx| {
                            AppState::update_config(cx, |c| c.region.magnifier_shape = v);
                            cx.refresh_windows();
                        },
                        t,
                    ),
                    t,
                ))
                .child(row(
                    tr("Magnifier Grid"),
                    Some(tr("Thin lines between the magnified pixels, as in ShareX. Off: the pixels touch, as on the outer edge of the round magnifier")),
                    self.toggle("maggrid", region.magnifier_grid, |c| c.region.magnifier_grid = !c.region.magnifier_grid, t),
                    t,
                ))
                .child(row(
                    tr("Magnifier Zoom"),
                    None,
                    segmented(
                        "magzoom",
                        &[(6u32, "6×"), (8, "8×"), (10, "10×"), (14, "14×"), (20, "20×")],
                        &region.magnifier_zoom,
                        move |v, cx| {
                            AppState::update_config(cx, |c| c.region.magnifier_zoom = v);
                            cx.refresh_windows();
                        },
                        t,
                    ),
                    t,
                ))
                .child(row(tr("Selection Info"), None, self.toggle("info", region.show_info, |c| c.region.show_info = !c.region.show_info, t), t))
                .child(row(
                    tr("Annotation Toolbar"),
                    Some(tr("Show drawing tools while selecting a region")),
                    self.toggle("annot-toolbar", region.annotation_toolbar, |c| c.region.annotation_toolbar = !c.region.annotation_toolbar, t),
                    t,
                ))
                .child(row(
                    tr("Multiple Regions"),
                    Some(tr("Hold Ctrl to add regions; they are combined")),
                    self.toggle("multi", region.multi_region, |c| c.region.multi_region = !c.region.multi_region, t),
                    t,
                ))
                .child(row(tr("Preset Sizes"), Some(tr("Hold Alt while selecting a region to snap to the nearest of these sizes (in pixels)")), snap_chips(&region.snap_sizes, t), t))
                .child(row(
                    tr("Capture on Mouse Release"),
                    Some(tr("Only when the annotation toolbar and the quick action toolbar are off")),
                    self.toggle("release", region.confirm_on_release, |c| c.region.confirm_on_release = !c.region.confirm_on_release, t),
                    t,
                )),
        );
        cards.push(self.scrolling_settings(&scrolling, t, window, cx));
        cards.push(
            card(Some(tr("Screen Recording")), t)
                .child(row(
                    tr("Video Format"),
                    None,
                    segmented(
                        "vf",
                        &[(VideoFormat::Mp4, "MP4"), (VideoFormat::Webm, "WebM"), (VideoFormat::Mkv, "MKV")],
                        &recording.format,
                        move |v, cx| {
                            AppState::update_config(cx, |c| c.recording.format = v);
                            r3(cx);
                        },
                        t,
                    ),
                    t,
                ))
                .child(row(
                    tr("Animated Format"),
                    None,
                    segmented(
                        "gf",
                        &[(VideoFormat::Gif, "GIF"), (VideoFormat::Webp, "WebP"), (VideoFormat::Apng, "APNG")],
                        &recording.gif_format,
                        move |v, cx| {
                            AppState::update_config(cx, |c| c.recording.gif_format = v);
                            r4(cx);
                        },
                        t,
                    ),
                    t,
                ))
                .child(row(
                    tr("Encoder"),
                    None,
                    segmented(
                        "enc",
                        &encoders(),
                        &recording.encoder,
                        move |v, cx| {
                            AppState::update_config(cx, |c| c.recording.encoder = v);
                            crate::ui::recording::warm_up(cx);
                            r5(cx);
                        },
                        t,
                    ),
                    t,
                ))
                .child(row(
                    tr("Video Codec"),
                    Some(tr("H.265 makes smaller files; some players and sites cannot play it")),
                    segmented(
                        "codec",
                        &[(VideoCodec::H264, "H.264"), (VideoCodec::Hevc, "H.265")],
                        &recording.codec,
                        |v, cx| {
                            AppState::update_config(cx, |c| c.recording.codec = v);
                            crate::ui::recording::warm_up(cx);
                            cx.refresh_windows();
                        },
                        t,
                    ),
                    t,
                ))
                .child(row(
                    tr("Quality"),
                    Some(tr("Lower is better and makes bigger files (0-51, 23 by default)")),
                    stepper("rq", recording.quality.to_string(), 36.0, false, t, cx, |_, d, shift, cx| {
                        AppState::update_config(cx, |c| c.recording.quality = (c.recording.quality as i64 + d * if shift { 5 } else { 1 }).clamp(0, 51) as u32);
                        cx.notify();
                    }),
                    t,
                ))
                .child(row(
                    tr("Frame Rate"),
                    None,
                    segmented(
                        "fps",
                        &[(15u32, "15"), (24, "24"), (30, "30"), (60, "60")],
                        &recording.fps,
                        move |v, cx| {
                            AppState::update_config(cx, |c| c.recording.fps = v);
                            r6(cx);
                        },
                        t,
                    ),
                    t,
                ))
                .child(row(
                    tr("Animated Frame Rate"),
                    None,
                    segmented(
                        "gfps",
                        &[(10u32, "10"), (15, "15"), (20, "20"), (25, "25"), (30, "30")],
                        &recording.gif_fps,
                        |v, cx| {
                            AppState::update_config(cx, |c| c.recording.gif_fps = v);
                            cx.refresh_windows();
                        },
                        t,
                    ),
                    t,
                ))
                .child(row(
                    tr("Countdown"),
                    Some(tr("Seconds before recording starts; the bar can cancel it")),
                    stepper("rcount", if recording.countdown == 0 { tr("Off").to_string() } else { format!("{} s", recording.countdown) }, 44.0, false, t, cx, |_, d, _, cx| {
                        AppState::update_config(cx, |c| c.recording.countdown = (c.recording.countdown as i64 + d).clamp(0, 30) as u32);
                        cx.notify();
                    }),
                    t,
                ))
                .child(row(
                    tr("Time Limit"),
                    Some(tr("Stop and save after this long; the bar counts down")),
                    stepper(
                        "rlimit",
                        if recording.max_duration == 0 { tr("Off").to_string() } else { format!("{}:{:02}", recording.max_duration / 60, recording.max_duration % 60) },
                        52.0,
                        false,
                        t,
                        cx,
                        |_, d, shift, cx| {
                            AppState::update_config(cx, |c| c.recording.max_duration = (c.recording.max_duration as i64 + d * if shift { 60 } else { 5 }).clamp(0, 6 * 3600) as u32);
                            cx.notify();
                        },
                    ),
                    t,
                ))
                .child(row(
                    tr("System Audio"),
                    Some(tr("Videos only: GIF, WebP and APNG have no sound")),
                    self.toggle("sysaudio", recording.system_audio(), |c| c.recording.set_sources(!c.recording.system_audio(), c.recording.microphone()), t),
                    t,
                ))
                .child(row(
                    tr("Microphone"),
                    Some(tr("Videos only: GIF, WebP and APNG have no sound")),
                    self.toggle("mic", recording.microphone(), |c| c.recording.set_sources(c.recording.system_audio(), !c.recording.microphone()), t),
                    t,
                ))
                .child(row(tr("Show Cursor"), None, self.toggle("rcursor", recording.show_cursor, |c| c.recording.show_cursor = !c.recording.show_cursor, t), t))
                .child(row(
                    tr("Save Recordings To"),
                    None,
                    div().flex().items_center().gap_2().w(px(460.0)).max_w_full().child(div().flex_1().min_w_0().child(rec_dir)).child(
                        button("rec-dir-browse", tr("Browse…"), ButtonKind::Normal, t).on_click(|_, _, cx| {
                            cx.spawn(async move |cx| {
                                let r = cx.background_spawn(async { crate::ui::dialogs::open_file_dialog(tr("Save Recordings To"), false, true, &[]) }).await;
                                match r {
                                    Ok(dirs) => {
                                        if let Some(d) = dirs.into_iter().next() {
                                            cx.update(|cx| {
                                                AppState::update_config(cx, |c| c.recording.output_dir = d);
                                                cx.refresh_windows();
                                            });
                                        }
                                    }
                                    Err(e) => cx.update(|cx| crate::pipeline::error(tr("File dialog failed"), &e, cx)),
                                }
                            })
                            .detach();
                        }),
                    ),
                    t,
                )),
        );
        cards.push(
            card(Some(tr("Uploads & Privacy")), t)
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
                    tr("Random File Names"),
                    Some(tr("Do not reveal local file names to hosts")),
                    self.toggle("rnd", upload.random_file_name, |c| c.upload.random_file_name = !c.upload.random_file_name, t),
                    t,
                ))
                .child(row(
                    tr("Shorten Copied Links"),
                    Some(tr("Uploading a URL from the clipboard shortens it")),
                    self.toggle("shorten", upload.shorten_clipboard_urls, |c| c.upload.shorten_clipboard_urls = !c.upload.shorten_clipboard_urls, t),
                    t,
                ))
                .child(row(
                    tr("Upload Clipboard Text as File"),
                    Some(tr("Send copied text to the file destination as a .txt file instead of the text destination")),
                    self.toggle("text-file", upload.clipboard_text_as_file, |c| c.upload.clipboard_text_as_file = !c.upload.clipboard_text_as_file, t),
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
                    Some(tr("Try again after a short pause before reporting a failure")),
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
                    tr("Show File Type"),
                    Some(tr("Mark thumbnails with their file type, such as PNG or MP4, as a faint watermark")),
                    self.toggle("show-file-type", history.show_file_type, |c| c.history.show_file_type = !c.history.show_file_type, t),
                    t,
                ))
                .child(row(
                    tr("Maximum Entries"),
                    Some(tr("The oldest entries are removed beyond this")),
                    segmented(
                        "hist-max",
                        &[(1_000u32, "1,000"), (5_000, "5,000"), (10_000, "10,000"), (50_000, "50,000")],
                        &history.max_entries,
                        move |v, cx| {
                            AppState::update_config(cx, |c| c.history.max_entries = v);
                            r10(cx);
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
        cards.push(
            card(Some(tr("Text Recognition")), t)
                .when(!windows_ocr_languages().is_empty(), |d| d.children(ocr_engine_rows(&ocr, t)))
                .when(captare_tools::ocr::resolve(ocr.engine) == captare_core::config::OcrEngine::Tesseract, |d| d.child(row(
                    tr("OCR Languages"),
                    Some(if !tesseract_installed() {
                        tr("Tesseract is not installed")
                    } else if langs_ok {
                        tr("Tesseract language codes joined with +, e.g. eng+deu")
                    } else {
                        tr("Invalid: use lowercase codes joined with +, e.g. eng+deu")
                    }),
                    div().w(px(300.0)).max_w_full().child(langs),
                    t,
                )))
                .child(row(
                    tr("Copy Text to Clipboard"),
                    None,
                    self.toggle("ocr-copy", ocr.copy_to_clipboard, |c| c.ocr.copy_to_clipboard = !c.ocr.copy_to_clipboard, t),
                    t,
                ))
                .child(row(
                    tr("Show Result Window"),
                    Some(tr("Shows the text to review, copy or search")),
                    self.toggle("ocr-window", ocr.show_result_window, |c| c.ocr.show_result_window = !c.ocr.show_result_window, t),
                    t,
                ))
                .child(row(
                    tr("Single Line"),
                    Some(tr("Read the selection as one line of text")),
                    self.toggle("ocr-single", ocr.single_line, |c| c.ocr.single_line = !c.ocr.single_line, t),
                    t,
                )),
        );
        cards.extend(self.extra_settings(t, window, cx));
        if captare_capture::shell::supported() {
            cards.push(shell_settings(t));
        }
        cards.push(
            card(Some(tr("Files")), t).child(block(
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
                div().flex().items_center().gap_2().child(icon("search", t.text_muted, 16.0)).child(div().flex_1().min_w_0().child(field)).child(search_help("settings-search-help", &search, t)).when(searching, |d| {
                    d.child(icon_button("close", tr("Clear"), t).on_click(move |_, _, cx| state.update(cx, |s, cx| s.emplace("", cx))))
                }),
            )
            .child(sections)
            .children(shown)
            .children(elsewhere)
            .when(none, |d| d.child(muted(search_problem(&search).unwrap_or_else(|| tr("No settings match your search.").into()), t)))
    }

    /// Matching settings that live on other pages, with a button to go there.
    fn settings_elsewhere(&self, search: &str, t: &Theme, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let plain = |s: &'static str| s.trim_end_matches('…');
        let pages: [(Page, &str, Vec<&str>); 6] = [
            (Page::Tasks, tr("After Capture"), vec![plain(tr("Screenshots Folder…")), tr("File Naming"), tr("Organize Folders"), tr("Subfolder"), tr("File Name"), tr("Format"), tr("Add Image Effects"), tr("Beautify Image")]),
            (Page::AfterUpload, tr("After Upload"), vec![tr("URL Shortener"), tr("Share URL"), tr("Link Format"), tr("Notification Text"), tr("Rewrite Links Matching"), tr("Force HTTPS"), tr("Shorten Long Links"), tr("Your Copy Formats")]),
            (Page::Workflows, plain(tr("Hotkey Settings…")), vec![tr("Global Shortcuts"), tr("Workflows")]),
            (Page::Destinations, plain(tr("Destination Settings…")), vec![tr("Destinations"), tr("Cloud Accounts"), tr("URL Shorteners")]),
            (Page::CustomUploaders, plain(tr("Custom Uploaders…")), vec![tr("Import .sxcu…")]),
            (Page::Effects, plain(tr("Image Effects…")), vec![]),
        ];
        let mut q = Query::new(search);
        let hit = |q: &Query, page: &str, items: &[&str]| q.matches(page) || items.iter().any(|i| q.matches(&format!("{page}\n{i}")));
        q.anywhere = !pages.iter().any(|(_, name, items)| hit(&q, name, items));
        let mut found = pages.into_iter().filter(|(_, name, items)| hit(&q, name, items)).peekable();
        found.peek()?;
        Some(crate::ui::widgets::card(Some(tr("On Other Pages")), t).children(found.map(|(page, name, items)| {
            let which: Vec<&str> = items.into_iter().filter(|i| q.matches(&format!("{name}\n{i}"))).collect();
            crate::ui::widgets::row(
                name.to_string(),
                (!which.is_empty()).then(|| which.join(" · ")).as_deref(),
                button(ElementId::Name(format!("set-go-{page:?}").into()), tr("Open"), ButtonKind::Normal, t).on_click(cx.listener(move |mw, _, _, cx| mw.go(page, cx))),
                t,
            )
        })))
    }

    fn scrolling_settings(&self, s: &captare_core::config::ScrollingSettings, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Rows {
        let auto_ok = captare_capture::can_auto_scroll();
        let auto = fold("set-scroll", s.auto_scroll && auto_ok, window, cx);
        card(Some(tr("Scrolling Capture")), t).child(row(
            tr("Scroll Automatically"),
            Some(if auto_ok { tr("Captare scrolls the area; off: you scroll it and the capture follows") } else { tr("Not available on this system: you scroll the area and the capture follows") }),
            self.toggle("sc-auto", s.auto_scroll, |c| c.scrolling.auto_scroll = !c.scrolling.auto_scroll, t),
            t,
        ))
        .group(auto, false, |g| {
            g
                .child(row(tr("Start at the Top"), None, self.toggle("sc-top", s.scroll_to_top, |c| c.scrolling.scroll_to_top = !c.scrolling.scroll_to_top, t), t))
                .child(row(
                    tr("Scroll Amount"),
                    Some(tr("Mouse wheel steps between frames")),
                    stepper("sc-amount", s.scroll_amount.to_string(), 36.0, false, t, cx, |_, d, _, cx| {
                        AppState::update_config(cx, |c| c.scrolling.scroll_amount = (c.scrolling.scroll_amount as i64 + d).clamp(1, 20) as u32);
                        cx.notify();
                    }),
                    t,
                ))
                .child(row(
                    tr("Wait Between Frames"),
                    Some(tr("Give slow pages longer to settle")),
                    stepper("sc-delay", format!("{} ms", s.scroll_delay_ms), 64.0, false, t, cx, |_, d, shift, cx| {
                        AppState::update_config(cx, |c| c.scrolling.scroll_delay_ms = (c.scrolling.scroll_delay_ms as i64 + d * if shift { 500 } else { 50 }).clamp(50, 5000) as u32);
                        cx.notify();
                    }),
                    t,
                ))
                .child(row(
                    tr("Use the Real Mouse Wheel"),
                    Some(tr("For programs that ignore scrolling from outside; the pointer moves over the area while it runs")),
                    self.toggle("sc-real", s.real_wheel, |c| c.scrolling.real_wheel = !c.scrolling.real_wheel, t),
                    t,
                ))
        })
        .child(row(
            tr("Most Frames"),
            None,
            stepper("sc-max", s.max_frames.to_string(), 44.0, false, t, cx, |_, d, shift, cx| {
                AppState::update_config(cx, |c| c.scrolling.max_frames = (c.scrolling.max_frames as i64 + d * if shift { 10 } else { 1 }).clamp(2, 500) as u32);
                cx.notify();
            }),
            t,
        ))
        .child(row(
            tr("Show the Result First"),
            Some(tr("Check the stitched image before the after-capture tasks")),
            self.toggle("sc-show", s.show_result, |c| c.scrolling.show_result = !c.scrolling.show_result, t),
            t,
        ))
    }

    /// The notification pop-up's settings (under the Notifications switch).
    fn notification_settings(&self, g: Rows, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Rows {
        use captare_core::config::{NotificationStyle, ToastScreen};
        let n = AppState::config(cx).notifications.clone();
        let own = n.style == NotificationStyle::Captare;
        let (own_fold, hide_fold) = (fold("set-notif-own", own, window, cx), fold("set-notif-hide", n.auto_hide, window, cx));
        g.child(row(
            tr("Style"),
            Some(if own && !crate::ui::toast::available() {
                tr("This desktop cannot place Captare's pop-ups, so its own notifications are used")
            } else {
                tr("Captare's pop-up shows a preview and acts on clicks; the system's follows your desktop")
            }),
            segmented(
                "notif-style",
                &[(NotificationStyle::Captare, tr("Captare")), (NotificationStyle::System, tr("System"))],
                &n.style,
                |v, cx| {
                    AppState::update_config(cx, |c| c.notifications.style = v);
                    cx.refresh_windows();
                },
                t,
            ),
            t,
        ))
        .group(own_fold, false, |g| {
            g
                .child(row(tr("Position"), None, self.choice_picker(ChoiceMenu::Placement, crate::ui::toast::placement_label(n.placement), t, cx), t))
                .child(row(
                    tr("Screen"),
                    None,
                    segmented(
                        "notif-screen",
                        &[(ToastScreen::Primary, tr("Main Screen")), (ToastScreen::Pointer, tr("Screen with the Pointer"))],
                        &n.screen,
                        |v, cx| {
                            AppState::update_config(cx, |c| c.notifications.screen = v);
                            cx.refresh_windows();
                        },
                        t,
                    ),
                    t,
                ))
                .child(row(
                    tr("Close by Itself"),
                    Some(tr("Off: it stays until clicked")),
                    self.toggle("notif-autohide", n.auto_hide, |c| c.notifications.auto_hide = !c.notifications.auto_hide, t),
                    t,
                ))
                .group(hide_fold, false, |d| {
                    d.child(row(
                        tr("Shown For"),
                        Some(tr("Seconds before it fades; it stays while the pointer is over it")),
                        stepper("notif-dur", format!("{:.1} s", n.duration), 52.0, false, t, cx, |_, dir, shift, cx| {
                            AppState::update_config(cx, |c| c.notifications.duration = ((c.notifications.duration + dir as f32 * if shift { 5.0 } else { 0.5 }) * 2.0).round().clamp(1.0, 240.0) / 2.0);
                            cx.notify();
                        }),
                        t,
                    ))
                    .child(row(
                        tr("Fade Out"),
                        None,
                        stepper("notif-fade", format!("{:.1} s", n.fade), 52.0, false, t, cx, |_, dir, _, cx| {
                            AppState::update_config(cx, |c| c.notifications.fade = ((c.notifications.fade + dir as f32 * 0.5) * 2.0).round().clamp(0.0, 20.0) / 2.0);
                            cx.notify();
                        }),
                        t,
                    ))
                })
                .child(row(
                    tr("Width"),
                    None,
                    stepper("notif-width", format!("{} px", n.width), 64.0, false, t, cx, |_, dir, _, cx| {
                        AppState::update_config(cx, |c| c.notifications.width = (c.notifications.width as i64 + dir * 20).clamp(260, 720) as u32);
                        cx.notify();
                    }),
                    t,
                ))
                .child(row(tr("Left Click"), None, self.choice_picker(ChoiceMenu::Click(0), crate::ui::toast::action_label(n.left_click), t, cx), t))
                .child(row(tr("Right Click"), None, self.choice_picker(ChoiceMenu::Click(1), crate::ui::toast::action_label(n.right_click), t, cx), t))
                .child(row(tr("Middle Click"), None, self.choice_picker(ChoiceMenu::Click(2), crate::ui::toast::action_label(n.middle_click), t, cx), t))
        })
        .when(cfg!(windows), |d| {
            d.child(row(
                tr("Quiet During Full Screen"),
                Some(tr("No notifications while a game, video or presentation fills the screen (errors still show)")),
                self.toggle("notif-quiet", n.quiet_when_fullscreen, |c| c.notifications.quiet_when_fullscreen = !c.notifications.quiet_when_fullscreen, t),
                t,
            ))
        })
        .child(block(tr("Show a Test Notification"), div().flex().pt_1().child(button("notif-test", tr("Show a Test Notification"), ButtonKind::Normal, t).on_click(|_, _, cx| {
            let path = captare_core::paths::config_file();
            crate::pipeline::notify(
                tr("Test notification"),
                tr("This is how Captare's notifications look."),
                None,
                vec![(Command::RevealPath { path }, tr("Show in Folder"))],
                cx,
            );
        }))))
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
        use captare_core::config::{ToastClickAction, ToastPlacement};
        let n = AppState::config(cx).notifications.clone();
        match which {
            ChoiceMenu::Placement => [
                ToastPlacement::TopLeft,
                ToastPlacement::TopCenter,
                ToastPlacement::TopRight,
                ToastPlacement::BottomLeft,
                ToastPlacement::BottomCenter,
                ToastPlacement::BottomRight,
            ]
            .into_iter()
            .map(|p| {
                MenuItem::action(crate::ui::toast::placement_label(p), move |_, cx| {
                    AppState::update_config(cx, |c| c.notifications.placement = p);
                    cx.refresh_windows();
                })
                .checked(n.placement == p)
            })
            .collect(),
            ChoiceMenu::ArchiveFormat => self.archive_format_menu(cx),
            ChoiceMenu::BackupPlace => self.backup_place_menu(cx),
            ChoiceMenu::TrayClick(n) => super::workflows::action_menu(Some(tray_click(&mut AppState::config(cx).general.clone(), n)), workflow_names(cx), move |a, cx| {
                AppState::update_config(cx, |c| *tray_click(&mut c.general, n) = a);
                cx.refresh_windows();
            }),
            ChoiceMenu::AddAction(list) => super::workflows::action_menu(None, workflow_names(cx), move |a, cx| list.edit(cx, |l| l.push(a))),
            ChoiceMenu::WorkflowDest(..) | ChoiceMenu::WorkflowFallback(..) | ChoiceMenu::WorkflowEffects(_) => self.workflow_choice_menu(which, cx),
            ChoiceMenu::Click(button) => {
                let current = [n.left_click, n.right_click, n.middle_click][button.min(2) as usize];
                ToastClickAction::ALL
                    .into_iter()
                    .map(|a| {
                        MenuItem::action(crate::ui::toast::action_label(a), move |_, cx| {
                            AppState::update_config(cx, |c| match button {
                                0 => c.notifications.left_click = a,
                                1 => c.notifications.right_click = a,
                                _ => c.notifications.middle_click = a,
                            });
                            cx.refresh_windows();
                        })
                        .checked(current == a)
                    })
                    .collect()
            }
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

    pub(in crate::ui::main_window) fn extra_settings(&mut self, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Vec<Rows> {
        let (general, color_format, watch_folders) = {
            let c = AppState::config(cx);
            (c.general.clone(), c.region.color_format.clone(), c.watch_folders.clone())
        };
        let color_fmt = self.bound_text("color-fmt", color_format, "$hex", |c, v| c.region.color_format = v, window, cx);
        let mut folders = div().flex().flex_col().gap_1();
        for (i, f) in watch_folders.iter().enumerate() {
            folders = folders.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(icon("folder", t.text_muted, 16.0))
                    .child(div().flex_1().min_w_0().truncate().text_sm().child(f.path.display().to_string()))
                    // New files are moved there before they are uploaded.
                    .child(div().flex_none().text_xs().text_color(t.text_muted).child(tr("Move to Screenshots Folder")))
                    .child(self.toggle(&format!("wf-move-{i}"), f.move_to_screenshots_dir, move |c| {
                        if let Some(w) = c.watch_folders.get_mut(i) {
                            w.move_to_screenshots_dir = !w.move_to_screenshots_dir;
                        }
                    }, t))
                    .child(icon_button("trash", tr("Stop Watching"), t).id(ElementId::Name(format!("wf-rm-{i}").into())).on_click(move |_, _, cx| {
                        AppState::update_config(cx, |c| {
                            if i < c.watch_folders.len() {
                                c.watch_folders.remove(i);
                            }
                        });
                        crate::app::restart_watchers(cx);
                        cx.refresh_windows();
                    })),
            );
        }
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
                .children([tr("Left Click"), tr("Double Click"), tr("Triple Click"), tr("Middle Click")].into_iter().enumerate().map(|(n, label)| {
                    let n = n as u8;
                    let mut g = general.clone();
                    row(label, None, self.choice_picker(ChoiceMenu::TrayClick(n), crate::i18n::action_label(tray_click(&mut g, n)), t, cx), t)
                }))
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
        cards.push(
            card(Some(tr("Screen Color Picker")), t)
                .child(row(tr("Copy Format"), Some("$hex $HEX $r $g $b $a $h $s $v $c $m $y $k $decimal"), div().w(px(240.0)).max_w_full().child(color_fmt), t))
                .child(div().flex().gap_1().children([("$hex", "#hex"), ("$r, $g, $b", "r, g, b"), ("rgb($r, $g, $b)", "rgb()"), ("$decimal", tr("Decimal"))].map(|(f, l)| {
                    button(ElementId::Name(format!("cf-{f}").into()), l, ButtonKind::Ghost, t).on_click(move |_, _, cx| {
                        AppState::update_config(cx, |c| c.region.color_format = f.to_string());
                        cx.refresh_windows();
                    })
                }))),
        );
        cards.push(
            card(Some(tr("Watch Folders")), t)
                .child(block(format!("{} {}", tr("New files appearing in these folders are uploaded automatically."), tr("Add Folder…")), muted(tr("New files appearing in these folders are uploaded automatically."), t)))
                .child(folders)
                .child(div().flex().child(icon_text_button("wf-add", "plus", tr("Add Folder…"), ButtonKind::Normal, t).on_click(|_, _, cx| {
                    cx.spawn(async move |cx| {
                        let r = cx.background_spawn(async { crate::ui::dialogs::open_file_dialog(tr("Watch Folder"), false, true, &[]) }).await;
                        let dirs = match r {
                            Ok(dirs) => dirs,
                            Err(e) => return cx.update(|cx| crate::pipeline::error(tr("Cannot open the folder dialog"), &e, cx)),
                        };
                        if !dirs.is_empty() {
                            cx.update(|cx| {
                                AppState::update_config(cx, |c| {
                                    for d in dirs {
                                        if c.watch_folders.iter().any(|w| w.path == d) {
                                            continue;
                                        }
                                        c.watch_folders.push(captare_core::config::WatchFolder {
                                            path: d,
                                            filter: String::new(),
                                            recursive: false,
                                            move_to_screenshots_dir: false,
                                        });
                                    }
                                });
                                crate::app::restart_watchers(cx);
                                cx.refresh_windows();
                            });
                        }
                    })
                    .detach();
                }))),
        );
        cards.push(
            card(Some(tr("Export and Import")), t).child(block(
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

/// Common region sizes offered as Alt-snap presets (custom ones can be set in the config).
const SNAP_PRESETS: &[[u32; 2]] = &[[640, 480], [800, 600], [1024, 768], [1280, 720], [1366, 768], [1600, 900], [1920, 1080], [2560, 1440], [1080, 1080], [1080, 1920]];

/// Windows OCR languages (tag, name), read once: they change only when language packs do.
fn windows_ocr_languages() -> &'static [(String, String)] {
    static L: std::sync::OnceLock<Vec<(String, String)>> = std::sync::OnceLock::new();
    L.get_or_init(captare_tools::ocr_windows::languages)
}

/// Recognizer choice and, for Windows OCR, its language (shown where Windows OCR exists).
fn ocr_engine_rows(ocr: &captare_core::config::OcrSettings, t: &Theme) -> Vec<setting_rows::SettingRow> {
    use captare_core::config::OcrEngine as E;
    let mut d = vec![row(
        tr("Recognizer"),
        Some(tr("Windows OCR is built in; Tesseract must be installed and knows more languages")),
        segmented(
            "ocr-engine",
            &[(E::Auto, tr("Automatic")), (E::Windows, tr("Windows")), (E::Tesseract, "Tesseract")],
            &ocr.engine,
            |v, cx| {
                AppState::update_config(cx, |c| c.ocr.engine = v);
                cx.refresh_windows();
            },
            t,
        ),
        t,
    )];
    if captare_tools::ocr::resolve(ocr.engine) == E::Windows {
        // The names live as long as the cached list, so they can label the buttons.
        let mut opts: Vec<(String, &'static str)> = vec![(String::new(), tr("My Languages"))];
        opts.extend(windows_ocr_languages().iter().take(7).map(|(k, v)| (k.clone(), v.as_str())));
        d.push(row(
            tr("Language"),
            Some(tr("My Languages: those of your Windows profile. More: Settings > Time & language > Language & region")),
            segmented(
                "ocr-win-lang",
                &opts,
                &ocr.windows_language,
                |v, cx| {
                    AppState::update_config(cx, |c| c.ocr.windows_language = v);
                    cx.refresh_windows();
                },
                t,
            ),
            t,
        ));
    }
    d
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

/// Toggle chips for the snap sizes: the presets plus any custom sizes from the config.
fn snap_chips(current: &[[u32; 2]], t: &Theme) -> gpui::Div {
    let mut all: Vec<[u32; 2]> = SNAP_PRESETS.to_vec();
    all.extend(current.iter().filter(|s| !SNAP_PRESETS.contains(s)).copied());
    let mut d = div().flex().flex_wrap().gap_1().max_w(px(440.0));
    for size in all {
        let on = current.contains(&size);
        d = d.child(
            button(ElementId::Name(format!("snap-{}x{}", size[0], size[1]).into()), format!("{}×{}", size[0], size[1]), if on { ButtonKind::Primary } else { ButtonKind::Normal }, t).on_click(move |_, _, cx| {
                AppState::update_config(cx, |c| {
                    let list = &mut c.region.snap_sizes;
                    if let Some(i) = list.iter().position(|s| *s == size) {
                        list.remove(i);
                    } else {
                        list.push(size);
                    }
                });
                cx.refresh_windows();
            }),
        );
    }
    d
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
const SECTIONS: [(&str, &[&str]); 6] = [
    (crate::i18n::n_("General"), &[crate::i18n::n_("General"), crate::i18n::n_("Updates"), crate::i18n::n_("Tray Icon"), crate::i18n::n_("Actions Toolbar"), crate::i18n::n_("Windows Integration"), crate::i18n::n_("Files"), crate::i18n::n_("Debug Log")]),
    (crate::i18n::n_("Capture"), &[crate::i18n::n_("Capture"), crate::i18n::n_("Scrolling Capture")]),
    (crate::i18n::n_("Recording"), &[crate::i18n::n_("Screen Recording")]),
    (crate::i18n::n_("Uploads"), &[crate::i18n::n_("Uploads & Privacy"), crate::i18n::n_("Watch Folders")]),
    (crate::i18n::n_("Tools"), &[crate::i18n::n_("Text Recognition"), crate::i18n::n_("Screen Color Picker")]),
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
}
