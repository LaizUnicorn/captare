//! Ready-to-paste shortcut configuration for desktops where an app can't register
//! global shortcuts itself (wlroots compositors, niri, COSMIC, GNOME before 48, or keys
//! another program already grabs). Each snippet binds keys to `captare <action>`, which
//! hands the action to the running instance.
//!
//! Captare never writes these files: the user pastes the text (or runs the commands).

use super::Accelerator;
use crate::desktop::Desktop;

/// A shortcut configuration format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Target {
    Sway,
    I3,
    /// Hyprland with a Lua config (`hyprland.lua`, the format since Hyprland moved off
    /// hyprlang; it ignores `hyprland.conf` then).
    HyprlandLua,
    /// Hyprland with the older hyprlang config (`hyprland.conf`).
    Hyprland,
    Niri,
    Wayfire,
    Labwc,
    River,
    Qtile,
    /// bspwm's hotkey daemon (also usable with any X11 window manager).
    Sxhkd,
    Openbox,
    Xfce,
    /// GNOME and Budgie custom shortcuts (GSettings).
    Gnome,
    Cinnamon,
    Mate,
    Lxqt,
    Cosmic,
}

impl Target {
    pub const ALL: &'static [Target] = &[
        Target::Sway,
        Target::I3,
        Target::HyprlandLua,
        Target::Hyprland,
        Target::Niri,
        Target::Wayfire,
        Target::Labwc,
        Target::River,
        Target::Qtile,
        Target::Sxhkd,
        Target::Openbox,
        Target::Xfce,
        Target::Gnome,
        Target::Cinnamon,
        Target::Mate,
        Target::Lxqt,
        Target::Cosmic,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Target::Sway => "Sway",
            Target::I3 => "i3",
            Target::HyprlandLua => "Hyprland",
            Target::Hyprland => "Hyprland (hyprland.conf)",
            Target::Niri => "niri",
            Target::Wayfire => "Wayfire",
            Target::Labwc => "labwc",
            Target::River => "river",
            Target::Qtile => "Qtile",
            Target::Sxhkd => "bspwm (sxhkd)",
            Target::Openbox => "Openbox / LXDE",
            Target::Xfce => "Xfce",
            Target::Gnome => "GNOME / Budgie",
            Target::Cinnamon => "Cinnamon",
            Target::Mate => "MATE",
            Target::Lxqt => "LXQt (X11)",
            Target::Cosmic => "COSMIC",
        }
    }

    /// The format for a desktop, if it has one (KDE needs none: its portal works).
    pub fn for_desktop(desktop: Desktop, wayland: bool) -> Option<Target> {
        Some(match desktop {
            Desktop::Sway => Target::Sway,
            Desktop::I3 => Target::I3,
            Desktop::Hyprland => Target::Hyprland,
            Desktop::Niri => Target::Niri,
            Desktop::Wayfire => Target::Wayfire,
            Desktop::Labwc => Target::Labwc,
            Desktop::River => Target::River,
            Desktop::Qtile => Target::Qtile,
            Desktop::Bspwm => Target::Sxhkd,
            Desktop::Openbox | Desktop::Lxde => Target::Openbox,
            Desktop::Xfce if !wayland => Target::Xfce,
            Desktop::Gnome => Target::Gnome,
            Desktop::Cinnamon => Target::Cinnamon,
            Desktop::Mate if !wayland => Target::Mate,
            // LXQt's and Budgie's Wayland sessions bind keys in the compositor (labwc).
            Desktop::Lxqt | Desktop::Budgie if wayland => Target::Labwc,
            Desktop::Budgie => Target::Gnome,
            Desktop::Lxqt => Target::Lxqt,
            Desktop::Cosmic => Target::Cosmic,
            Desktop::Kde | Desktop::Xfce | Desktop::Mate | Desktop::Wlroots | Desktop::Other => return None,
        })
    }

    /// The format this machine's config is in, for formats that changed over versions:
    /// Hyprland's Lua config (see [`hyprland_uses_lua`]) instead of `hyprland.conf`.
    pub fn for_this_system(self) -> Target {
        match self {
            Target::Hyprland if hyprland_uses_lua() => Target::HyprlandLua,
            t => t,
        }
    }

    /// Where the snippet goes: a config file, or `None` for shell commands to run.
    pub fn file(self) -> Option<&'static str> {
        match self {
            Target::Sway => Some("~/.config/sway/config"),
            Target::I3 => Some("~/.config/i3/config"),
            Target::HyprlandLua => Some("~/.config/hypr/hyprland.lua"),
            Target::Hyprland => Some("~/.config/hypr/hyprland.conf"),
            Target::Niri => Some("~/.config/niri/config.kdl"),
            Target::Wayfire => Some("~/.config/wayfire.ini"),
            Target::Labwc => Some("~/.config/labwc/rc.xml"),
            Target::River => Some("~/.config/river/init"),
            Target::Qtile => Some("~/.config/qtile/config.py"),
            Target::Sxhkd => Some("~/.config/sxhkd/sxhkdrc"),
            Target::Openbox => Some("~/.config/openbox/rc.xml"),
            Target::Lxqt => Some("~/.config/lxqt/globalkeyshortcuts.conf"),
            Target::Cosmic => Some("~/.config/cosmic/com.system76.CosmicSettings.Shortcuts/v1/custom"),
            Target::Xfce | Target::Gnome | Target::Cinnamon | Target::Mate => None,
        }
    }

    /// How to apply the change (a command or a short instruction; not translated: it
    /// names commands and config sections).
    pub fn apply_hint(self) -> &'static str {
        match self {
            Target::Sway => "swaymsg reload",
            Target::I3 => "i3-msg reload",
            Target::Hyprland | Target::HyprlandLua => "hyprctl reload (Hyprland also reloads on save)",
            Target::Niri => "niri reloads the config on save; merge into an existing binds { } block",
            Target::Wayfire => "Wayfire reloads on save; merge into an existing [command] section",
            Target::Labwc => "inside <keyboard> … </keyboard>, then: labwc --reconfigure",
            Target::River => "riverctl runs these directly; add them to the init script to keep them",
            Target::Qtile => "inside keys = [ … ], then: qtile cmd-obj -o cmd -f reload_config",
            Target::Sxhkd => "pkill -USR1 -x sxhkd",
            Target::Openbox => "inside <keyboard> … </keyboard> (LXDE: ~/.config/openbox/lxde-rc.xml), then: openbox --reconfigure",
            Target::Lxqt => "quit LXQt's shortcut daemon first (lxqt-globalkeysd) or it overwrites the file; or add them in LXQt Settings → Shortcut Keys",
            Target::Cosmic => "merge into the existing map, or add them in Settings → Keyboard → Custom Shortcuts",
            Target::Xfce | Target::Gnome | Target::Cinnamon | Target::Mate => "run in a terminal; the shortcuts work at once",
        }
    }
}

