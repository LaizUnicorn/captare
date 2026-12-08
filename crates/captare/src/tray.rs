//! System tray icon with ShareX's tray menu.
//!
//! Linux: the StatusNotifierItem protocol through `ksni` (KDE Plasma, COSMIC, LXQt,
//! Budgie, Cinnamon with xapp-sn-watcher, Xfce's status tray, MATE with Ayatana, GNOME
//! with the AppIndicator extension, waybar / ironbar / Noctalia on wlroots compositors).
//! Without a StatusNotifierWatcher on X11, an XEmbed icon ([`xembed`]) docks into
//! classic system trays (i3bar, polybar, tint2, lxpanel, stalonetray) and opens the
//! menu in a small popup window. With neither, [`no_tray_hint`] says how to get one.
//! Windows and macOS use `tray-icon`.

#[cfg(target_os = "linux")]
pub mod xembed;

use captare_core::{AfterCaptureTask, CaptureKind, HotkeyAction};

use crate::command::{Command, Commands, Page};
use crate::i18n::tr;

/// Description of the tray menu, shared by both backends (labels already translated).
pub enum Entry {
    Action(HotkeyAction),
    Cmd(&'static str, Command),
    Sub(&'static str, Vec<Entry>),
    Toggle(AfterCaptureTask),
    /// The user's enabled workflows (a submenu, omitted when there are none).
    Workflows,
    Separator,
}

pub fn menu_model() -> Vec<Entry> {
    use CaptureKind as C;
    use Entry::*;
    use HotkeyAction as A;
    vec![
        Sub(
            tr("Capture"),
            vec![
                Action(A::Capture(C::Region)),
                Action(A::Capture(C::RegionFreehand)),
                Action(A::Capture(C::Fullscreen)),
                Action(A::Capture(C::ActiveMonitor)),
                Action(A::Capture(C::ActiveWindow)),
                Action(A::Capture(C::WindowPick)),
                Action(A::Capture(C::LastRegion)),
                Separator,
                Action(A::ScreenRecord),
                Action(A::ScreenRecordGif),
                Action(A::ScreenRecordActiveWindow),
                Action(A::ScreenRecordFullscreen),
                Action(A::StartScreenRecordLastRegion),
                Action(A::StopRecording),
                Action(A::PauseRecording),
                Action(A::AbortRecording),
                Separator,
                Action(A::ScrollingCapture),
                Action(A::AutoCapture),
                Action(A::Ocr),
            ],
        ),
        Sub(
            tr("Upload"),
            vec![
                Action(A::UploadFile),
                Action(A::UploadFolder),
                Action(A::UploadClipboard),
                Action(A::UploadClipboardWithViewer),
                Action(A::UploadText),
                Action(A::UploadUrl),
                Action(A::DragDropUpload),
                Action(A::ShortenUrl),
                Separator,
                Action(A::StopUploads),
            ],
        ),
        Workflows,
        // Grouped like the main window's Tools flyout: one flat list is taller than a
        // screen, and tray menus can't scroll reliably.
        Sub(
            tr("Tools"),
            vec![
                Sub(
                    tr("Screen & Color"),
                    vec![
                        Action(A::ScreenColorPicker),
                        Action(A::ColorPicker),
                        Action(A::Ruler),
                        Action(A::ClassicRuler),
                        Action(A::MouseHighlighter),
                        Separator,
                        Action(A::PinToScreen),
                        Action(A::PinToScreenFromClipboard),
                        Action(A::PinToScreenFromFile),
                        Action(A::PinToScreenCloseAll),
                        Separator,
                        Action(A::QrCodeScanScreen),
                        Action(A::QrCodeScanRegion),
                        Separator,
                        Action(A::BorderlessWindow),
                        Action(A::InspectWindow),
                        Action(A::ClipboardViewer),
                        Action(A::MonitorTest),
                    ],
                ),
                Sub(
                    tr("Image"),
                    vec![
                        Action(A::ImageEditor),
                        Action(A::PhotoEditor),
                        Action(A::PixelEditor),
                        Action(A::ImageEffects),
                        Action(A::ImageBeautifier),
                        Action(A::BackgroundRemover),
                        Separator,
                        Action(A::ImageViewer),
                        Action(A::ImageComparer),
                        Action(A::ImageCombiner),
                        Action(A::ImageSplitter),
                        Separator,
                        Action(A::ImageResizer),
                        Action(A::ImageConverter),
                        Action(A::ImageThumbnailer),
                        Action(A::ImageWatermark),
                        Action(A::IconConverter),
                        Separator,
                        Action(A::ImageMetadata),
                        Action(A::StripMetadata),
                    ],
                ),
                Sub(
                    tr("Video"),
                    vec![
                        Action(A::VideoPlayer),
                        Action(A::VideoConverter),
                        Action(A::VideoTrimmer),
                        Action(A::VideoThumbnailer),
                        Separator,
                        Action(A::AnimatedGifMaker),
                        Action(A::AnimatedGifTrimmer),
                    ],
                ),
                Sub(tr("Data & Text"), vec![Action(A::AnalyzeImage), Action(A::QrCode), Action(A::HashChecker), Action(A::DirectoryIndexer), Action(A::RemoteStorageBrowser)]),
            ],
        ),
        Separator,
        Sub(tr("After Capture"), AfterCaptureTask::all().iter().copied().map(Toggle).collect()),
        Separator,
        Action(A::OpenScreenshotsFolder),
        Action(A::OpenHistory),
        Cmd(tr("Settings…"), Command::ShowMain { page: Some(Page::Settings) }),
        Cmd(tr("Open Captare"), Command::ShowMain { page: None }),
        Separator,
        Action(A::ToggleHotkeys),
        Action(A::Exit),
    ]
}

/// Running tray; dropping it removes the icon.
pub struct TrayHandle {
    #[cfg(target_os = "linux")]
    imp: LinuxTray,
    #[cfg(any(windows, target_os = "macos"))]
    _icon: other::OtherTray,
}

#[cfg(target_os = "linux")]
enum LinuxTray {
    Sni(ksni::blocking::Handle<linux::SniTray>),
    XEmbed(xembed::XEmbedTray),
}

#[cfg(target_os = "linux")]
impl Drop for TrayHandle {
    fn drop(&mut self) {
        // ksni keeps serving the item after its handle is dropped: stop it explicitly so
        // turning the tray icon off removes it from the panel.
        if let LinuxTray::Sni(h) = &self.imp {
            let _ = h.shutdown();
        }
    }
}

impl TrayHandle {
    /// Refresh checkmarks after the after-capture task list changed.
    pub fn set_after_capture(&self, tasks: Vec<AfterCaptureTask>) {
        #[cfg(target_os = "linux")]
        if let LinuxTray::Sni(h) = &self.imp {
            h.update(|t| t.after_capture = tasks);
        }
        // The XEmbed popup menu reads the config when it opens.
        #[cfg(any(windows, target_os = "macos"))]
        self._icon.set_after_capture(tasks);
    }

    /// Switch between the colored and the monochrome icon (`Some(color)`).
    pub fn set_mono(&self, mono: Option<[u8; 3]>) {
        #[cfg(target_os = "linux")]
        match &self.imp {
            LinuxTray::Sni(h) => {
                h.update(|t| t.mono = mono);
            }
            LinuxTray::XEmbed(x) => x.set_mono(mono),
        }
        #[cfg(any(windows, target_os = "macos"))]
        self._icon.set_mono(mono);
    }

    /// Refresh the Workflows submenu (enabled workflow names).
    pub fn set_workflows(&self, names: Vec<String>) {
        #[cfg(target_os = "linux")]
        if let LinuxTray::Sni(h) = &self.imp {
            h.update(|t| {
                if t.workflows != names {
                    t.workflows = names;
                }
            });
        }
        #[cfg(any(windows, target_os = "macos"))]
        let _ = names;
    }

    /// Rebuild the menu and tooltip after the UI language changed. Returns false when
    /// the tray must be recreated instead (the static Windows/macOS menu).
    pub fn relabel(&self) -> bool {
        #[cfg(target_os = "linux")]
        {
            // ksni rebuilds the menu from `menu()` on every update; the XEmbed popup is
            // built when it opens.
            if let LinuxTray::Sni(h) = &self.imp {
                h.update(|_| {});
            }
            true
        }
        #[cfg(any(windows, target_os = "macos"))]
        false
    }

    pub fn set_recording(&self, recording: bool) {
        #[cfg(target_os = "linux")]
        match &self.imp {
            LinuxTray::Sni(h) => {
                h.update(|t| t.recording = recording);
            }
            LinuxTray::XEmbed(x) => x.set_recording(recording),
        }
        #[cfg(any(windows, target_os = "macos"))]
        self._icon.set_recording(recording);
    }

    /// Redraw the icon after the update badge changed (see [`crate::icon::set_badge`]).
    pub fn refresh_icon(&self) {
        #[cfg(target_os = "linux")]
        match &self.imp {
            LinuxTray::Sni(h) => {
                h.update(|_| {});
            }
            LinuxTray::XEmbed(x) => x.redraw(),
        }
        #[cfg(any(windows, target_os = "macos"))]
        self._icon.refresh_icon();
    }

    /// Which protocol shows the icon (for logs and diagnostics).
    #[allow(dead_code)]
    pub fn kind(&self) -> &'static str {
        #[cfg(target_os = "linux")]
        return match &self.imp {
            LinuxTray::Sni(_) => "StatusNotifierItem",
            LinuxTray::XEmbed(_) => "XEmbed",
        };
        #[cfg(not(target_os = "linux"))]
        "native"
    }
}

/// Show the tray icon: StatusNotifierItem first, then (X11) an XEmbed system tray.
/// Fails when the desktop has neither (see [`no_tray_hint`]).
pub fn spawn(commands: Commands, after_capture: Vec<AfterCaptureTask>, mono: Option<[u8; 3]>, workflows: Vec<String>) -> anyhow::Result<TrayHandle> {
    #[cfg(target_os = "linux")]
    {
        use ksni::blocking::TrayMethods;
        let tray = linux::SniTray { commands: commands.clone(), after_capture, recording: false, mono, workflows };
        // In a Flatpak sandbox owning the well-known name is not allowed.
        let sandboxed = std::path::Path::new("/.flatpak-info").exists();
        // Without a StatusNotifierWatcher (or host) this fails at once instead of
        // waiting for one, so the XEmbed fallback can take over.
        let sni_err = match tray.disable_dbus_name(sandboxed).spawn() {
            Ok(handle) => {
                log::info!("tray icon: StatusNotifierItem");
                return Ok(TrayHandle { imp: LinuxTray::Sni(handle) });
            }
            Err(e) => e,
        };
        log::debug!("StatusNotifierItem tray unavailable: {sni_err}");
        if captare_capture::session_kind() == captare_capture::SessionKind::X11 {
            match xembed::spawn(commands, mono, false) {
                Ok(x) => return Ok(TrayHandle { imp: LinuxTray::XEmbed(x) }),
                Err(e) => log::debug!("XEmbed tray unavailable: {e:#}"),
            }
            anyhow::bail!("no system tray: no StatusNotifierWatcher on D-Bus ({sni_err}) and no X11 system tray");
        }
        anyhow::bail!("no system tray: no StatusNotifierWatcher on D-Bus ({sni_err})")
    }
    #[cfg(any(windows, target_os = "macos"))]
    {
        let _ = workflows;
        Ok(TrayHandle { _icon: other::OtherTray::new(commands, after_capture, mono)? })
    }
}

/// Whether a tray host exists now (a StatusNotifierWatcher, or on X11 a system tray
/// manager). Blocking (D-Bus / X11 round trips): call it off the UI thread.
pub fn host_available() -> bool {
    #[cfg(target_os = "linux")]
    {
        captare_capture::services::name_has_owner("org.kde.StatusNotifierWatcher") == Some(true)
            || (captare_capture::session_kind() == captare_capture::SessionKind::X11 && xembed::manager_present())
    }
    #[cfg(not(target_os = "linux"))]
    true
}

/// How to get a system tray on this desktop (shown once when there is none).
pub fn no_tray_hint() -> String {
    #[cfg(target_os = "linux")]
    {
        use captare_capture::Desktop as D;
        let how = match captare_capture::services::current() {
            D::Gnome => tr("GNOME shows tray icons only with the AppIndicator extension: install gnome-shell-extension-appindicator, turn on “AppIndicator and KStatusNotifierItem Support” in Extensions, then log out and back in."),
            D::Kde => tr("Add the “System Tray” widget to a panel."),
            D::Xfce => tr("Add the “Status Tray Plugin” to a panel (right-click the panel → Panel → Add New Items)."),
            D::Cinnamon => tr("Add the “System Tray” applet to the panel; for status icons Cinnamon also needs xapp-sn-watcher running."),
            D::Mate => tr("Add the “Notification Area” applet to a panel (right-click the panel → Add to Panel)."),
            D::Budgie => tr("Add the “System Tray” applet in Budgie Desktop Settings."),
            D::Lxqt => tr("Add the “Status Notifier” widget to the panel."),
            D::Lxde => tr("Add the “System Tray” applet to the panel (right-click the panel → Add / Remove Panel Items)."),
            D::Cosmic => tr("Add the “Notification Tray” applet to the panel or dock."),
            D::I3 => tr("i3bar shows tray icons only on the output named by tray_output: check the bar { } block in your i3 config."),
            D::Qtile => tr("Add widget.StatusNotifier() (or widget.Systray() on X11) to your Qtile bar."),
            _ if captare_capture::services::wayland() => tr("Your bar needs a tray that supports StatusNotifierItem, such as waybar's “tray” module, ironbar, Noctalia or swaybar."),
            _ => tr("Run a panel with a system tray, such as polybar (tray-position), tint2, stalonetray or trayer."),
        };
        trf!("Captare found no system tray to put its icon in. {how} Until then, open Captare from the application menu or with `captare open`.", how)
    }
    #[cfg(not(target_os = "linux"))]
    String::new()
}

/// Toggle a task in the list (used by both backends and the main window).
pub fn toggle_task(list: &mut Vec<AfterCaptureTask>, t: AfterCaptureTask) {
    if let Some(i) = list.iter().position(|x| *x == t) {
        list.remove(i);
    } else {
        // Keep the canonical order so the pipeline runs predictably.
        list.push(t);
        let order = AfterCaptureTask::all();
        list.sort_by_key(|x| order.iter().position(|o| o == x).unwrap_or(usize::MAX));
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use ksni::menu::{CheckmarkItem, MenuItem, StandardItem, SubMenu};

    pub struct SniTray {
        pub commands: Commands,
        pub after_capture: Vec<AfterCaptureTask>,
        pub recording: bool,
        /// Monochrome icon in this color (else the colored icon).
        pub mono: Option<[u8; 3]>,
        /// Enabled workflow names for the Workflows submenu.
        pub workflows: Vec<String>,
    }

/// Keep the activation token the panel sent with a click (Plasma does, just before
/// activating the icon or a menu item): the window that click opens may then come to
/// the front on Wayland.
fn remember_activation_token() {
    if let Some(t) = ksni::current_xdg_activation_token() {
        captare_capture::hotkeys::set_activation_token(t);
    }
}

    fn icon_for(a: &HotkeyAction) -> &'static str {
        use HotkeyAction as A;
        match a {
            A::Capture(CaptureKind::Region | CaptureKind::RegionFreehand | CaptureKind::LastRegion) => "select-rectangular",
            A::Capture(CaptureKind::Fullscreen | CaptureKind::ActiveMonitor | CaptureKind::Monitor(_)) => "view-fullscreen",
            A::Capture(_) => "window",
            A::ScreenRecord | A::ScreenRecordGif | A::ScreenRecordActiveWindow | A::ScreenRecordFullscreen => "media-record",
            A::StopRecording | A::AbortRecording => "media-playback-stop",
            A::PauseRecording => "media-playback-pause",
            A::Ocr => "edit-select-text",
            A::UploadFile | A::UploadFolder | A::UploadClipboard | A::UploadText | A::UploadUrl | A::DragDropUpload => "cloud-upload",
            A::ShortenUrl => "insert-link",
            A::ScreenColorPicker | A::ColorPicker => "color-picker",
            A::Ruler => "measure",
            A::PinToScreen | A::PinToScreenFromClipboard => "pin",
            A::ImageEditor | A::ImageEffects => "edit-image",
            A::QrCode | A::QrCodeScanScreen => "view-barcode-qr",
            A::HashChecker => "document-encrypted",
            A::OpenScreenshotsFolder => "folder-pictures",
            A::OpenHistory | A::OpenImageHistory => "view-history",
            A::Exit => "application-exit",
            A::ToggleHotkeys => "input-keyboard",
            _ => "",
        }
    }

    impl SniTray {
        fn build(&self, entries: Vec<Entry>) -> Vec<MenuItem<Self>> {
            entries
                .into_iter()
                .map(|e| match e {
                    Entry::Separator => MenuItem::Separator,
                    Entry::Action(a) => {
                        let enabled = match a {
                            HotkeyAction::StopRecording | HotkeyAction::PauseRecording | HotkeyAction::AbortRecording => self.recording,
                            _ => true,
                        };
                        let label = crate::i18n::action_label(&a);
                        let icon = icon_for(&a).to_string();
                        StandardItem { label, icon_name: icon, enabled, activate: Box::new(move |t: &mut Self| {
                                remember_activation_token();
                                t.commands.send(Command::run(a.clone()))
                            }), ..Default::default() }
                            .into()
                    }
                    Entry::Cmd(label, c) => StandardItem {
                        label: label.into(),
                        activate: Box::new(move |t: &mut Self| {
                            remember_activation_token();
                            t.commands.send(c.clone())
                        }),
                        ..Default::default()
                    }
                    .into(),
                    Entry::Toggle(task) => CheckmarkItem {
                        label: tr(task.label()).into(),
                        checked: self.after_capture.contains(&task),
                        activate: Box::new(move |t: &mut Self| {
                            toggle_task(&mut t.after_capture, task);
                            // Persist through the UI thread so config writes stay single-writer.
                            t.commands.send(Command::SetAfterCapture { tasks: t.after_capture.clone() });
                        }),
                        ..Default::default()
                    }
                    .into(),
                    Entry::Sub(label, items) => SubMenu { label: label.into(), submenu: self.build(items), ..Default::default() }.into(),
                    Entry::Workflows => {
                        let items = self
                            .workflows
                            .iter()
                            .map(|n| {
                                let name = n.clone();
                                StandardItem {
                                    label: n.replace('_', "__"),
                                    activate: Box::new(move |t: &mut Self| {
                                        remember_activation_token();
                                        t.commands.send(Command::run(HotkeyAction::RunWorkflow(name.clone())))
                                    }),
                                    ..Default::default()
                                }
                                .into()
                            })
                            .collect();
                        SubMenu { label: tr("Workflows").into(), icon_name: "media-playlist-play".into(), submenu: items, visible: !self.workflows.is_empty(), ..Default::default() }.into()
                    }
                })
                .collect()
        }
    }

    impl ksni::Tray for SniTray {
        fn id(&self) -> String {
            "captare".into()
        }
        fn title(&self) -> String {
            "Captare".into()
        }
        fn icon_name(&self) -> String {
            // The monochrome icon is sent only as pixmaps drawn in the panel's text color:
            // a running Plasma caches icon-theme lookups, so a newly installed
            // `…-symbolic` name resolves to the colored icon until the next login.
            match (self.recording, self.mono) {
                (true, _) => "media-record".into(),
                // The badge is drawn into the pixmaps, which panels use without a name.
                (false, _) if crate::icon::badge_on() => String::new(),
                (false, Some(_)) => String::new(),
                (false, None) => captare_core::APP_ID.into(),
            }
        }
        fn icon_pixmap(&self) -> Vec<ksni::Icon> {
            // The monochrome icon itself, or a fallback for the colored one when the icon
            // theme lacks it (not installed yet).
            crate::icon::tray_pixmaps(self.recording, self.mono)
        }
        fn tool_tip(&self) -> ksni::ToolTip {
            ksni::ToolTip {
                title: "Captare".into(),
                description: if self.recording { tr("Recording… click to stop").into() } else { tr("Click to capture a region").into() },
                ..Default::default()
            }
        }
        fn category(&self) -> ksni::Category {
            ksni::Category::ApplicationStatus
        }
        fn activate(&mut self, _x: i32, _y: i32) {
            log::debug!("tray: click from the panel");
            remember_activation_token();
            if self.recording {
                self.commands.send(Command::run(HotkeyAction::StopRecording));
            } else {
                self.commands.send(Command::TrayClick);
            }
        }
        fn secondary_activate(&mut self, _x: i32, _y: i32) {
            log::debug!("tray: middle click from the panel");
            remember_activation_token();
            self.commands.send(Command::TrayMiddleClick);
        }
        fn menu(&self) -> Vec<MenuItem<Self>> {
            log::debug!("tray: the panel asked for the menu");
            self.build(menu_model())
        }
    }
}

/// A physical screen point (from the tray) in logical pixels, by its monitor's scale,
/// moved off the taskbar (into the monitor's work area) so a menu anchored there shows whole.
#[cfg(windows)]
pub fn to_logical(x: f64, y: f64) -> (i32, i32) {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint};
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    let (mut dx, mut dy) = (96u32, 96u32);
    let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    // SAFETY: plain Win32 queries with valid out pointers.
    let (x, y) = unsafe {
        let m = MonitorFromPoint(POINT { x: x as i32, y: y as i32 }, MONITOR_DEFAULTTONEAREST);
        let _ = GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        if GetMonitorInfoW(m, &mut info).as_bool() {
            let w = info.rcWork;
            (x.clamp(f64::from(w.left), f64::from(w.right)), y.clamp(f64::from(w.top), f64::from(w.bottom)))
        } else {
            (x, y)
        }
    };
    let s = f64::from(dx.max(48)) / 96.0;
    ((x / s).round() as i32, (y / s).round() as i32)
}

