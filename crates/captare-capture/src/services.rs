//! Small bounded probes of desktop services for the integration side (tray, shortcuts,
//! notifications, dialogs, theme): D-Bus names, portal interfaces and settings,
//! GSettings and xfconf values, GTK's settings.ini.
//!
//! Every probe has a timeout and none should run on the UI thread; values that can't
//! change during a session are cached. Which desktop this is comes from
//! [`crate::desktop()`]; [`current`] adds the X11 window manager's name when the
//! environment says nothing (bspwm or Openbox started from `startx`).

use std::time::Duration;

use crate::desktop::Desktop;

/// The desktop, refined on X11 by the window manager's `_NET_WM_NAME` when the
/// environment variables name none (cached).
pub fn current() -> Desktop {
    static D: std::sync::OnceLock<Desktop> = std::sync::OnceLock::new();
    *D.get_or_init(|| {
        let d = crate::desktop();
        let d = if d == Desktop::Other && crate::session_kind() == crate::SessionKind::X11 { x11_wm_name().map(|n| desktop_from_wm_name(&n)).unwrap_or(d) } else { d };
        log::debug!("desktop for integration: {} ({:?})", d.name(), crate::session_kind());
        d
    })
}

/// Whether this is a Wayland session.
pub fn wayland() -> bool {
    crate::session_kind() == crate::SessionKind::Wayland
}

/// Full desktop environments whose session manager runs `~/.config/autostart`
/// entries. Bare compositors and window managers don't (unless the user starts `dex`
/// or a systemd session that runs the XDG autostart generator).
pub fn runs_xdg_autostart(d: Desktop) -> bool {
    matches!(d, Desktop::Kde | Desktop::Gnome | Desktop::Cosmic | Desktop::Budgie | Desktop::Cinnamon | Desktop::Mate | Desktop::Xfce | Desktop::Lxqt | Desktop::Lxde)
}

/// Map an X11 window manager's `_NET_WM_NAME` to the desktop.
pub fn desktop_from_wm_name(wm: &str) -> Desktop {
    let w = wm.to_ascii_lowercase();
    match () {
        _ if w.contains("kwin") => Desktop::Kde,
        _ if w.contains("muffin") || w.contains("cinnamon") => Desktop::Cinnamon,
        _ if w.contains("budgie") => Desktop::Budgie,
        _ if w.contains("gnome shell") || w.contains("mutter") => Desktop::Gnome,
        _ if w.contains("marco") || w.contains("metacity") => Desktop::Mate,
        _ if w.contains("xfwm") => Desktop::Xfce,
        _ if w.contains("openbox") => Desktop::Openbox,
        _ if w == "i3" => Desktop::I3,
        _ if w.contains("bspwm") => Desktop::Bspwm,
        // Qtile names itself "qtile", or "LG3D" with the Java workaround.
        _ if w.contains("qtile") || w == "lg3d" => Desktop::Qtile,
        _ => Desktop::Other,
    }
}

/// The X11 window manager's name (`_NET_SUPPORTING_WM_CHECK` → `_NET_WM_NAME`).
#[cfg(target_os = "linux")]
pub fn x11_wm_name() -> Option<String> {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _};
    std::env::var_os("DISPLAY")?;
    let (conn, screen) = x11rb::connect(None).ok()?;
    let root = conn.setup().roots.get(screen)?.root;
    let atom = |n: &str| conn.intern_atom(false, n.as_bytes()).ok()?.reply().ok().map(|r| r.atom);
    let (check, name, utf8) = (atom("_NET_SUPPORTING_WM_CHECK")?, atom("_NET_WM_NAME")?, atom("UTF8_STRING")?);
    let win = conn.get_property(false, root, check, AtomEnum::WINDOW, 0, 1).ok()?.reply().ok()?.value32()?.next()?;
    let reply = conn.get_property(false, win, name, utf8, 0, 256).ok()?.reply().ok()?;
    Some(String::from_utf8_lossy(&reply.value).trim().to_string()).filter(|s| !s.is_empty())
}

#[cfg(not(target_os = "linux"))]
pub fn x11_wm_name() -> Option<String> {
    None
}

pub use crate::util::which;