/// Whether Hyprland reads a Lua config here: the running Hyprland was started with a
/// `.lua` file, or `~/.config/hypr/hyprland.lua` exists (Hyprland versions with the
/// Lua config create it on first start and then ignore `hyprland.conf`), or neither
/// config file exists yet (a current install).
pub fn hyprland_uses_lua() -> bool {
    if let Ok(cmd) = std::env::var("HYPRLAND_CMD")
        && let Some(file) = cmd.split_whitespace().skip_while(|a| *a != "-c" && *a != "--config").nth(1)
    {
        return file.ends_with(".lua");
    }
    let dir = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".config")))
        .map(|d| d.join("hypr"));
    let Some(dir) = dir else { return true };
    dir.join("hyprland.lua").exists() || !dir.join("hyprland.conf").exists()
}

/// One shortcut: keys and the command line to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bind {
    pub accel: Accelerator,
    /// Program and arguments, e.g. `["captare", "region"]`.
    pub argv: Vec<String>,
    /// Shown as the shortcut's name where the format has one (GNOME, LXQt).
    pub label: String,
}

/// Quote one word for a POSIX shell (only when needed).
pub fn sh_quote(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "_./:=@%+,-".contains(c)) { s.to_string() } else { format!("'{}'", s.replace('\'', "'\\''")) }
}

fn sh_command(argv: &[String]) -> String {
    argv.iter().map(|a| sh_quote(a)).collect::<Vec<_>>().join(" ")
}

