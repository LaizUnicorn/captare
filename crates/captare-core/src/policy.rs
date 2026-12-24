//! What an administrator turned off for everyone on the computer. The user's own settings
//! stay as they are, and count again when the rule goes.
//!
//! Windows: `DWORD` values of 1 under `HKLM\SOFTWARE\Policies\Captare`. Elsewhere: lines
//! such as `DisableUploads = true` in `/etc/captare/policy.toml`.

use std::sync::OnceLock;

/// Read once, when Captare starts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Policy {
    /// Nothing is uploaded, shortened or shared.
    pub no_uploads: bool,
    /// Captare doesn't look for updates or install them.
    pub no_updates: bool,
}

impl Policy {
    fn read(on: impl Fn(&str) -> bool) -> Policy {
        Policy { no_uploads: on("DisableUploads"), no_updates: on("DisableUpdates") }
    }
}

pub fn get() -> Policy {
    static POLICY: OnceLock<Policy> = OnceLock::new();
    *POLICY.get_or_init(|| {
        let p = system();
        if p != Policy::default() {
            log::info!("turned off by the administrator: {p:?}");
        }
        p
    })
}

#[cfg(windows)]
fn system() -> Policy {
    use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RegGetValueW};
    use windows::core::{HSTRING, w};
    Policy::read(|name| {
        let (mut value, mut size) = (0u32, 4u32);
        // SAFETY: `value` is a DWORD and `size` its size in bytes.
        let r = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, w!(r"SOFTWARE\Policies\Captare"), &HSTRING::from(name), RRF_RT_REG_DWORD, None, Some((&raw mut value).cast()), Some(&mut size)) };
        r.is_ok() && value == 1
    })
}

#[cfg(not(windows))]
fn system() -> Policy {
    let path = "/etc/captare/policy.toml";
    match std::fs::read_to_string(path) {
        Ok(text) => from_text(&text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Policy::default(),
        Err(e) => {
            log::warn!("{path} can't be read: {e}");
            Policy::default()
        }
    }
}

#[cfg(any(not(windows), test))]
fn from_text(text: &str) -> Policy {
    let t = text.parse::<toml::Table>().unwrap_or_else(|e| {
        log::warn!("the administrator's rules can't be read: {e}");
        toml::Table::new()
    });
    Policy::read(|name| t.get(name).and_then(toml::Value::as_bool) == Some(true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_are_read_from_the_file() {
        assert_eq!(from_text("DisableUploads = true\n"), Policy { no_uploads: true, no_updates: false });
        assert_eq!(from_text("DisableUploads = false\nDisableUpdates = true\nOther = 1\n"), Policy { no_uploads: false, no_updates: true });
        for t in ["", "nonsense", "DisableUploads = 1"] {
            assert_eq!(from_text(t), Policy::default(), "{t}");
        }
    }
}