#[cfg(any(windows, target_os = "macos"))]
mod other {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
    use tray_icon::{TrayIcon, TrayIconBuilder, TrayIconEvent};

    use super::*;

    pub struct OtherTray {
        _icon: TrayIcon,
        checks: HashMap<AfterCaptureTask, CheckMenuItem>,
        /// Showing the recording icon.
        recording: std::sync::atomic::AtomicBool,
        /// The monochrome icon's color; `None` shows the colored one.
        mono: Mutex<Option<[u8; 3]>>,
    }

    enum Target {
        Cmd(Command),
        Toggle(AfterCaptureTask),
    }

    impl OtherTray {
        pub fn new(commands: Commands, after_capture: Vec<AfterCaptureTask>, mono: Option<[u8; 3]>) -> anyhow::Result<OtherTray> {
            let menu = Menu::new();
            let mut targets: HashMap<String, Target> = HashMap::new();
            let mut checks = HashMap::new();
            fn add(
                entries: Vec<Entry>,
                push: &mut dyn FnMut(&dyn tray_icon::menu::IsMenuItem) -> anyhow::Result<()>,
                targets: &mut HashMap<String, Target>,
                checks: &mut HashMap<AfterCaptureTask, CheckMenuItem>,
                after: &[AfterCaptureTask],
            ) -> anyhow::Result<()> {
                for e in entries {
                    match e {
                        Entry::Separator => push(&PredefinedMenuItem::separator())?,
                        Entry::Action(a) => {
                            let item = MenuItem::new(crate::i18n::action_label(&a), true, None);
                            targets.insert(item.id().0.clone(), Target::Cmd(Command::run(a)));
                            push(&item)?;
                        }
                        Entry::Cmd(label, c) => {
                            let item = MenuItem::new(label, true, None);
                            targets.insert(item.id().0.clone(), Target::Cmd(c));
                            push(&item)?;
                        }
                        Entry::Toggle(t) => {
                            let item = CheckMenuItem::new(tr(t.label()), true, after.contains(&t), None);
                            targets.insert(item.id().0.clone(), Target::Toggle(t));
                            push(&item)?;
                            checks.insert(t, item);
                        }
                        // Not built on Windows/macOS yet (the menu there is static).
                        Entry::Workflows => {}
                        Entry::Sub(label, items) => {
                            let sub = Submenu::new(label, true);
                            add(items, &mut |i| Ok(sub.append(i)?), targets, checks, after)?;
                            push(&sub)?;
                        }
                    }
                }
                Ok(())
            }
            add(menu_model(), &mut |i| Ok(menu.append(i)?), &mut targets, &mut checks, &after_capture)?;
            let icon = crate::icon::tray_rgba(false, mono);
            let icon = tray_icon::Icon::from_rgba(icon.0, icon.1, icon.2)?;
            // Windows: right-click opens Captare's own themed menu (ui::tray_menu) instead of
            // the plain system one.
            let builder = TrayIconBuilder::new().with_tooltip("Captare").with_icon(icon).with_menu_on_left_click(false);
            #[cfg(not(windows))]
            let builder = builder.with_menu(Box::new(menu));
            #[cfg(windows)]
            drop(menu);
            let tray = builder.build()?;
            let after = Arc::new(Mutex::new(after_capture));
            let c2 = commands.clone();
            MenuEvent::set_event_handler(Some(move |ev: MenuEvent| match targets.get(&ev.id.0) {
                Some(Target::Cmd(c)) => c2.send(c.clone()),
                Some(Target::Toggle(t)) => {
                    let mut list = after.lock().unwrap();
                    toggle_task(&mut list, *t);
                    c2.send(Command::SetAfterCapture { tasks: list.clone() });
                }
                None => {}
            }));
            TrayIconEvent::set_event_handler(Some(move |ev: TrayIconEvent| match ev {
                TrayIconEvent::Click { button: tray_icon::MouseButton::Left, button_state: tray_icon::MouseButtonState::Up, .. } => commands.send(Command::TrayClick),
                TrayIconEvent::Click { button: tray_icon::MouseButton::Middle, button_state: tray_icon::MouseButtonState::Up, .. } => commands.send(Command::TrayMiddleClick),
                #[cfg(windows)]
                TrayIconEvent::Click { button: tray_icon::MouseButton::Right, button_state: tray_icon::MouseButtonState::Up, position, .. } => {
                    let (x, y) = to_logical(position.x, position.y);
                    commands.send(Command::TrayMenu { x, y });
                }
                _ => {}
            }));
            Ok(OtherTray { _icon: tray, checks, recording: std::sync::atomic::AtomicBool::new(false), mono: Mutex::new(mono) })
        }