/// Run a program (no shell) and return its trimmed stdout when it succeeds within
/// `timeout`; a program that hangs is killed.
pub fn command_output(program: &str, args: &[&str], timeout: Duration) -> Option<String> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    let t = std::time::Instant::now();
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| log::debug!("{program} did not start: {e}"))
        .ok()?;
    let mut out = child.stdout.take()?;
    // Read on a thread with a channel: a grandchild that keeps the pipe open (a D-Bus
    // daemon autolaunched by gsettings) must not block us either.
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut s = String::new();
        let _ = (&mut out).take(1 << 20).read_to_string(&mut s);
        let _ = tx.send(s);
    });
    let deadline = std::time::Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if std::time::Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    match &status {
        Some(s) => log::debug!("{program} {}: {s} ({} ms)", args.join(" "), t.elapsed().as_millis()),
        None => log::warn!("{program} {} was ended after {} ms without an answer", args.join(" "), t.elapsed().as_millis()),
    }
    status.filter(|s| s.success())?;
    let text = rx.recv_timeout(Duration::from_millis(500)).ok()?;
    Some(text.trim().to_string())
}

/// `gsettings get SCHEMA KEY` with GVariant string quotes removed. `None` when gsettings
/// or the schema is missing.
pub fn gsettings_get(schema: &str, key: &str) -> Option<String> {
    which("gsettings")?;
    let v = command_output("gsettings", &["get", schema, key], Duration::from_secs(2))?;
    Some(unquote_gvariant(&v))
}

/// `xfconf-query -c CHANNEL -p PROPERTY` (Xfce).
pub fn xfconf_get(channel: &str, property: &str) -> Option<String> {
    which("xfconf-query")?;
    command_output("xfconf-query", &["-c", channel, "-p", property], Duration::from_secs(2)).filter(|s| !s.is_empty())
}

/// `'prefer-dark'` → `prefer-dark`.
pub fn unquote_gvariant(v: &str) -> String {
    let v = v.trim();
    v.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')).or_else(|| v.strip_prefix('"').and_then(|s| s.strip_suffix('"'))).unwrap_or(v).to_string()
}

/// A value from an INI-style file (`[section]` / `key=value`), e.g. GTK's settings.ini.
pub fn ini_value(text: &str, section: &str, key: &str) -> Option<String> {
    let mut in_section = false;
    for line in text.lines() {
        let line = line.trim();
        if let Some(s) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            in_section = s == section;
        } else if in_section
            && let Some((k, v)) = line.split_once('=')
            && k.trim() == key
        {
            return Some(v.trim().to_string()).filter(|v| !v.is_empty());
        }
    }
    None
}

/// Whether a GTK theme name is a dark variant ("Adwaita-dark", "Mint-Y-Dark-Aqua",
/// "Adwaita:dark" from `GTK_THEME`).
pub fn theme_name_is_dark(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.contains("dark") || n.contains("black")
}

/// Dark preference from the non-portal sources, strongest first: the desktop's
/// `color-scheme` key, GTK's prefer-dark switch, then the theme's name.
pub fn dark_from(color_scheme: Option<&str>, prefer_dark: Option<bool>, gtk_theme: Option<&str>) -> Option<bool> {
    match color_scheme.map(unquote_gvariant).as_deref() {
        Some("prefer-dark") => return Some(true),
        Some("prefer-light") => return Some(false),
        _ => {}
    }
    if prefer_dark == Some(true) {
        return Some(true);
    }
    gtk_theme.map(theme_name_is_dark)
}

/// How the desktop looks, from everything but the window system: portal settings,
/// GSettings, xfconf and GTK's settings.ini.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Look {
    /// `org.freedesktop.appearance color-scheme` from the portal: 0 no preference,
    /// 1 dark, 2 light. `None` without a Settings portal.
    pub portal_scheme: Option<u32>,
    /// Dark/light from the desktop's own settings (theme name, color-scheme key).
    pub settings_dark: Option<bool>,
    /// Accent color from the portal (`accent-color`, sRGB 0..1).
    pub accent: Option<[f32; 3]>,
    /// The desktop's icon theme name (GTK desktops; Plasma's is read from kdeglobals).
    pub icon_theme: Option<String>,
}

impl Look {
    /// Dark when the portal says so; with no portal preference, what the desktop's own
    /// settings say.
    pub fn dark(&self) -> Option<bool> {
        match self.portal_scheme {
            Some(1) => Some(true),
            Some(2) => Some(false),
            _ => self.settings_dark,
        }
    }
}

