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

    /// The Qt key combination (`Qt::Key | Qt::KeyboardModifiers`, as `QKeyCombination::
    /// toCombined()`) that KDE's kglobalaccel stores for this accelerator.
    ///
    /// KDE records Shift with a digit or a punctuation key as the shifted symbol without
    /// Shift (Ctrl+Shift+4 is "Ctrl+$": KKeyServer::isShiftAsModifierAllowed), and KWin
    /// matches key presses that way, so the same is done here (US layout). Shift stays a
    /// modifier with letters and named keys (Meta+Shift+T, Shift+Print).
    pub fn to_qt(&self) -> Option<i32> {
        let mut key = qt_key(&self.key)?;
        let mut mods = self.mods;
        if mods.shift
            && let Some(&(_, shifted)) = SHIFTED.iter().find(|(base, _)| *base == self.key)
        {
            key = shifted;
            mods.shift = false;
        }
        Some(key | qt_mods(mods))
    }

    /// The accelerator for a Qt key combination from kglobalaccel, or `None` for keys
    /// Captare has no name for (media keys, keypad keys, symbols of other layouts).
    pub fn from_qt(combined: i32) -> Option<Accelerator> {
        if combined & QT_KEYPAD != 0 {
            return None;
        }
        let mut mods = Mods {
            shift: combined & QT_SHIFT != 0,
            ctrl: combined & QT_CTRL != 0,
            alt: combined & QT_ALT != 0,
            meta: combined & QT_META != 0,
        };
        let code = combined & !QT_MOD_MASK;
        let key = match code {
            // Alt+Print arrives as SysReq; Shift+Tab as Backtab.
            0x0100_000a => "Print".to_string(),
            0x0100_0002 => {
                mods.shift = true;
                "Tab".to_string()
            }
            0x41..=0x5a => ((code as u8) as char).to_ascii_lowercase().to_string(),
            _ => match SHIFTED.iter().find(|(_, s)| *s == code) {
                // "+" is both the plus key and Shift+=; KDE can't tell them apart either.
                Some((base, _)) => {
                    mods.shift = true;
                    (*base).to_string()
                }
                None => QT_KEYS.iter().find(|(_, q)| *q == code).map(|(k, _)| (*k).to_string()).or_else(|| match code {
                    0x30..=0x39 => Some(((code as u8) as char).to_string()),
                    0x0100_0030..=0x0100_0052 => Some(format!("F{}", code - 0x0100_0030 + 1)),
                    _ => None,
                })?,
            },
        };
        Some(Accelerator { mods, key })
    }
}

const QT_SHIFT: i32 = 0x0200_0000;
const QT_CTRL: i32 = 0x0400_0000;
const QT_ALT: i32 = 0x0800_0000;
const QT_META: i32 = 0x1000_0000;
const QT_KEYPAD: i32 = 0x2000_0000;
/// Qt::KeyboardModifierMask (Shift, Ctrl, Alt, Meta, Keypad, GroupSwitch).
const QT_MOD_MASK: i32 = 0x7e00_0000;

fn qt_mods(m: Mods) -> i32 {
    [(m.shift, QT_SHIFT), (m.ctrl, QT_CTRL), (m.alt, QT_ALT), (m.meta, QT_META)].into_iter().filter(|(on, _)| *on).map(|(_, v)| v).sum()
}

/// Qt::Key values of the named keys (and of the unshifted punctuation keys, which are
/// their ASCII codes).
const QT_KEYS: &[(&str, i32)] = &[
    ("Escape", 0x0100_0000),
    ("Tab", 0x0100_0001),
    ("BackSpace", 0x0100_0003),
    ("Return", 0x0100_0004),
    ("Insert", 0x0100_0006),
    ("Delete", 0x0100_0007),
    ("Pause", 0x0100_0008),
    ("Print", 0x0100_0009),
    ("Home", 0x0100_0010),
    ("End", 0x0100_0011),
    ("Left", 0x0100_0012),
    ("Up", 0x0100_0013),
    ("Right", 0x0100_0014),
    ("Down", 0x0100_0015),
    ("Page_Up", 0x0100_0016),
    ("Page_Down", 0x0100_0017),
    ("Scroll_Lock", 0x0100_0026),
    ("Menu", 0x0100_0055),
    ("space", 0x20),
    ("apostrophe", 0x27),
    ("comma", 0x2c),
    ("minus", 0x2d),
    ("period", 0x2e),
    ("slash", 0x2f),
    ("semicolon", 0x3b),
    ("equal", 0x3d),
    ("bracketleft", 0x5b),
    ("backslash", 0x5c),
    ("bracketright", 0x5d),
    ("grave", 0x60),
];

/// Base key → the symbol Shift gives on a US layout (its Qt::Key, the ASCII code).
const SHIFTED: &[(&str, i32)] = &[
    ("1", 0x21),
    ("2", 0x40),
    ("3", 0x23),
    ("4", 0x24),
    ("5", 0x25),
    ("6", 0x5e),
    ("7", 0x26),
    ("8", 0x2a),
    ("9", 0x28),
    ("0", 0x29),
    ("minus", 0x5f),
    ("equal", 0x2b),
    ("bracketleft", 0x7b),
    ("bracketright", 0x7d),
    ("backslash", 0x7c),
    ("semicolon", 0x3a),
    ("apostrophe", 0x22),
    ("comma", 0x3c),
    ("period", 0x3e),
    ("slash", 0x3f),
    ("grave", 0x7e),
];