/// A shell command for i3's `exec`: in double quotes when it has a comma or semicolon, which
/// end it otherwise. A quote inside needs two backslashes (the config file takes one).
fn i3_quote(cmd: String) -> String {
    if cmd.contains([',', ';']) { format!("\"{}\"", cmd.replace('\\', "\\\\").replace('"', "\\\\\"")) } else { cmd }
}

/// A double-quoted string for KDL, RON, Python and Lua (same escapes for what we emit).
fn dq(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&apos;")
}

/// Modifier names in a format's spelling, in the order ctrl, alt, shift, super.
fn mods(a: &Accelerator, names: [&str; 4]) -> Vec<String> {
    let m = a.mods;
    [(m.ctrl, names[0]), (m.alt, names[1]), (m.shift, names[2]), (m.meta, names[3])].into_iter().filter(|(on, _)| *on).map(|(_, n)| n.to_string()).collect()
}

/// `mods + key` joined with `sep`.
fn combo(a: &Accelerator, names: [&str; 4], sep: &str, key: &str) -> String {
    let mut parts = mods(a, names);
    parts.push(key.to_string());
    parts.join(sep)
}

/// GTK accelerator syntax (`<Primary><Shift>4`) for GSettings and xfconf.
fn gtk_accel(a: &Accelerator, names: [&str; 4]) -> String {
    let mut s: String = mods(a, names).iter().map(|m| format!("<{m}>")).collect();
    s.push_str(&a.key);
    s
}

/// Linux input event code name for Wayfire (`KEY_A`, `KEY_F12`, …).
fn evdev_key(key: &str) -> Option<String> {
    let named = match key {
        // The Print Screen key sends KEY_SYSRQ (KEY_PRINT is a different, rare key).
        "Print" => "KEY_SYSRQ",
        "space" => "KEY_SPACE",
        "Return" => "KEY_ENTER",
        "Escape" => "KEY_ESC",
        "Tab" => "KEY_TAB",
        "BackSpace" => "KEY_BACKSPACE",
        "Insert" => "KEY_INSERT",
        "Delete" => "KEY_DELETE",
        "Home" => "KEY_HOME",
        "End" => "KEY_END",
        "Page_Up" => "KEY_PAGEUP",
        "Page_Down" => "KEY_PAGEDOWN",
        "Left" => "KEY_LEFT",
        "Right" => "KEY_RIGHT",
        "Up" => "KEY_UP",
        "Down" => "KEY_DOWN",
        "Pause" => "KEY_PAUSE",
        "Scroll_Lock" => "KEY_SCROLLLOCK",
        "Menu" => "KEY_COMPOSE",
        "minus" => "KEY_MINUS",
        "equal" => "KEY_EQUAL",
        "comma" => "KEY_COMMA",
        "period" => "KEY_DOT",
        "slash" => "KEY_SLASH",
        "backslash" => "KEY_BACKSLASH",
        "semicolon" => "KEY_SEMICOLON",
        "apostrophe" => "KEY_APOSTROPHE",
        "grave" => "KEY_GRAVE",
        "bracketleft" => "KEY_LEFTBRACE",
        "bracketright" => "KEY_RIGHTBRACE",
        _ => "",
    };
    if !named.is_empty() {
        return Some(named.to_string());
    }
    if key.len() == 1 && key.as_bytes()[0].is_ascii_alphanumeric() {
        return Some(format!("KEY_{}", key.to_ascii_uppercase()));
    }
    key.strip_prefix('F').and_then(|n| n.parse::<u32>().ok()).filter(|n| (1..=24).contains(n)).map(|n| format!("KEY_F{n}"))
}

/// Qt key name for LXQt (`Print`, `A`, `F12`, `Space`).
fn qt_key(key: &str) -> String {
    match key {
        "space" => "Space".into(),
        "Page_Up" => "PgUp".into(),
        "Page_Down" => "PgDown".into(),
        "BackSpace" => "Backspace".into(),
        "Delete" => "Del".into(),
        "Insert" => "Ins".into(),
        "Escape" => "Esc".into(),
        "Scroll_Lock" => "ScrollLock".into(),
        "minus" => "-".into(),
        "equal" => "=".into(),
        "plus" => "+".into(),
        "comma" => ",".into(),
        "period" => ".".into(),
        "slash" => "/".into(),
        "backslash" => "\\".into(),
        "semicolon" => ";".into(),
        "apostrophe" => "'".into(),
        "grave" => "`".into(),
        "bracketleft" => "[".into(),
        "bracketright" => "]".into(),
        k if k.len() == 1 => k.to_ascii_uppercase(),
        k => k.to_string(),
    }
}

