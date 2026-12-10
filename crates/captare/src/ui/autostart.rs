//! Start with the desktop session.
//!
//! * Linux: an XDG autostart entry (`~/.config/autostart/<app id>.desktop`). Desktop
//!   environments run it; bare compositors and window managers don't (unless the user
//!   runs `dex` or a systemd session with the XDG autostart generator), so Settings also
//!   shows the line for their own startup config ([`wm_startup`]).
//!
//!   A systemd user service was considered and left out: it only starts with
//!   `graphical-session.target`, which is reached exactly on the sessions that already
//!   run XDG autostart entries (Plasma, GNOME, COSMIC, uwsm-managed compositors), while
//!   a window manager started from a display manager or `startx` never reaches it.
//! * macOS: a LaunchAgent plist in `~/Library/LaunchAgents`.
//! * Windows: the per-user `Run` registry value (see `captare_capture::shell`).

use anyhow::Context;

fn exe() -> anyhow::Result<String> {
    if let Some(a) = appimage() {
        return Ok(a);
    }
    let p = captare_core::programs::current_exe().context("locating the executable")?;
    Ok(p.to_string_lossy().into_owned())
}

/// The AppImage file Captare runs from: its executable lives in a temporary mount
/// (`/tmp/.mount_…`) that changes every run, so autostart entries and shortcut lines
/// must name the AppImage itself.
fn appimage() -> Option<String> {
    captare_core::programs::appimage().and_then(|p| p.into_os_string().into_string().ok())
}

/// How to call Captare from the desktop's config files: `captare` when that's the
/// executable found on `PATH` (packaged installs), else the full path.
pub fn command_name() -> String {
    if let Some(a) = appimage() {
        return a;
    }
    let exe = captare_core::programs::current_exe().ok().and_then(|p| std::fs::canonicalize(p).ok());
    let on_path = captare_capture::services::which("captare").and_then(|p| std::fs::canonicalize(p).ok());
    match exe {
        Some(e) if on_path.as_ref() != Some(&e) => e.to_string_lossy().into_owned(),
        _ => "captare".into(),
    }
}

/// The line that starts Captare (in the background) from a window manager's own
/// startup config, and the file it goes in: `None` for desktops that run XDG autostart
/// entries (and unknown ones). `cmd` is [`command_name`].
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn wm_startup(desktop: captare_capture::Desktop, cmd: &str) -> Option<(&'static str, String)> {
    use captare_capture::Desktop as D;
    use captare_capture::hotkeys::snippets::sh_quote;
    let sh = format!("{} -b", sh_quote(cmd));
    let kdl = format!("\"{}\"", cmd.replace('\\', "\\\\").replace('"', "\\\""));
    Some(match desktop {
        D::Sway => ("~/.config/sway/config", format!("exec {sh}")),
        D::I3 => ("~/.config/i3/config", format!("exec --no-startup-id {sh}")),
        D::Hyprland => ("~/.config/hypr/hyprland.conf", format!("exec-once = {sh}")),
        D::Niri => ("~/.config/niri/config.kdl", format!("spawn-at-startup {kdl} \"-b\"")),
        D::Wayfire => ("~/.config/wayfire.ini", format!("[autostart]\ncaptare = {sh}")),
        D::Labwc => ("~/.config/labwc/autostart", format!("{sh} &")),
        D::River => ("~/.config/river/init", format!("riverctl spawn {}", sh_quote(&sh))),
        D::Bspwm => ("~/.config/bspwm/bspwmrc", format!("{sh} &")),
        D::Openbox => ("~/.config/openbox/autostart", format!("{sh} &")),
        D::Qtile => (
            "~/.config/qtile/config.py",
            format!("import subprocess\nfrom libqtile import hook\n\n@hook.subscribe.startup_once\ndef start_captare():\n    subprocess.Popen([{kdl}, \"-b\"])"),
        ),
        _ => return None,
    })
}

/// Hyprland with its Lua config (`hyprland.lua`; it ignores `hyprland.conf` then):
/// start Captare once when Hyprland starts.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn hyprland_lua_startup(cmd: &str) -> (&'static str, String) {
    let lua = format!("{} -b", captare_capture::hotkeys::snippets::sh_quote(cmd)).replace('\\', "\\\\").replace('"', "\\\"");
    ("~/.config/hypr/hyprland.lua", format!("hl.on(\"hyprland.start\", function()\n    hl.exec_cmd(\"{lua}\")\nend)"))
}