        /// Show (or stop showing) that a recording runs: the icon and its tooltip.
        pub fn set_recording(&self, recording: bool) {
            self.recording.store(recording, std::sync::atomic::Ordering::Relaxed);
            self.refresh_icon();
            let tip = if recording { tr("Captare: recording") } else { "Captare" };
            let _ = self._icon.set_tooltip(Some(tip.to_string()));
        }

        pub fn set_mono(&self, mono: Option<[u8; 3]>) {
            let old = self.mono.lock().map(|mut m| std::mem::replace(&mut *m, mono)).unwrap_or(None);
            if old != mono {
                self.refresh_icon();
            }
        }

        pub fn refresh_icon(&self) {
            let mono = self.mono.lock().map(|m| *m).unwrap_or(None);
            let (rgba, w, h) = crate::icon::tray_rgba(self.recording.load(std::sync::atomic::Ordering::Relaxed), mono);
            match tray_icon::Icon::from_rgba(rgba, w, h) {
                Ok(i) => {
                    if let Err(e) = self._icon.set_icon(Some(i)) {
                        log::warn!("cannot update the tray icon: {e}");
                    }
                }
                Err(e) => log::warn!("bad tray icon: {e}"),
            }
        }

        pub fn set_after_capture(&self, tasks: Vec<AfterCaptureTask>) {
            for (t, item) in &self.checks {
                item.set_checked(tasks.contains(t));
            }
        }
    }
}

