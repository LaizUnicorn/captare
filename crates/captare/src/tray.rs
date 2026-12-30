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

use captare_core::AfterCaptureTask;
#[cfg(target_os = "linux")]
use captare_core::HotkeyAction;

use crate::command::{Command, Commands};
use crate::i18n::tr;
use crate::menu_model::Entry;

/// The menu for tray hosts that draw it themselves: Captare's own pop-up has the buttons
/// at the top, here they are the first entries.
pub fn native_menu(cx: &gpui::App) -> Vec<Entry> {
    let mut v = crate::menu_model::button_entries(cx);
    v.extend(crate::menu_model::tray(cx));
    v
}

/// An entry's text where a row has no room of its own for the detail.
fn native_label(label: &str, detail: &Option<(String, crate::ui::menu::Tone)>) -> String {
    match detail {
        Some((d, _)) => format!("{label} ({d})"),
        None => label.to_string(),
    }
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
    /// Whether the desktop draws the menu, so it needs [`Self::set_menu`] after a change.
    /// Captare's own pop-up is built when it opens.
    pub fn has_native_menu(&self) -> bool {
        #[cfg(target_os = "linux")]
        return matches!(self.imp, LinuxTray::Sni(_));
        #[cfg(not(target_os = "linux"))]
        cfg!(target_os = "macos")
    }

    /// Show this menu from now on.
    pub fn set_menu(&self, menu: Vec<Entry>) {
        #[cfg(target_os = "linux")]
        if let LinuxTray::Sni(h) = &self.imp {
            h.update(|t| t.menu = menu);
        }
        #[cfg(any(windows, target_os = "macos"))]
        self._icon.set_menu(&menu);
    }

    /// What a click on the icon does, for its tooltip (StatusNotifierItem only: the other
    /// trays show just "Captare").
    pub fn set_click_hint(&self, hint: String) {
        #[cfg(target_os = "linux")]
        if let LinuxTray::Sni(h) = &self.imp {
            h.update(|t| t.click_hint = hint);
        }
        #[cfg(not(target_os = "linux"))]
        let _ = hint;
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
pub fn spawn(commands: Commands, menu: Vec<Entry>, mono: Option<[u8; 3]>) -> anyhow::Result<TrayHandle> {
    #[cfg(target_os = "linux")]
    {
        use ksni::blocking::TrayMethods;
        let tray = linux::SniTray { commands: commands.clone(), menu, recording: false, mono, click_hint: String::new() };
        // In a Flatpak sandbox owning the well-known name is not allowed.
        let sandboxed = std::path::Path::new("/.flatpak-info").exists();
        // Without a StatusNotifierWatcher (or host) this fails at once instead of
        // waiting for one, so the XEmbed fallback can take over.
        let sni_err = match tray.disable_dbus_name(sandboxed).spawn() {
            Ok(handle) => {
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
        Ok(TrayHandle { _icon: other::OtherTray::new(commands, &menu, mono)? })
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
        pub menu: Vec<Entry>,
        pub recording: bool,
        /// Monochrome icon in this color (else the colored icon).
        pub mono: Option<[u8; 3]>,
        /// The tooltip's line saying what a click does (the tray click action).
        pub click_hint: String,
    }

/// Keep the activation token the panel sent with a click (Plasma does, just before
/// activating the icon or a menu item): the window that click opens may then come to
/// the front on Wayland.
fn remember_activation_token() {
    if let Some(t) = ksni::current_xdg_activation_token() {
        captare_capture::hotkeys::set_activation_token(t);
    }
}

    /// The desktop's name for one of Captare's icons.
    fn icon_name(icon: &str) -> String {
        crate::icon_theme::names(icon).first().copied().unwrap_or_default().to_string()
    }

    fn build(entries: &[Entry]) -> Vec<MenuItem<SniTray>> {
        entries
            .iter()
            .map(|e| {
                let i = match e {
                    Entry::Separator => return MenuItem::Separator,
                    Entry::Header(h) => return StandardItem { label: h.replace('_', "__"), enabled: false, ..Default::default() }.into(),
                    Entry::Item(i) => i,
                };
                // An underscore marks the key of an entry.
                let label = native_label(&i.label, &i.detail).replace('_', "__");
                let (icon_name, enabled, cmd) = (icon_name(i.icon), i.enabled, i.cmd.clone());
                if let Some(items) = i.submenu() {
                    return SubMenu { label, icon_name, enabled, submenu: build(&items), ..Default::default() }.into();
                }
                let activate = Box::new(move |t: &mut SniTray| {
                    remember_activation_token();
                    if let Some(c) = &cmd {
                        t.commands.send(c.clone());
                    }
                });
                match i.checked {
                    Some(checked) => CheckmarkItem { label, icon_name, enabled, checked, activate, ..Default::default() }.into(),
                    None => StandardItem { label, icon_name, enabled, activate, ..Default::default() }.into(),
                }
            })
            .collect()
    }

    impl ksni::Tray for SniTray {
        fn id(&self) -> String {
            "captare".into()
        }
        fn title(&self) -> String {
            "Captare".into()
        }
        fn icon_name(&self) -> String {
            // No name, so panels use the pixmaps: the very icons Captare draws on Windows. A
            // name is looked up in the icon theme, and a running Plasma goes on showing the
            // file it found there before an update.
            String::new()
        }
        fn icon_pixmap(&self) -> Vec<ksni::Icon> {
            crate::icon::tray_pixmaps(self.recording, self.mono)
        }
        fn tool_tip(&self) -> ksni::ToolTip {
            ksni::ToolTip {
                title: "Captare".into(),
                description: if self.recording { tr("Recording… click to stop").into() } else { self.click_hint.clone() },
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
            build(&self.menu)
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

    use tray_icon::menu::{CheckMenuItem, IsMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
    use tray_icon::{TrayIcon, TrayIconBuilder, TrayIconEvent};

    use super::*;

    pub struct OtherTray {
        _icon: TrayIcon,
        /// What each item of the shown menu does.
        targets: Targets,
        /// Showing the recording icon.
        recording: std::sync::atomic::AtomicBool,
        /// The monochrome icon's color; `None` shows the colored one.
        mono: Mutex<Option<[u8; 3]>>,
    }

    type Targets = Arc<Mutex<HashMap<String, Command>>>;

    fn add(entries: &[Entry], push: &mut dyn FnMut(&dyn IsMenuItem) -> anyhow::Result<()>, targets: &mut HashMap<String, Command>) -> anyhow::Result<()> {
        for e in entries {
            let i = match e {
                Entry::Separator => {
                    push(&PredefinedMenuItem::separator())?;
                    continue;
                }
                Entry::Header(h) => {
                    push(&MenuItem::new(h, false, None))?;
                    continue;
                }
                Entry::Item(i) => i,
            };
            // An ampersand marks the key of an entry.
            let label = native_label(&i.label, &i.detail).replace('&', "&&");
            if let Some(items) = i.submenu() {
                let sub = Submenu::new(label, i.enabled);
                add(&items, &mut |m| Ok(sub.append(m)?), targets)?;
                push(&sub)?;
                continue;
            }
            let id = match i.checked {
                Some(on) => {
                    let m = CheckMenuItem::new(label, i.enabled, on, None);
                    push(&m)?;
                    m.id().0.clone()
                }
                None => {
                    let m = MenuItem::new(label, i.enabled, None);
                    push(&m)?;
                    m.id().0.clone()
                }
            };
            if let Some(c) = &i.cmd {
                targets.insert(id, c.clone());
            }
        }
        Ok(())
    }

    /// The system's menu for `entries`, and what its items do.
    fn build(entries: &[Entry]) -> anyhow::Result<(Menu, HashMap<String, Command>)> {
        let (menu, mut targets) = (Menu::new(), HashMap::new());
        add(entries, &mut |i| Ok(menu.append(i)?), &mut targets)?;
        Ok((menu, targets))
    }

    impl OtherTray {
        pub fn new(commands: Commands, menu: &[Entry], mono: Option<[u8; 3]>) -> anyhow::Result<OtherTray> {
            let targets = Targets::default();
            let icon = crate::icon::tray_rgba(false, mono);
            let icon = tray_icon::Icon::from_rgba(icon.0, icon.1, icon.2)?;
            // Windows: right-click opens Captare's own themed menu (ui::tray_menu) instead of
            // the plain system one.
            let tray = TrayIconBuilder::new().with_tooltip("Captare").with_icon(icon).with_menu_on_left_click(false);
            // The menu bar is light or dark; macOS colors a template image to match it.
            #[cfg(target_os = "macos")]
            let tray = tray.with_icon_as_template(mono.is_some());
            let tray = tray.build()?;
            let (c2, t2) = (commands.clone(), targets.clone());
            MenuEvent::set_event_handler(Some(move |ev: MenuEvent| {
                let cmd = t2.lock().ok().and_then(|t| t.get(&ev.id.0).cloned());
                if let Some(c) = cmd {
                    c2.send(c);
                }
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
            let t = OtherTray { _icon: tray, targets, recording: std::sync::atomic::AtomicBool::new(false), mono: Mutex::new(mono) };
            t.set_menu(menu);
            Ok(t)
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
            let recording = self.recording.load(std::sync::atomic::Ordering::Relaxed);
            let (rgba, w, h) = crate::icon::tray_rgba(recording, mono);
            match tray_icon::Icon::from_rgba(rgba, w, h) {
                Ok(i) => {
                    #[cfg(target_os = "macos")]
                    // Red while recording, which a template image would lose.
                    let set = self._icon.set_icon_with_as_template(Some(i), mono.is_some() && !recording);
                    #[cfg(not(target_os = "macos"))]
                    let set = self._icon.set_icon(Some(i));
                    if let Err(e) = set {
                        log::warn!("cannot update the tray icon: {e}");
                    }
                }
                Err(e) => log::warn!("bad tray icon: {e}"),
            }
        }

        /// Replace the menu (macOS; on Windows there is none).
        pub fn set_menu(&self, entries: &[Entry]) {
            if cfg!(windows) {
                return;
            }
            match build(entries) {
                Ok((menu, targets)) => {
                    if let Ok(mut t) = self.targets.lock() {
                        *t = targets;
                    }
                    self._icon.set_menu(Some(Box::new(menu)));
                }
                Err(e) => log::warn!("cannot build the tray menu: {e:#}"),
            }
        }
    }
}

/// Color for the monochrome tray glyph when the desktop doesn't recolor it: Plasma's
/// panel text color (see [`kde_panel_color`]), white on GNOME's always-dark top bar and
/// Budgie's panel, else
/// light on dark themes and dark on light ones (from the desktop's look, probed in the
/// background at start), by the taskbar on Windows; white when unknown (most panels and
/// bars are dark).
pub fn mono_color() -> [u8; 3] {
    const LIGHT: [u8; 3] = [0xfc, 0xfc, 0xfc];
    #[cfg(any(target_os = "linux", windows))]
    const DARK: [u8; 3] = [0x23, 0x26, 0x29];
    #[cfg(target_os = "linux")]
    {
        use captare_capture::Desktop as D;
        match captare_capture::services::current() {
            D::Kde => {
                if let Some(c) = kde_panel_color() {
                    return c;
                }
            }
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

/// The text color of Plasma's panels: the "Window" colors of the Plasma style (the
/// `colors` file of `plasma/desktoptheme/<name>`, as Breeze Dark and Breeze Light have)
/// or, for a style that follows the color scheme (the default Breeze), of the scheme in
/// `kdeglobals`. Not the "Complementary" set: that is the dark one even in Breeze Light,
/// whose panel is light, so the icon came out white on white. `None` when neither says
/// (no color scheme written yet, or a sandbox that can't read them).
#[cfg(target_os = "linux")]
fn kde_panel_color() -> Option<[u8; 3]> {
    let config_home = std::env::var_os("XDG_CONFIG_HOME").map(std::path::PathBuf::from).filter(|p| p.is_absolute());
    let config_home = config_home.unwrap_or_else(|| captare_core::paths::home().join(".config"));
    let read = |p: std::path::PathBuf| std::fs::read_to_string(p).ok();
    let style = read(config_home.join("plasmarc")).and_then(|t| ini_value(&t, "[Theme]", "name")).unwrap_or_else(|| "default".into());
    if !style.is_empty() && !style.contains('/') && !style.contains("..") {
        let data_home = std::env::var_os("XDG_DATA_HOME").map(std::path::PathBuf::from).filter(|p| p.is_absolute());
        let mut dirs = vec![data_home.unwrap_or_else(|| captare_core::paths::home().join(".local/share"))];
        let sys = std::env::var("XDG_DATA_DIRS").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| "/usr/local/share:/usr/share".into());
        dirs.extend(sys.split(':').filter(|d| d.starts_with('/')).map(std::path::PathBuf::from));
        // The first copy of the style found is the one Plasma uses.
        if let Some(dir) = dirs.iter().map(|d| d.join("plasma/desktoptheme").join(&style)).find(|d| d.is_dir())
            && let Some(c) = read(dir.join("colors")).and_then(|t| window_foreground(&t))
        {
            return Some(c);
        }
    }
    read(config_home.join("kdeglobals")).and_then(|t| window_foreground(&t))
}

/// `key`'s value in `section` of an INI-style KDE config file.
#[cfg(any(target_os = "linux", test))]
fn ini_value(text: &str, section: &str, key: &str) -> Option<String> {
    let mut current = "";
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            current = line;
        } else if current == section
            && let Some((k, v)) = line.split_once('=')
            && k.trim() == key
        {
            return Some(v.trim().to_string());
        }
    }
    None
}

/// `ForegroundNormal` of the `[Colors:Window]` set.
#[cfg(any(target_os = "linux", test))]
fn window_foreground(text: &str) -> Option<[u8; 3]> {
    let v = ini_value(text, "[Colors:Window]", "ForegroundNormal")?;
    let p: Vec<u8> = v.split(',').filter_map(|n| n.trim().parse().ok()).collect();
    (p.len() >= 3).then(|| [p[0], p[1], p[2]])
}

#[cfg(test)]
mod tests {
    #[test]
    fn plasma_panel_color() {
        // Breeze Light: a light panel with dark text, though its Complementary set is light.
        let kdeglobals = "[Colors:Complementary]\nForegroundNormal=252,252,252\n[Colors:Window]\nBackgroundNormal=239,240,241\nForegroundNormal=35,38,41\n[General]\nColorScheme=BreezeLight\n";
        assert_eq!(super::window_foreground(kdeglobals), Some([35, 38, 41]));
        assert_eq!(super::window_foreground("[General]\n"), None);
        assert_eq!(super::window_foreground("[Colors:Window]\nForegroundNormal=1,2\n"), None);
        // plasmarc names the Plasma style.
        assert_eq!(super::ini_value("[Theme]\nname=breeze-dark\n[Wallpapers]\nname=x\n", "[Theme]", "name").as_deref(), Some("breeze-dark"));
        assert_eq!(super::ini_value("[Wallpapers]\nname=x\n", "[Theme]", "name"), None);
    }
}