fn qt_key(key: &str) -> Option<i32> {
    if let Some((_, q)) = QT_KEYS.iter().find(|(k, _)| *k == key) {
        return Some(*q);
    }
    if key == "plus" {
        return Some(0x2b);
    }
    if key.len() == 1 {
        let c = key.as_bytes()[0];
        if c.is_ascii_alphanumeric() {
            return Some(c.to_ascii_uppercase() as i32);
        }
    }
    let n: i32 = key.strip_prefix('F')?.parse().ok()?;
    (1..=35).contains(&n).then(|| 0x0100_0030 + n - 1)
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

    fn qt(s: &str) -> i32 {
        Accelerator::parse(s).unwrap().to_qt().unwrap()
    }

    #[test]
    fn qt_key_codes_match_what_kde_stores() {
        // Values as QKeySequence("…")[0].toCombined() gives them.
        assert_eq!(qt("Print"), 0x0100_0009);
        assert_eq!(qt("Ctrl+Print"), 0x0400_0000 | 0x0100_0009);
        assert_eq!(qt("Meta+Shift+Print"), 0x1000_0000 | 0x0200_0000 | 0x0100_0009);
        assert_eq!(qt("Meta+Shift+T"), 0x1000_0000 | 0x0200_0000 | 0x54);
        assert_eq!(qt("Alt+F12"), 0x0800_0000 | 0x0100_003b);
        assert_eq!(qt("F1"), 0x0100_0030);
        assert_eq!(qt("F35"), 0x0100_0052);
        assert_eq!(qt("Ctrl+Alt+PageUp"), 0x0400_0000 | 0x0800_0000 | 0x0100_0016);
        assert_eq!(qt("Ctrl+Space"), 0x0400_0000 | 0x20);
        assert_eq!(qt("Ctrl+7"), 0x0400_0000 | 0x37);
        // Shift + digit / punctuation: the shifted symbol, as KDE's recorder stores it.
        assert_eq!(qt("Ctrl+Shift+4"), 0x0400_0000 | 0x24);
        assert_eq!(qt("Ctrl+Shift+minus"), 0x0400_0000 | 0x5f);
        assert_eq!(qt("Shift+slash"), 0x3f);
        assert_eq!(qt("Ctrl++"), 0x0400_0000 | 0x2b);
    }

    #[test]
    fn qt_round_trips() {
        for s in [
            "Print", "Ctrl+Print", "Alt+Print", "Shift+Print", "Meta+Shift+Print", "Ctrl+Shift+Z", "Meta+Shift+T", "Ctrl+Alt+Shift+Meta+F5", "F24", "Ctrl+Shift+4", "Ctrl+Shift+1",
            "Ctrl+Shift+0", "Alt+grave", "Ctrl+Shift+grave", "Ctrl+bracketleft", "Ctrl+Shift+bracketright", "Escape", "Ctrl+Return", "Ctrl+BackSpace", "Ctrl+Delete", "Ctrl+Home",
            "Shift+End", "Ctrl+Left", "Ctrl+Up", "Ctrl+Right", "Ctrl+Down", "Ctrl+PageDown", "Pause", "ScrollLock", "Menu", "Ctrl+Insert", "Ctrl+Tab", "Ctrl+comma", "Ctrl+period",
            "Ctrl+semicolon", "Ctrl+apostrophe", "Ctrl+backslash", "Ctrl+slash", "Ctrl+equal", "Ctrl+minus", "Ctrl+Space", "Meta+9",
        ] {
            let a = Accelerator::parse(s).unwrap();
            assert_eq!(Accelerator::from_qt(a.to_qt().unwrap()), Some(a), "{s}");
        }
    }

    #[test]
    fn qt_keys_from_kde() {
        let from = |q: i32| Accelerator::from_qt(q).map(|a| a.to_config());
        // Ctrl+$ as KDE stores Ctrl+Shift+4.
        assert_eq!(from(0x0400_0000 | 0x24).as_deref(), Some("Ctrl+Shift+4"));
        // Alt+SysReq is Alt+Print; Shift+Backtab is Shift+Tab.
        assert_eq!(from(0x0800_0000 | 0x0100_000a).as_deref(), Some("Alt+Print"));
        assert_eq!(from(0x0200_0000 | 0x0100_0002).as_deref(), Some("Shift+Tab"));
        assert_eq!(from(0x0100_0002).as_deref(), Some("Shift+Tab"));
        // "+" reads back as Shift+= (the key that makes it on a US layout).
        assert_eq!(from(0x0400_0000 | 0x2b).as_deref(), Some("Ctrl+Shift+equal"));
        assert_eq!(Accelerator::parse("Ctrl+Shift+equal").unwrap().to_qt(), Accelerator::parse("Ctrl++").unwrap().to_qt());
        // Keys Captare has no name for.
        assert_eq!(from(0x0100_0080), None); // Qt::Key_VolumeDown
        assert_eq!(from(0x2000_0000 | 0x35), None); // keypad 5
        assert_eq!(from(0x0100_0005), None); // keypad Enter
        assert_eq!(from(0x00e9), None); // é
        assert_eq!(from(0), None);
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