/// [`wm_startup`] for this session: `(desktop name, file, line)`.
pub fn wm_startup_here() -> Option<(&'static str, &'static str, String)> {
    // A Flatpak can't be started by a plain command line, and the portal handles it.
    if captare_capture::portal::sandboxed() {
        return None;
    }
    #[cfg(target_os = "linux")]
    {
        let d = captare_capture::services::current();
        if d == captare_capture::Desktop::Hyprland && captare_capture::hotkeys::snippets::hyprland_uses_lua() {
            let (file, line) = hyprland_lua_startup(&command_name());
            return Some((d.name(), file, line));
        }
        wm_startup(d, &command_name()).map(|(f, l)| (d.name(), f, l))
    }
    #[cfg(not(target_os = "linux"))]
    None
}

#[cfg(target_os = "linux")]
fn desktop_file() -> std::path::PathBuf {
    captare_core::paths::config_home().join("autostart").join(format!("{}.desktop", captare_core::APP_ID))
}

/// Whether Captare starts with the desktop (the entry exists and isn't disabled), so the
/// switch shows the truth even when the entry was removed or added elsewhere.
#[cfg(target_os = "linux")]
pub fn is_enabled() -> Option<bool> {
    // In a Flatpak the desktop keeps the entry outside the sandbox: the setting is the
    // only record.
    if captare_capture::portal::sandboxed() {
        return None;
    }
    match std::fs::read_to_string(desktop_file()) {
        Ok(text) => Some(entry_enabled(&text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(false),
        Err(_) => None,
    }
}

/// `arg` quoted for a desktop entry's `Exec` key per the Desktop Entry spec: the quoting
/// rule's escapes, each backslash doubled again for the string rule that is applied first,
/// and `%` doubled (a field code otherwise), so a path with `$`, `%` or `\` starts the
/// right file.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn exec_quote(arg: &str) -> String {
    let quoted = arg.replace('\\', "\\\\").replace('"', "\\\"").replace('`', "\\`").replace('$', "\\$");
    format!("\"{}\"", quoted.replace('\\', "\\\\").replace('%', "%%"))
}

/// An autostart entry runs unless it is `Hidden=true` or GNOME's switch is off.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn entry_enabled(text: &str) -> bool {
    !text.lines().map(str::trim).any(|l| l == "Hidden=true" || l == "X-GNOME-Autostart-enabled=false")
}

#[cfg(windows)]
pub fn is_enabled() -> Option<bool> {
    captare_capture::shell::starts_at_sign_in(&startup())
}

/// Elsewhere the setting is the only record.
#[cfg(not(any(target_os = "linux", windows)))]
pub fn is_enabled() -> Option<bool> {
    None
}

#[cfg(target_os = "linux")]
pub fn set(on: bool) -> anyhow::Result<()> {
    if captare_capture::portal::sandboxed() {
        let now = captare_capture::portal::request_autostart(on)?;
        log::info!("autostart: asked the desktop for {on}, it answered {now}");
        if now != on {
            anyhow::bail!("the desktop did not allow starting Captare when you log in");
        }
        return Ok(());
    }
    let file = desktop_file();
    let dir = file.parent().map(std::path::Path::to_path_buf).unwrap_or_default();
    if !on {
        return match std::fs::remove_file(&file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(anyhow::Error::from(e).context(format!("removing {}", file.display()))),
            _ => {
                log::info!("autostart off: {} removed", file.display());
                Ok(())
            }
        };
    }
    captare_core::fsutil::ensure_dir(&dir, 0o755)?;
    let exe = exe()?;
    let quoted = exec_quote(&exe);
    let body = format!(
        "[Desktop Entry]\nType=Application\nName=Captare\nComment=Screenshot and screen recording tool\nExec={quoted} --background\nIcon={id}\nTerminal=false\nX-GNOME-Autostart-enabled=true\nX-KDE-autostart-phase=2\n",
        id = captare_core::APP_ID
    );
    captare_core::fsutil::atomic_write(&file, body.as_bytes(), 0o644)?;
    log::info!("autostart on: {} starts {exe}", file.display());
    Ok(())
}