/// Append our GSettings list entries to a list key without dropping the user's own
/// (idempotent: entries already present are skipped).
fn gsettings_append(schema: &str, key: &str, entries: &[String]) -> String {
    let items: Vec<String> = entries.iter().map(|e| sh_quote(e)).collect();
    format!(
        "l=$(gsettings get {schema} {key})\nfor e in {items}; do\n  case \"$l\" in\n    *\"'$e'\"*) ;;\n    \"@as []\"|\"[]\") l=\"['$e']\" ;;\n    *) l=\"${{l%]}}, '$e']\" ;;\n  esac\ndone\ngsettings set {schema} {key} \"$l\"\n",
        items = items.join(" ")
    )
}

/// A GVariant string literal, quoted for the shell.
fn gv(s: &str) -> String {
    sh_quote(&format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"")))
}

/// Render the configuration for `binds`.
pub fn render(target: Target, binds: &[Bind]) -> String {
    let mut out = String::new();
    match target {
        Target::Sway | Target::I3 => {
            out.push_str("# Captare\n");
            let exec = if target == Target::I3 { "exec --no-startup-id" } else { "exec" };
            for b in binds {
                let cmd = sh_command(&b.argv);
                let cmd = if target == Target::I3 { i3_quote(cmd) } else { cmd };
                out.push_str(&format!("bindsym {} {exec} {cmd}\n", combo(&b.accel, ["Ctrl", "Mod1", "Shift", "Mod4"], "+", &b.accel.key)));
            }
        }
        Target::HyprlandLua => {
            out.push_str("-- Captare\n");
            for b in binds {
                let keys = combo(&b.accel, ["CTRL", "ALT", "SHIFT", "SUPER"], " + ", &b.accel.key);
                out.push_str(&format!("hl.bind({}, hl.dsp.exec_cmd({}))\n", dq(&keys), dq(&sh_command(&b.argv))));
            }
        }
        Target::Hyprland => {
            out.push_str("# Captare\n");
            for b in binds {
                out.push_str(&format!("bind = {}, {}, exec, {}\n", mods(&b.accel, ["CTRL", "ALT", "SHIFT", "SUPER"]).join(" "), b.accel.key, sh_command(&b.argv).replace('#', "##")));
            }
        }
        Target::Niri => {
            out.push_str("binds {\n    // Captare\n");
            for b in binds {
                let args: Vec<String> = b.argv.iter().map(|a| dq(a)).collect();
                out.push_str(&format!("    {} {{ spawn {}; }}\n", combo(&b.accel, ["Ctrl", "Alt", "Shift", "Super"], "+", &b.accel.key), args.join(" ")));
            }
            out.push_str("}\n");
        }
        Target::Wayfire => {
            out.push_str("[command]\n# Captare\n");
            for (i, b) in binds.iter().enumerate() {
                let Some(key) = evdev_key(&b.accel.key) else {
                    out.push_str(&format!("# {}: no Wayfire key name for {:?}\n", b.label, b.accel.key));
                    continue;
                };
                let m: String = mods(&b.accel, ["<ctrl> ", "<alt> ", "<shift> ", "<super> "]).concat();
                out.push_str(&format!("binding_captare_{i} = {m}{key}\ncommand_captare_{i} = {}\n", sh_command(&b.argv)));
            }
        }
        Target::Labwc => {
            out.push_str("<!-- Captare -->\n");
            for b in binds {
                out.push_str(&format!(
                    "<keybind key=\"{}\">\n  <action name=\"Execute\" command=\"{}\" />\n</keybind>\n",
                    xml_escape(&combo(&b.accel, ["C", "A", "S", "W"], "-", &b.accel.key)),
                    xml_escape(&sh_command(&b.argv))
                ));
            }
        }
        Target::Openbox => {
            out.push_str("<!-- Captare -->\n");
            for b in binds {
                out.push_str(&format!(
                    "<keybind key=\"{}\">\n  <action name=\"Execute\">\n    <command>{}</command>\n  </action>\n</keybind>\n",
                    xml_escape(&combo(&b.accel, ["C", "A", "S", "W"], "-", &b.accel.key)),
                    xml_escape(&sh_command(&b.argv))
                ));
            }
        }
        Target::River => {
            out.push_str("# Captare\n");
            for b in binds {
                let m = mods(&b.accel, ["Control", "Alt", "Shift", "Super"]);
                let m = if m.is_empty() { "None".to_string() } else { m.join("+") };
                out.push_str(&format!("riverctl map normal {m} {} spawn {}\n", b.accel.key, sh_quote(&sh_command(&b.argv))));
            }
        }
        Target::Qtile => {
            out.push_str("# Captare (needs: from libqtile.config import Key; from libqtile.lazy import lazy)\n");
            for b in binds {
                let m: Vec<String> = mods(&b.accel, ["control", "mod1", "shift", "mod4"]).iter().map(|m| dq(m)).collect();
                out.push_str(&format!("Key([{}], {}, lazy.spawn({})),\n", m.join(", "), dq(&b.accel.key), dq(&sh_command(&b.argv))));
            }
        }
        Target::Sxhkd => {
            out.push_str("# Captare\n");
            for b in binds {
                out.push_str(&format!("{}\n    {}\n\n", combo(&b.accel, ["ctrl", "alt", "shift", "super"], " + ", &b.accel.key), sh_command(&b.argv)));
            }
        }
        Target::Xfce => {
            for b in binds {
                let path = format!("/commands/custom/{}", gtk_accel(&b.accel, ["Primary", "Alt", "Shift", "Super"]));
                out.push_str(&format!("xfconf-query -c xfce4-keyboard-shortcuts -p {} -n -t string -s {}\n", sh_quote(&path), sh_quote(&sh_command(&b.argv))));
            }
        }
        Target::Gnome => {
            let base = "/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings";
            let schema = "org.gnome.settings-daemon.plugins.media-keys.custom-keybinding";
            let mut paths = Vec::new();
            for (i, b) in binds.iter().enumerate() {
                let p = format!("{base}/captare{i}/");
                out.push_str(&format!("gsettings set {schema}:{p} name {}\n", gv(&format!("Captare: {}", b.label))));
                out.push_str(&format!("gsettings set {schema}:{p} command {}\n", gv(&sh_command(&b.argv))));
                out.push_str(&format!("gsettings set {schema}:{p} binding {}\n", gv(&gtk_accel(&b.accel, ["Control", "Alt", "Shift", "Super"]))));
                paths.push(p);
            }
            if !paths.is_empty() {
                out.push_str(&gsettings_append("org.gnome.settings-daemon.plugins.media-keys", "custom-keybindings", &paths));
            }
        }
        Target::Cinnamon => {
            let schema = "org.cinnamon.desktop.keybindings.custom-keybinding";
            let mut names = Vec::new();
            for (i, b) in binds.iter().enumerate() {
                let name = format!("captare{i}");
                let p = format!("/org/cinnamon/desktop/keybindings/custom-keybindings/{name}/");
                out.push_str(&format!("gsettings set {schema}:{p} name {}\n", gv(&format!("Captare: {}", b.label))));
                out.push_str(&format!("gsettings set {schema}:{p} command {}\n", gv(&sh_command(&b.argv))));
                let accel = gtk_accel(&b.accel, ["Primary", "Alt", "Shift", "Super"]);
                out.push_str(&format!("gsettings set {schema}:{p} binding {}\n", sh_quote(&format!("['{accel}']"))));
                names.push(name);
            }
            if !names.is_empty() {
                out.push_str(&gsettings_append("org.cinnamon.desktop.keybindings", "custom-list", &names));
            }
        }
        Target::Mate => {
            let schema = "org.mate.control-center.keybinding";
            for (i, b) in binds.iter().enumerate() {
                let p = format!("/org/mate/desktop/keybindings/captare{i}/");
                out.push_str(&format!("gsettings set {schema}:{p} name {}\n", gv(&format!("Captare: {}", b.label))));
                out.push_str(&format!("gsettings set {schema}:{p} action {}\n", gv(&sh_command(&b.argv))));
                out.push_str(&format!("gsettings set {schema}:{p} binding {}\n", gv(&gtk_accel(&b.accel, ["Control", "Alt", "Shift", "Mod4"]))));
            }
        }
        Target::Lxqt => {
            for (i, b) in binds.iter().enumerate() {
                let keys = combo(&b.accel, ["Control", "Alt", "Shift", "Meta"], "+", &qt_key(&b.accel.key)).replace('%', "%25").replace('+', "%2B");
                // QSettings string lists: comma separated, quoted when an item has a comma.
                let exec: Vec<String> = b.argv.iter().map(|a| if a.contains([',', '"']) { dq(a) } else { a.clone() }).collect();
                out.push_str(&format!("[{keys}.{}]\nComment=Captare: {}\nEnabled=true\nExec={}\n\n", 900 + i, b.label, exec.join(", ")));
            }
        }
        Target::Cosmic => {
            out.push_str("{\n    // Captare\n");
            for b in binds {
                let m = mods(&b.accel, ["Ctrl", "Alt", "Shift", "Super"]);
                out.push_str(&format!("    (modifiers: [{}], key: {}): Spawn({}),\n", m.join(", "), dq(&b.accel.key), dq(&sh_command(&b.argv))));
            }
            out.push_str("}\n");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binds() -> Vec<Bind> {
        let b =
            |accel: &str, argv: &[&str], label: &str| Bind { accel: Accelerator::parse(accel).unwrap(), argv: argv.iter().map(|s| s.to_string()).collect(), label: label.into() };
        vec![b("Print", &["captare", "region"], "Capture Region"), b("Ctrl+Shift+4", &["captare", "workflow:My Flow"], "My Flow")]
    }

    #[test]
    fn sway_and_i3() {
        assert_eq!(render(Target::Sway, &binds()), "# Captare\nbindsym Print exec captare region\nbindsym Ctrl+Shift+4 exec captare 'workflow:My Flow'\n");
        assert_eq!(
            render(Target::I3, &binds()),
            "# Captare\nbindsym Print exec --no-startup-id captare region\nbindsym Ctrl+Shift+4 exec --no-startup-id captare 'workflow:My Flow'\n"
        );
        let super_alt = [Bind { accel: Accelerator::parse("Meta+Alt+F12").unwrap(), argv: vec!["/opt/captare".into(), "ocr".into()], label: "OCR".into() }];
        assert_eq!(render(Target::Sway, &super_alt), "# Captare\nbindsym Mod1+Mod4+F12 exec /opt/captare ocr\n");
        // i3 ends a command at a comma or semicolon outside double quotes.
        let i3 = |name: &str| render(Target::I3, &named(name));
        assert_eq!(i3("Crop, upload"), "# Captare\nbindsym Print exec --no-startup-id \"captare 'workflow:Crop, upload'\"\n");
        assert_eq!(i3(r#"a; "b""#), "# Captare\nbindsym Print exec --no-startup-id \"captare 'workflow:a; \\\\\"b\\\\\"'\"\n");
    }

    fn named(workflow: &str) -> [Bind; 1] {
        [Bind { accel: Accelerator::parse("Print").unwrap(), argv: vec!["captare".into(), format!("workflow:{workflow}")], label: workflow.into() }]
    }

    #[test]
    fn hyprland() {
        assert_eq!(render(Target::Hyprland, &binds()), "# Captare\nbind = , Print, exec, captare region\nbind = CTRL SHIFT, 4, exec, captare 'workflow:My Flow'\n");
        // A single # starts a comment.
        assert_eq!(render(Target::Hyprland, &named("Issue #1")), "# Captare\nbind = , Print, exec, captare 'workflow:Issue ##1'\n");
        // Checked against Hyprland 0.57 (`hyprctl binds` lists them, the keys run the commands).
        assert_eq!(
            render(Target::HyprlandLua, &binds()),
            "-- Captare\nhl.bind(\"Print\", hl.dsp.exec_cmd(\"captare region\"))\nhl.bind(\"CTRL + SHIFT + 4\", hl.dsp.exec_cmd(\"captare 'workflow:My Flow'\"))\n"
        );
    }

    #[test]
    fn niri() {
        assert_eq!(
            render(Target::Niri, &binds()),
            "binds {\n    // Captare\n    Print { spawn \"captare\" \"region\"; }\n    Ctrl+Shift+4 { spawn \"captare\" \"workflow:My Flow\"; }\n}\n"
        );
    }

    #[test]
    fn wayfire() {
        assert_eq!(
            render(Target::Wayfire, &binds()),
            "[command]\n# Captare\nbinding_captare_0 = KEY_SYSRQ\ncommand_captare_0 = captare region\nbinding_captare_1 = <ctrl> <shift> KEY_4\ncommand_captare_1 = captare 'workflow:My Flow'\n"
        );
        assert_eq!(evdev_key("a").as_deref(), Some("KEY_A"));
        assert_eq!(evdev_key("F12").as_deref(), Some("KEY_F12"));
        assert_eq!(evdev_key("plus"), None);
    }

    #[test]
    fn labwc_and_openbox() {
        assert_eq!(
            render(Target::Labwc, &binds()),
            "<!-- Captare -->\n<keybind key=\"Print\">\n  <action name=\"Execute\" command=\"captare region\" />\n</keybind>\n<keybind key=\"C-S-4\">\n  <action name=\"Execute\" command=\"captare &apos;workflow:My Flow&apos;\" />\n</keybind>\n"
        );
        assert_eq!(
            render(Target::Openbox, &binds()),
            "<!-- Captare -->\n<keybind key=\"Print\">\n  <action name=\"Execute\">\n    <command>captare region</command>\n  </action>\n</keybind>\n<keybind key=\"C-S-4\">\n  <action name=\"Execute\">\n    <command>captare &apos;workflow:My Flow&apos;</command>\n  </action>\n</keybind>\n"
        );
    }

    #[test]
    fn river() {
        assert_eq!(
            render(Target::River, &binds()),
            "# Captare\nriverctl map normal None Print spawn 'captare region'\nriverctl map normal Control+Shift 4 spawn 'captare '\\''workflow:My Flow'\\'''\n"
        );
    }

    #[test]
    fn qtile() {
        assert_eq!(
            render(Target::Qtile, &binds()),
            "# Captare (needs: from libqtile.config import Key; from libqtile.lazy import lazy)\nKey([], \"Print\", lazy.spawn(\"captare region\")),\nKey([\"control\", \"shift\"], \"4\", lazy.spawn(\"captare 'workflow:My Flow'\")),\n"
        );
    }

    #[test]
    fn sxhkd() {
        assert_eq!(render(Target::Sxhkd, &binds()), "# Captare\nPrint\n    captare region\n\nctrl + shift + 4\n    captare 'workflow:My Flow'\n\n");
    }

    #[test]
    fn xfce() {
        assert_eq!(
            render(Target::Xfce, &binds()),
            "xfconf-query -c xfce4-keyboard-shortcuts -p /commands/custom/Print -n -t string -s 'captare region'\nxfconf-query -c xfce4-keyboard-shortcuts -p '/commands/custom/<Primary><Shift>4' -n -t string -s 'captare '\\''workflow:My Flow'\\'''\n"
        );
    }

    #[test]
    fn gnome() {
        let s = render(Target::Gnome, &binds()[..1]);
        assert_eq!(
            s,
            "gsettings set org.gnome.settings-daemon.plugins.media-keys.custom-keybinding:/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/captare0/ name '\"Captare: Capture Region\"'\n\
             gsettings set org.gnome.settings-daemon.plugins.media-keys.custom-keybinding:/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/captare0/ command '\"captare region\"'\n\
             gsettings set org.gnome.settings-daemon.plugins.media-keys.custom-keybinding:/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/captare0/ binding '\"Print\"'\n\
             l=$(gsettings get org.gnome.settings-daemon.plugins.media-keys custom-keybindings)\n\
             for e in /org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/captare0/; do\n  case \"$l\" in\n    *\"'$e'\"*) ;;\n    \"@as []\"|\"[]\") l=\"['$e']\" ;;\n    *) l=\"${l%]}, '$e']\" ;;\n  esac\ndone\n\
             gsettings set org.gnome.settings-daemon.plugins.media-keys custom-keybindings \"$l\"\n"
        );
        let s = render(Target::Gnome, &binds());
        assert!(s.contains("captare1/ binding '\"<Control><Shift>4\"'"), "{s}");
        assert!(s.contains("captare1/ command '\"captare '\\''workflow:My Flow'\\''\"'"), "{s}");
    }

    /// The list-append script keeps existing entries and is idempotent (run with sh).
    #[test]
    fn gsettings_append_script_runs() {
        if crate::services::which("sh").is_none() {
            return;
        }
        let script = gsettings_append("s", "k", &["/a/captare0/".to_string(), "/a/captare1/".to_string()]);
        let run = |current: &str| {
            let fake = format!("gsettings() {{ if [ \"$1\" = get ]; then echo \"{current}\"; else printf '%s' \"$4\"; fi; }}\n{script}");
            let out = std::process::Command::new("sh").arg("-c").arg(fake).output().unwrap();
            String::from_utf8(out.stdout).unwrap()
        };
        assert_eq!(run("@as []"), "['/a/captare0/', '/a/captare1/']");
        assert_eq!(run("['/x/custom0/']"), "['/x/custom0/', '/a/captare0/', '/a/captare1/']");
        assert_eq!(run("['/a/captare0/', '/a/captare1/']"), "['/a/captare0/', '/a/captare1/']");
    }

    #[test]
    fn cinnamon_and_mate() {
        let s = render(Target::Cinnamon, &binds());
        assert!(s.contains("custom-keybindings/captare1/ binding '['\\''<Primary><Shift>4'\\'']'"), "{s}");
        assert!(s.contains("gsettings get org.cinnamon.desktop.keybindings custom-list"), "{s}");
        assert!(s.contains("for e in captare0 captare1; do"), "{s}");
        let s = render(Target::Mate, &binds());
        assert!(s.contains("gsettings set org.mate.control-center.keybinding:/org/mate/desktop/keybindings/captare0/ action '\"captare region\"'"), "{s}");
        assert!(s.contains("captare1/ binding '\"<Control><Shift>4\"'"), "{s}");
    }

    #[test]
    fn lxqt() {
        assert_eq!(
            render(Target::Lxqt, &binds()),
            "[Print.900]\nComment=Captare: Capture Region\nEnabled=true\nExec=captare, region\n\n[Control%2BShift%2B4.901]\nComment=Captare: My Flow\nEnabled=true\nExec=captare, workflow:My Flow\n\n"
        );
    }

    #[test]
    fn cosmic() {
        assert_eq!(
            render(Target::Cosmic, &binds()),
            "{\n    // Captare\n    (modifiers: [], key: \"Print\"): Spawn(\"captare region\"),\n    (modifiers: [Ctrl, Shift], key: \"4\"): Spawn(\"captare 'workflow:My Flow'\"),\n}\n"
        );
    }

    #[test]
    fn every_desktop_maps_to_a_format() {
        assert_eq!(Target::for_desktop(Desktop::Bspwm, false), Some(Target::Sxhkd));
        assert_eq!(Target::for_desktop(Desktop::Lxqt, true), Some(Target::Labwc));
        assert_eq!(Target::for_desktop(Desktop::Lxqt, false), Some(Target::Lxqt));
        assert_eq!(Target::for_desktop(Desktop::Lxde, false), Some(Target::Openbox));
        assert_eq!(Target::for_desktop(Desktop::Budgie, false), Some(Target::Gnome));
        assert_eq!(Target::for_desktop(Desktop::Qtile, true), Some(Target::Qtile));
        assert_eq!(Target::for_desktop(Desktop::Kde, true), None);
        for t in Target::ALL {
            assert!(!render(*t, &binds()).is_empty());
        }
    }

    #[test]
    fn quoting() {
        assert_eq!(sh_quote("region"), "region");
        assert_eq!(sh_quote("/usr/bin/captare"), "/usr/bin/captare");
        assert_eq!(sh_quote("it's"), "'it'\\''s'");
        assert_eq!(sh_quote(""), "''");
        assert_eq!(sh_quote("$(rm -rf ~)"), "'$(rm -rf ~)'");
    }
}