/// Color for the monochrome tray glyph when the desktop doesn't recolor it: Plasma's
/// panel text color, white on GNOME's always-dark top bar and Budgie's panel, else
/// light on dark themes and dark on light ones (from the desktop's look, probed in the
/// background at start), by the taskbar on Windows; white when unknown (most panels and
/// bars are dark).
pub fn mono_color() -> [u8; 3] {
    const LIGHT: [u8; 3] = [0xfc, 0xfc, 0xfc];
    const DARK: [u8; 3] = [0x23, 0x26, 0x29];
    #[cfg(target_os = "linux")]
    {
        use captare_capture::Desktop as D;
        match captare_capture::services::current() {
            D::Kde => return kde_panel_color().unwrap_or(LIGHT),
            D::Gnome | D::Budgie => return LIGHT,
            _ => {}
        }
        if let Some(dark) = crate::theme::look().and_then(|l| l.dark()) {
            return if dark { LIGHT } else { DARK };
        }
    }
    #[cfg(windows)]
    if captare_capture::light_taskbar() {
        return DARK;
    }
    LIGHT
}

/// Plasma panels use the "Complementary" color set of `$XDG_CONFIG_HOME/kdeglobals`.
#[cfg(target_os = "linux")]
fn kde_panel_color() -> Option<[u8; 3]> {
    let config_home = std::env::var_os("XDG_CONFIG_HOME").map(std::path::PathBuf::from).filter(|p| p.is_absolute());
    let path = config_home.unwrap_or_else(|| captare_core::paths::home().join(".config")).join("kdeglobals");
    let text = std::fs::read_to_string(path).ok()?;
    kde_complementary_foreground(&text)
}

fn kde_complementary_foreground(text: &str) -> Option<[u8; 3]> {
    let mut section = "";
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            section = line;
        } else if section == "[Colors:Complementary]"
            && let Some(v) = line.strip_prefix("ForegroundNormal=")
        {
            let p: Vec<u8> = v.split(',').filter_map(|n| n.trim().parse().ok()).collect();
            if p.len() >= 3 {
                return Some([p[0], p[1], p[2]]);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    #[test]
    fn plasma_panel_color() {
        let kdeglobals = "[Colors:Window]\nForegroundNormal=1,2,3\n[Colors:Complementary]\nBackgroundNormal=0,0,0\nForegroundNormal=239,240,241\n";
        assert_eq!(super::kde_complementary_foreground(kdeglobals), Some([239, 240, 241]));
        assert_eq!(super::kde_complementary_foreground("[General]\n"), None);
    }
}
