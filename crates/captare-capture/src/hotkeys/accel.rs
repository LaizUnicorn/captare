//! Accelerator strings such as `"Ctrl+Shift+4"`, `"Meta+Print"`, `"Alt+F12"`.

use anyhow::{bail, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub struct Mods {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub meta: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Accelerator {
    pub mods: Mods,
    /// Canonical key name (XKB keysym spelling): `"a"`, `"4"`, `"F12"`, `"Print"`, `"space"`, …
    pub key: String,
}

const KEY_ALIASES: &[(&str, &str)] = &[
    ("printscreen", "Print"),
    ("prtsc", "Print"),
    ("print", "Print"),
    ("sysrq", "Print"),
    ("space", "space"),
    ("enter", "Return"),
    ("return", "Return"),
    ("esc", "Escape"),
    ("escape", "Escape"),
    ("tab", "Tab"),
    ("backspace", "BackSpace"),
    ("insert", "Insert"),
    ("ins", "Insert"),
    ("delete", "Delete"),
    ("del", "Delete"),
    ("home", "Home"),
    ("end", "End"),
    ("pageup", "Page_Up"),
    ("pgup", "Page_Up"),
    ("pagedown", "Page_Down"),
    ("pgdn", "Page_Down"),
    ("left", "Left"),
    ("right", "Right"),
    ("up", "Up"),
    ("down", "Down"),
    ("pause", "Pause"),
    ("scrolllock", "Scroll_Lock"),
    ("menu", "Menu"),
    ("minus", "minus"),
    ("-", "minus"),
    ("equal", "equal"),
    ("=", "equal"),
    ("comma", "comma"),
    (",", "comma"),
    ("period", "period"),
    (".", "period"),
    ("slash", "slash"),
    ("/", "slash"),
    ("backslash", "backslash"),
    ("\\", "backslash"),
    ("semicolon", "semicolon"),
    (";", "semicolon"),
    ("apostrophe", "apostrophe"),
    ("'", "apostrophe"),
    ("grave", "grave"),
    ("`", "grave"),
    ("bracketleft", "bracketleft"),
    ("[", "bracketleft"),
    ("bracketright", "bracketright"),
    ("]", "bracketright"),
];

impl Accelerator {
    pub fn parse(s: &str) -> Result<Accelerator> {
        let mut mods = Mods::default();
        let mut key: Option<String> = None;
        // Split on '+' but allow a literal "+" key at the end ("Ctrl++").
        let parts: Vec<&str> = if let Some(stripped) = s.strip_suffix("++") {
            let mut v: Vec<&str> = stripped.split('+').collect();
            v.push("plus");
            v
        } else {
            s.split('+').collect()
        };
        for raw in parts {
            let p = raw.trim();
            if p.is_empty() {
                bail!("empty component in accelerator {s:?}");
            }
            match p.to_ascii_lowercase().as_str() {
                "ctrl" | "control" | "primary" => mods.ctrl = true,
                "alt" | "option" | "opt" => mods.alt = true,
                "shift" => mods.shift = true,
                "meta" | "super" | "win" | "logo" | "cmd" | "command" => mods.meta = true,
                other => {
                    if key.is_some() {
                        bail!("accelerator {s:?} has more than one key");
                    }
                    key = Some(canonical_key(other, p)?);
                }
            }
        }
        let key = key.ok_or_else(|| anyhow::anyhow!("accelerator {s:?} has no key"))?;
        Ok(Accelerator { mods, key })
    }

    /// Format for `org.freedesktop.portal.GlobalShortcuts` `preferred_trigger`
    /// (XDG shortcuts spec: `CTRL+SHIFT+a`, `LOGO+Print`).
    pub fn to_portal(&self) -> String {
        let mut out = String::new();
        if self.mods.ctrl {
            out.push_str("CTRL+");
        }
        if self.mods.alt {
            out.push_str("ALT+");
        }
        if self.mods.shift {
            out.push_str("SHIFT+");
        }
        if self.mods.meta {
            out.push_str("LOGO+");
        }
        out.push_str(&self.key);
        out
    }

    /// The spelling saved in the settings: modifiers in a fixed order, letters upper-case
    /// (`"Ctrl+Shift+Z"`, `"Alt+Print"`); it parses back to the same accelerator.
    pub fn to_config(&self) -> String {
        let mut parts: Vec<String> = self.mod_names(["Ctrl", "Alt", "Shift", "Meta"]).into_iter().map(String::from).collect();
        // "Page_Up" and the like are written without the underscore, the way they parse.
        parts.push(if self.key.chars().count() == 1 { self.key.to_uppercase() } else { self.key.replace('_', "") });
        parts.join("+")
    }

    /// For people, as ShareX shows it: `"Ctrl + Shift + Z"`, `"Print Screen"`, the Windows
    /// key as "Win" on Windows and "Cmd" on macOS.
    pub fn display(&self) -> String {
        let meta = if cfg!(windows) {
            "Win"
        } else if cfg!(target_os = "macos") {
            "Cmd"
        } else {
            "Meta"
        };
        let mut parts: Vec<String> = self.mod_names(["Ctrl", "Alt", "Shift", meta]).into_iter().map(String::from).collect();
        let key = match self.key.as_str() {
            "Print" => "Print Screen",
            "Page_Up" => "Page Up",
            "Page_Down" => "Page Down",
            "Scroll_Lock" => "Scroll Lock",
            "BackSpace" => "Backspace",
            "Return" => "Enter",
            "space" => "Space",
            "minus" => "-",
            "equal" => "=",
            "plus" => "+",
            "comma" => ",",
            "period" => ".",
            "slash" => "/",
            "backslash" => "\\",
            "semicolon" => ";",
            "apostrophe" => "'",
            "grave" => "`",
            "bracketleft" => "[",
            "bracketright" => "]",
            k if k.chars().count() == 1 => return parts.into_iter().chain([k.to_uppercase()]).collect::<Vec<_>>().join(" + "),
            k => k,
        };
        parts.push(key.to_string());
        parts.join(" + ")
    }

    fn mod_names(&self, names: [&'static str; 4]) -> Vec<&'static str> {
        [self.mods.ctrl, self.mods.alt, self.mods.shift, self.mods.meta].into_iter().zip(names).filter(|(on, _)| *on).map(|(_, n)| n).collect()
    }

    /// X11 keysym value.
    pub fn keysym(&self) -> Option<u32> {
        keysym(&self.key)
    }
}

fn canonical_key(lower: &str, original: &str) -> Result<String> {
    if let Some((_, k)) = KEY_ALIASES.iter().find(|(a, _)| *a == lower) {
        return Ok((*k).to_string());
    }
    if lower == "plus" {
        return Ok("plus".into());
    }
    if lower.len() == 1 {
        let c = lower.chars().next().unwrap();
        if c.is_ascii_alphanumeric() {
            return Ok(c.to_string());
        }
    }
    if let Some(n) = lower.strip_prefix('f').and_then(|n| n.parse::<u32>().ok())
        && (1..=35).contains(&n)
    {
        return Ok(format!("F{n}"));
    }
    bail!("unknown key {original:?}")
}

/// XKB keysym for a canonical key name.
pub fn keysym(key: &str) -> Option<u32> {
    let named = match key {
        "Print" => 0xff61,
        "space" => 0x20,
        "Return" => 0xff0d,
        "Escape" => 0xff1b,
        "Tab" => 0xff09,
        "BackSpace" => 0xff08,
        "Insert" => 0xff63,
        "Delete" => 0xffff,
        "Home" => 0xff50,
        "End" => 0xff57,
        "Page_Up" => 0xff55,
        "Page_Down" => 0xff56,
        "Left" => 0xff51,
        "Up" => 0xff52,
        "Right" => 0xff53,
        "Down" => 0xff54,
        "Pause" => 0xff13,
        "Scroll_Lock" => 0xff14,
        "Menu" => 0xff67,
        "minus" => 0x2d,
        "equal" => 0x3d,
        "plus" => 0x2b,
        "comma" => 0x2c,
        "period" => 0x2e,
        "slash" => 0x2f,
        "backslash" => 0x5c,
        "semicolon" => 0x3b,
        "apostrophe" => 0x27,
        "grave" => 0x60,
        "bracketleft" => 0x5b,
        "bracketright" => 0x5d,
        _ => 0,
    };
    if named != 0 {
        return Some(named);
    }
    if key.len() == 1 {
        let c = key.as_bytes()[0];
        if c.is_ascii_alphanumeric() {
            return Some(c.to_ascii_lowercase() as u32);
        }
    }
    let n: u32 = key.strip_prefix('F')?.parse().ok()?;
    (1..=35).contains(&n).then(|| 0xffbe + n - 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_and_display_spellings() {
        let a = Accelerator::parse("shift+ctrl+z").unwrap();
        assert_eq!(a.to_config(), "Ctrl+Shift+Z");
        assert_eq!(Accelerator::parse(&a.to_config()).unwrap(), a);
        assert_eq!(a.display(), "Ctrl + Shift + Z");
        let p = Accelerator::parse("Alt+printscreen").unwrap();
        assert_eq!((p.to_config().as_str(), p.display().as_str()), ("Alt+Print", "Alt + Print Screen"));
        assert_eq!(Accelerator::parse("ScrollLock").unwrap().display(), "Scroll Lock");
        let pg = Accelerator::parse("ctrl+pageup").unwrap();
        assert_eq!(pg.to_config(), "Ctrl+PageUp");
        assert_eq!(Accelerator::parse(&pg.to_config()).unwrap(), pg);
        assert_eq!(pg.display(), "Ctrl + Page Up");
    }

    #[test]
    fn parse_and_convert() {
        let a = Accelerator::parse("Ctrl+Shift+4").unwrap();
        assert_eq!(a.to_portal(), "CTRL+SHIFT+4");
        assert_eq!(a.keysym(), Some(0x34));
        let a = Accelerator::parse("Meta+Shift+T").unwrap();
        assert_eq!(a.to_portal(), "SHIFT+LOGO+t");
        assert_eq!(a.keysym(), Some(0x74));
        let a = Accelerator::parse("Print").unwrap();
        assert_eq!((a.to_portal().as_str(), a.keysym()), ("Print", Some(0xff61)));
        assert_eq!(Accelerator::parse("alt+f12").unwrap().to_portal(), "ALT+F12");
        assert_eq!(Accelerator::parse("F1").unwrap().keysym(), Some(0xffbe));
        assert_eq!(Accelerator::parse("Ctrl++").unwrap().key, "plus");
        assert!(Accelerator::parse("Ctrl+").is_err());
        assert!(Accelerator::parse("Ctrl+A+B").is_err());
        assert!(Accelerator::parse("Ctrl+Bogus").is_err());
    }
}