#[cfg(target_os = "macos")]
pub fn set(on: bool) -> anyhow::Result<()> {
    let dir = captare_core::paths::home().join("Library/LaunchAgents");
    let file = dir.join(format!("{}.plist", captare_core::APP_ID));
    if !on {
        return match std::fs::remove_file(&file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(anyhow::Error::from(e).context(format!("removing {}", file.display()))),
            _ => {
                log::info!("autostart off: {} removed", file.display());
                Ok(())
            }
        };
    }
    captare_core::fsutil::ensure_dir(&dir, 0o755)?;
    let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let body = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\"><dict>\n<key>Label</key><string>{}</string>\n<key>ProgramArguments</key><array><string>{}</string><string>--background</string></array>\n<key>RunAtLoad</key><true/>\n</dict></plist>\n",
        captare_core::APP_ID,
        esc(&exe()?)
    );
    captare_core::fsutil::atomic_write(&file, body.as_bytes(), 0o644)?;
    log::info!("autostart on: {} written", file.display());
    Ok(())
}

/// A debug build with a test home uses a scratch key and folder (see `shell_integration`).
#[cfg(windows)]
pub fn startup() -> captare_capture::shell::Startup {
    if cfg!(debug_assertions)
        && let Some(home) = std::env::var_os("CAPTARE_TEST_HOME").filter(|d| !d.is_empty())
    {
        return captare_capture::shell::Startup { run: "Software\\CaptareTest\\Run".into(), link: std::path::PathBuf::from(home).join("Startup").join("Captare.lnk") };
    }
    Default::default()
}

#[cfg(windows)]
pub fn set(on: bool) -> anyhow::Result<()> {
    let command = if on { Some(format!("\"{}\" --background", exe()?)) } else { None };
    captare_capture::shell::set_start_at_sign_in(command.as_deref(), &startup())?;
    log::info!("autostart {}", if on { "on" } else { "off" });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{entry_enabled, exec_quote, hyprland_lua_startup, wm_startup};
    use captare_capture::Desktop as D;

    #[test]
    fn window_manager_startup_lines() {
        let line = |d| wm_startup(d, "captare").map(|(_, l)| l);
        assert_eq!(line(D::Sway).as_deref(), Some("exec captare -b"));
        assert_eq!(line(D::I3).as_deref(), Some("exec --no-startup-id captare -b"));
        assert_eq!(line(D::Hyprland).as_deref(), Some("exec-once = captare -b"));
        assert_eq!(hyprland_lua_startup("captare").1, "hl.on(\"hyprland.start\", function()\n    hl.exec_cmd(\"captare -b\")\nend)");
        assert_eq!(line(D::Niri).as_deref(), Some("spawn-at-startup \"captare\" \"-b\""));
        assert_eq!(line(D::Wayfire).as_deref(), Some("[autostart]\ncaptare = captare -b"));
        assert_eq!(line(D::Labwc).as_deref(), Some("captare -b &"));
        assert_eq!(line(D::River).as_deref(), Some("riverctl spawn 'captare -b'"));
        assert_eq!(line(D::Bspwm).as_deref(), Some("captare -b &"));
        assert_eq!(line(D::Openbox).as_deref(), Some("captare -b &"));
        assert!(line(D::Qtile).unwrap().contains("subprocess.Popen([\"captare\", \"-b\"])"));
        assert_eq!(wm_startup(D::Bspwm, "/opt/my apps/captare").unwrap().1, "'/opt/my apps/captare' -b &");
        assert_eq!(wm_startup(D::Sway, "captare").unwrap().0, "~/.config/sway/config");
        for d in [D::Kde, D::Gnome, D::Xfce, D::Cinnamon, D::Mate, D::Budgie, D::Lxqt, D::Lxde, D::Cosmic, D::Other] {
            assert_eq!(wm_startup(d, "captare"), None, "{d:?} runs XDG autostart entries");
        }
    }

    #[test]
    fn exec_lines_quote_every_special_character() {
        assert_eq!(exec_quote("/opt/my apps/captare"), r#""/opt/my apps/captare""#);
        assert_eq!(exec_quote("/home/a/100%/$x/captare"), r#""/home/a/100%%/\\$x/captare""#);
        // In the file: \\\\ for a backslash, \\" for a quote, \\` for a backtick.
        assert_eq!(exec_quote(r#"/a\b"c`d"#), r#""/a\\\\b\\"c\\`d""#);
    }

    #[test]
    fn disabled_entries_are_off() {
        assert!(entry_enabled("[Desktop Entry]\nExec=captare --background\nX-GNOME-Autostart-enabled=true\n"));
        assert!(!entry_enabled("[Desktop Entry]\nHidden=true\n"));
        assert!(!entry_enabled("[Desktop Entry]\nX-GNOME-Autostart-enabled=false\n"));
    }
}