/// Read the desktop's look (a few D-Bus calls and maybe `gsettings` / `xfconf-query`
/// runs: call it on a background thread).
pub fn probe_look() -> Look {
    let mut look = Look::default();
    #[cfg(target_os = "linux")]
    {
        look.portal_scheme = portal_setting("org.freedesktop.appearance", "color-scheme").and_then(|v| u32::try_from(&v).ok());
        look.accent = portal_setting("org.freedesktop.appearance", "accent-color").and_then(|v| {
            let (r, g, b) = <(f64, f64, f64)>::try_from(v).ok()?;
            // Out-of-range values mean "no accent".
            [r, g, b].iter().all(|c| (0.0..=1.0).contains(c)).then_some([r as f32, g as f32, b as f32])
        });
    }
    let config = captare_core::paths::config_home();
    let read = |p: &str| std::fs::read_to_string(config.join(p)).ok();
    let gtk_ini = read("gtk-3.0/settings.ini").or_else(|| read("gtk-4.0/settings.ini"));
    let ini = |k: &str| gtk_ini.as_deref().and_then(|t| ini_value(t, "Settings", k));
    let prefer_dark = ini("gtk-application-prefer-dark-theme").map(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    let gtk_env = std::env::var("GTK_THEME").ok().filter(|s| !s.is_empty());
    let gnome = |k| gsettings_get("org.gnome.desktop.interface", k);
    let (scheme, theme, icons) = match current() {
        Desktop::Kde => (None, None, None),
        Desktop::Gnome | Desktop::Budgie => (gnome("color-scheme"), gnome("gtk-theme"), gnome("icon-theme")),
        Desktop::Cinnamon => {
            let g = |k| gsettings_get("org.cinnamon.desktop.interface", k);
            (gsettings_get("org.x.apps.portal", "color-scheme"), g("gtk-theme"), g("icon-theme"))
        }
        Desktop::Mate => {
            let g = |k| gsettings_get("org.mate.interface", k);
            (None, g("gtk-theme"), g("icon-theme"))
        }
        Desktop::Xfce => (None, xfconf_get("xsettings", "/Net/ThemeName"), xfconf_get("xsettings", "/Net/IconThemeName")),
        // Window managers configure GTK through settings.ini (lxappearance, nwg-look)
        // or GSettings (nwg-look, gsettings in the compositor's startup).
        _ => (gnome("color-scheme"), gnome("gtk-theme").filter(|t| t != "Adwaita"), gnome("icon-theme").filter(|t| t != "Adwaita")),
    };
    let theme = gtk_env.or_else(|| ini("gtk-theme-name")).or(theme);
    look.settings_dark = dark_from(scheme.as_deref(), prefer_dark, theme.as_deref());
    look.icon_theme = icons.or_else(|| ini("gtk-icon-theme-name")).filter(|s| !s.is_empty());
    log::debug!("desktop look: {look:?}");
    look
}

// ---- D-Bus -------------------------------------------------------------------------

/// How long any D-Bus call made by a probe may take.
#[cfg(target_os = "linux")]
pub const DBUS_TIMEOUT: Duration = Duration::from_secs(3);

/// A shared session-bus connection whose method calls time out (a service that is
/// activatable but never answers can't hang us). `None` without a session bus.
#[cfg(target_os = "linux")]
pub fn session_bus() -> Option<zbus::blocking::Connection> {
    static BUS: std::sync::OnceLock<Option<zbus::blocking::Connection>> = std::sync::OnceLock::new();
    BUS.get_or_init(|| match zbus::blocking::connection::Builder::session().and_then(|b| b.method_timeout(DBUS_TIMEOUT).build()) {
        Ok(c) => Some(c),
        Err(e) => {
            log::warn!("no D-Bus session bus ({e}): tray icon, notifications, portals and portal shortcuts are unavailable");
            None
        }
    })
    .clone()
}

/// Whether a bus name currently has an owner (`None`: no bus, or the bus didn't answer).
#[cfg(target_os = "linux")]
pub fn name_has_owner(name: &str) -> Option<bool> {
    let bus = session_bus()?;
    let reply = bus.call_method(Some("org.freedesktop.DBus"), "/org/freedesktop/DBus", Some("org.freedesktop.DBus"), "NameHasOwner", &(name,)).ok()?;
    reply.body().deserialize::<bool>().ok()
}

/// Whether a bus name has an owner or D-Bus can start one (a `.service` file).
#[cfg(target_os = "linux")]
pub fn name_available(name: &str) -> bool {
    if name_has_owner(name) == Some(true) {
        return true;
    }
    let Some(bus) = session_bus() else { return false };
    bus.call_method(Some("org.freedesktop.DBus"), "/org/freedesktop/DBus", Some("org.freedesktop.DBus"), "ListActivatableNames", &())
        .ok()
        .and_then(|r| r.body().deserialize::<Vec<String>>().ok())
        .is_some_and(|names| names.iter().any(|n| n == name))
}

/// How long the first contact with xdg-desktop-portal may take. When it is not running
/// yet, D-Bus starts it, and it waits for its backends; with many backends installed (or
/// one that hangs) that takes well over the usual timeouts. D-Bus itself gives up on
/// starting a service after 25 s.
#[cfg(target_os = "linux")]
pub const PORTAL_START_TIMEOUT: Duration = Duration::from_secs(25);

#[cfg(target_os = "linux")]
const PORTAL_DEST: &str = "org.freedesktop.portal.Desktop";

/// Before the first portal call: if xdg-desktop-portal isn't running yet, start it and
/// wait for it (up to [`PORTAL_START_TIMEOUT`]), so the first screenshot / shortcut /
/// dialog request doesn't time out while it starts. Later calls return at once. Blocks:
/// never call it on the UI thread (every portal call already runs off it).
#[cfg(target_os = "linux")]
pub fn wait_for_portal() {
    static FIRST: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    FIRST.get_or_init(|| {
        // Owned: it has started (xdg-desktop-portal takes its name once its backends are
        // loaded). No bus, or the bus doesn't answer: nothing to wait for.
        if name_has_owner(PORTAL_DEST) != Some(false) {
            return;
        }
        let Ok(bus) = zbus::blocking::connection::Builder::session().and_then(|b| b.method_timeout(PORTAL_START_TIMEOUT).build()) else {
            log::debug!("no D-Bus connection to wait for the desktop portal on");
            return;
        };
        let t = std::time::Instant::now();
        log::info!("Waiting for the desktop portal…");
        match bus.call_method(Some(PORTAL_DEST), "/org/freedesktop/portal/desktop", Some("org.freedesktop.DBus.Peer"), "Ping", &()) {
            Ok(_) => log::info!("desktop portal ready after {:.1} s", t.elapsed().as_secs_f64()),
            Err(e) => log::warn!("the desktop portal did not start ({:.1} s): {e}", t.elapsed().as_secs_f64()),
        }
    });
}

/// Whether a D-Bus error means the call timed out (worth trying again later), as opposed
/// to a definite answer such as "no such interface".
#[cfg(target_os = "linux")]
pub(crate) fn is_timeout(e: &dyn std::fmt::Display) -> bool {
    let s = e.to_string();
    s.contains("Timeout") || s.contains("timed out") || s.contains("NoReply")
}

/// The version of a portal interface (e.g. `org.freedesktop.portal.FileChooser`), or
/// `None` when no portal backend implements it. Cached per interface for the session
/// (except when the portal didn't answer in time).
#[cfg(target_os = "linux")]
pub fn portal_version(interface: &str) -> Option<u32> {
    use std::collections::HashMap;
    use std::sync::Mutex;
    static CACHE: Mutex<Option<HashMap<String, Option<u32>>>> = Mutex::new(None);
    if let Some(v) = CACHE.lock().ok().and_then(|c| c.as_ref().and_then(|m| m.get(interface).copied())) {
        return v;
    }
    wait_for_portal();
    let mut timed_out = false;
    let v = (|| {
        let bus = session_bus()?;
        // A portal whose backends hang can't hang us (the connection's method timeout).
        let reply = bus
            .call_method(Some(PORTAL_DEST), "/org/freedesktop/portal/desktop", Some("org.freedesktop.DBus.Properties"), "Get", &(interface, "version"))
            .map_err(|e| {
                timed_out = is_timeout(&e);
                log::debug!("portal {interface}: {e}")
            })
            .ok()?;
        let v: zbus::zvariant::OwnedValue = reply.body().deserialize().ok()?;
        u32::try_from(&v).ok()
    })();
    log::debug!("portal {interface}: {}", v.map(|v| format!("version {v}")).unwrap_or_else(|| "not available".into()));
    if !timed_out && let Ok(mut c) = CACHE.lock() {
        c.get_or_insert_with(HashMap::new).insert(interface.to_string(), v);
    }
    v
}

/// One value from the Settings portal (`ReadOne`, or `Read` on portals before 1.15).
#[cfg(target_os = "linux")]
pub fn portal_setting(namespace: &str, key: &str) -> Option<zbus::zvariant::OwnedValue> {
    use zbus::zvariant::{OwnedValue, Value};
    portal_version("org.freedesktop.portal.Settings")?;
    let bus = session_bus()?;
    let call = |method: &str| {
        bus.call_method(Some("org.freedesktop.portal.Desktop"), "/org/freedesktop/portal/desktop", Some("org.freedesktop.portal.Settings"), method, &(namespace, key))
            .ok()
            .and_then(|r| r.body().deserialize::<OwnedValue>().ok())
    };
    let v = call("ReadOne").or_else(|| call("Read"))?;
    // `Read` wraps the value in one more variant.
    match &*v {
        Value::Value(inner) => OwnedValue::try_from(&**inner).ok(),
        _ => Some(v),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wm_names() {
        assert_eq!(desktop_from_wm_name("LG3D"), Desktop::Qtile);
        assert_eq!(desktop_from_wm_name("qtile"), Desktop::Qtile);
        assert_eq!(desktop_from_wm_name("Openbox"), Desktop::Openbox);
        assert_eq!(desktop_from_wm_name("bspwm"), Desktop::Bspwm);
        assert_eq!(desktop_from_wm_name("Xfwm4"), Desktop::Xfce);
        assert_eq!(desktop_from_wm_name("Mutter (Muffin)"), Desktop::Cinnamon);
        assert_eq!(desktop_from_wm_name("Marco"), Desktop::Mate);
        assert_eq!(desktop_from_wm_name("GNOME Shell"), Desktop::Gnome);
        assert_eq!(desktop_from_wm_name("KWin"), Desktop::Kde);
        assert_eq!(desktop_from_wm_name("i3"), Desktop::I3);
        assert_eq!(desktop_from_wm_name("dwm"), Desktop::Other);
    }

    #[test]
    fn xdg_autostart_support() {
        for d in [Desktop::Kde, Desktop::Gnome, Desktop::Cosmic, Desktop::Xfce, Desktop::Cinnamon, Desktop::Mate, Desktop::Budgie, Desktop::Lxqt, Desktop::Lxde] {
            assert!(runs_xdg_autostart(d), "{d:?}");
        }
        for d in [Desktop::I3, Desktop::Sway, Desktop::Hyprland, Desktop::Niri, Desktop::Bspwm, Desktop::Openbox, Desktop::Qtile, Desktop::Wayfire, Desktop::Labwc, Desktop::River]
        {
            assert!(!runs_xdg_autostart(d), "{d:?}");
        }
    }

    #[test]
    fn dark_detection_sources() {
        assert_eq!(dark_from(Some("'prefer-dark'"), None, Some("Adwaita")), Some(true));
        assert_eq!(dark_from(Some("'prefer-light'"), Some(true), None), Some(false));
        assert_eq!(dark_from(Some("'default'"), None, Some("Adwaita-dark")), Some(true));
        assert_eq!(dark_from(None, Some(true), Some("Adwaita")), Some(true));
        assert_eq!(dark_from(None, None, Some("Mint-Y-Dark-Aqua")), Some(true));
        assert_eq!(dark_from(None, None, Some("Greybird")), Some(false));
        assert_eq!(dark_from(None, None, None), None);
        assert!(theme_name_is_dark("Adwaita:dark"));
        let look = Look { portal_scheme: Some(0), settings_dark: Some(true), ..Default::default() };
        assert_eq!(look.dark(), Some(true), "no portal preference: the theme decides");
        let look = Look { portal_scheme: Some(2), settings_dark: Some(true), ..Default::default() };
        assert_eq!(look.dark(), Some(false), "an explicit portal preference wins");
        assert_eq!(Look::default().dark(), None);
    }

    #[test]
    fn ini_and_gvariant_parsing() {
        let ini = "[Settings]\ngtk-theme-name=Arc-Dark\ngtk-icon-theme-name = Papirus\n[Other]\ngtk-theme-name=X\n";
        assert_eq!(ini_value(ini, "Settings", "gtk-theme-name").as_deref(), Some("Arc-Dark"));
        assert_eq!(ini_value(ini, "Settings", "gtk-icon-theme-name").as_deref(), Some("Papirus"));
        assert_eq!(ini_value(ini, "Settings", "missing"), None);
        assert_eq!(unquote_gvariant("'Yaru-dark'\n"), "Yaru-dark");
    }

    #[test]
    fn command_output_times_out() {
        if which("sleep").is_none() {
            return;
        }
        let t = std::time::Instant::now();
        assert_eq!(command_output("sleep", &["5"], Duration::from_millis(200)), None);
        assert!(t.elapsed() < Duration::from_secs(2));
        assert_eq!(command_output("definitely-not-a-program-xyz", &[], Duration::from_secs(1)), None);
        assert_eq!(command_output("sh", &["-c", "echo hi"], Duration::from_secs(5)).as_deref(), Some("hi"));
    }
}
