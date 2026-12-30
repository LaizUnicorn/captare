//! Windows shell integration (ShareX's "Integration" settings): "Upload with Captare" and
//! "Edit with Captare" in Explorer's right-click menu, a Send To entry, and opening
//! `.sxcu` custom uploader files with Captare. Everything is per user (HKCU and the
//! user's Send To folder); no admin rights. Other systems: [`supported`] is false and the
//! setters fail.

use std::path::{Path, PathBuf};

use anyhow::Result;

/// The pieces of integration, each switched on and off on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Integration {
    /// "Upload with Captare" on every file, "Edit with Captare" on pictures.
    ContextMenu,
    /// Captare in Explorer's Send To menu (uploads the files).
    SendTo,
    /// Double-clicking a `.sxcu` file imports it as a custom uploader.
    Sxcu,
}

/// Where the integration is written: the classes key under HKCU and the Send To folder.
/// Tests point these somewhere harmless.
#[derive(Debug, Clone)]
pub struct Places {
    /// Registry path under HKCU, normally `Software\Classes`.
    pub classes: String,
    pub send_to: PathBuf,
}

impl Default for Places {
    fn default() -> Self {
        let send_to = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_default().join("Microsoft").join("Windows").join("SendTo");
        Self { classes: "Software\\Classes".into(), send_to }
    }
}

/// The words Explorer shows (translated by the caller).
#[derive(Debug, Clone, Default)]
pub struct Labels {
    pub upload: String,
    pub edit: String,
    pub sxcu_type: String,
}

/// Where starting with Windows is kept. Tests point these somewhere harmless.
#[derive(Debug, Clone)]
pub struct Startup {
    /// Registry key under HKCU whose values Windows runs at sign-in.
    pub run: String,
    /// The shortcut the installers up to 0.1.9 put in the Startup folder instead.
    pub link: PathBuf,
}

impl Default for Startup {
    fn default() -> Self {
        let programs = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_default().join("Microsoft\\Windows\\Start Menu\\Programs");
        Self { run: "Software\\Microsoft\\Windows\\CurrentVersion\\Run".into(), link: programs.join("Startup\\Captare.lnk") }
    }
}

/// Whether Windows starts Captare at sign-in; `None` when it can't be told.
#[cfg(windows)]
pub fn starts_at_sign_in(s: &Startup) -> Option<bool> {
    if s.link.is_file() {
        return Some(true);
    }
    imp::has_value(&s.run, RUN_VALUE)
}

/// Let Windows run `command` at sign-in, or (`None`) not start Captare any more.
#[cfg(windows)]
pub fn set_start_at_sign_in(command: Option<&str>, s: &Startup) -> Result<()> {
    use anyhow::Context;
    match command {
        Some(c) => imp::write_at(&s.run, &[(RUN_VALUE, c)])?,
        None => imp::delete_value(&s.run, RUN_VALUE)?,
    }
    // Also when switched on: Captare would be started twice.
    match std::fs::remove_file(&s.link) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e).with_context(|| format!("removing {}", s.link.display())),
        _ => Ok(()),
    }
}

/// Take away every entry that starts `exe` or a program that is gone, for uninstalling it.
/// What another copy of Captare made stays.
#[cfg(windows)]
pub fn remove_all(exe: &Path, places: &Places, startup: &Startup) -> Result<()> {
    // Resolved: a shortcut gives the long form of a path made with short (8.3) names.
    let same = |p: &Path| match (p.canonicalize(), exe.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => p.to_string_lossy().eq_ignore_ascii_case(&exe.to_string_lossy()),
    };
    let ours = |p: PathBuf| same(&p) || !p.exists();
    let mut result = Ok(());
    for which in [Integration::ContextMenu, Integration::SendTo, Integration::Sxcu] {
        if program(which, places).is_some_and(ours) {
            result = result.and(set(which, false, exe, &Labels::default(), places));
        }
    }
    if imp::read_at(&startup.run, RUN_VALUE).and_then(|c| program_of(&c)).is_some_and(ours) {
        result = result.and(imp::delete_value(&startup.run, RUN_VALUE));
    }
    result
}

pub fn supported() -> bool {
    cfg!(windows)
}

/// Make the key `path` under HKCU, with `value` as its default value.
#[cfg(windows)]
pub fn write_key(path: &str, value: &str) -> Result<()> {
    imp::write_at(path, &[("", value)])
}

/// Take the key `path` under HKCU away; one that is not there is fine.
#[cfg(windows)]
pub fn delete_key(path: &str) -> Result<()> {
    imp::delete_at(path)
}

// Only the Windows code writes these.
#[cfg(windows)]
const UPLOAD_KEY: &str = "*\\shell\\Captare.Upload";
/// Folders (`*` covers files only); the upload expands the folder's files.
#[cfg(windows)]
const FOLDER_KEY: &str = "Directory\\shell\\Captare.Upload";
/// "Upload with Captare" as the installers up to 0.1.9 wrote it.
#[cfg(windows)]
const OLD_UPLOAD_KEY: &str = "*\\shell\\CaptareUpload";
#[cfg(windows)]
const EDIT_KEY: &str = "SystemFileAssociations\\image\\shell\\Captare.Edit";
#[cfg(windows)]
const RUN_VALUE: &str = "Captare";
#[cfg(windows)]
const SXCU_EXT: &str = ".sxcu";
#[cfg(windows)]
const SXCU_CLASS: &str = "Captare.sxcu";
#[cfg(windows)]
const LINK_NAME: &str = "Captare.lnk";

fn quoted(exe: &Path) -> String {
    format!("\"{}\"", exe.display())
}

/// The command lines Explorer runs, for `exe`.
pub fn upload_command(exe: &Path) -> String {
    format!("{} upload \"%1\"", quoted(exe))
}

pub fn edit_command(exe: &Path) -> String {
    format!("{} edit \"%1\"", quoted(exe))
}

pub fn sxcu_command(exe: &Path) -> String {
    format!("{} \"%1\"", quoted(exe))
}

/// The program a command line starts (the first quoted part).
pub fn program_of(command: &str) -> Option<PathBuf> {
    let rest = command.trim_start().strip_prefix('"')?;
    Some(PathBuf::from(&rest[..rest.find('"')?]))
}

#[cfg(windows)]
mod imp {
    use super::*;
    use anyhow::Context;
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_READ, REG_SZ, RRF_RT_ANY, RRF_RT_REG_SZ, RegCloseKey, RegCreateKeyW, RegDeleteKeyValueW, RegDeleteTreeW, RegGetValueW, RegOpenKeyExW, RegSetValueExW,
    };
    use windows::core::{HSTRING, PCWSTR};

    fn full(places: &Places, sub: &str) -> HSTRING {
        HSTRING::from(format!("{}\\{sub}", places.classes))
    }

    /// Create `sub` and set its values (`""` = the default value).
    pub fn write(places: &Places, sub: &str, values: &[(&str, &str)]) -> Result<()> {
        write_at(&format!("{}\\{sub}", places.classes), values)
    }

    /// [`write`] for a whole path under HKCU.
    pub fn write_at(sub: &str, values: &[(&str, &str)]) -> Result<()> {
        let mut key = HKEY::default();
        // SAFETY: a key under HKCU created for writing and closed below; the values are
        // NUL-terminated UTF-16 buffers that outlive the calls.
        unsafe {
            RegCreateKeyW(HKEY_CURRENT_USER, &HSTRING::from(sub), &mut key).ok().with_context(|| format!("creating {sub}"))?;
            let mut r = Ok(());
            for (name, value) in values {
                let v: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
                let bytes = std::slice::from_raw_parts(v.as_ptr() as *const u8, v.len() * 2);
                let owned = HSTRING::from(*name);
                let name = if name.is_empty() { PCWSTR::null() } else { PCWSTR(owned.as_ptr()) };
                if let Err(e) = RegSetValueExW(key, name, None, REG_SZ, Some(bytes)).ok() {
                    r = Err(e).with_context(|| format!("writing {sub}"));
                    break;
                }
            }
            let _ = RegCloseKey(key);
            r
        }
    }

    pub fn delete(places: &Places, sub: &str) -> Result<()> {
        delete_at(&full(places, sub).to_string())
    }

    /// [`delete`] for a whole path under HKCU.
    pub fn delete_at(path: &str) -> Result<()> {
        // SAFETY: deletes a key tree under HKCU; a missing key is fine.
        let r = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(path)) };
        if r.is_ok() || r.0 == 2 { Ok(()) } else { Err(anyhow::anyhow!("deleting {path}: error {}", r.0)) }
    }

    /// Whether the key at `path` under HKCU has the value `name`; `None` when it can't be read.
    pub fn has_value(path: &str, name: &str) -> Option<bool> {
        // SAFETY: only asks for the value, without a buffer.
        let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, &HSTRING::from(path), &HSTRING::from(name), RRF_RT_ANY, None, None, None) };
        match r.0 {
            0 => Some(true),
            2 => Some(false),
            _ => None,
        }
    }

    pub fn delete_value(path: &str, name: &str) -> Result<()> {
        // SAFETY: deletes one value under HKCU; a missing one is fine.
        let r = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(path), &HSTRING::from(name)) };
        if r.is_ok() || r.0 == 2 { Ok(()) } else { Err(anyhow::anyhow!("deleting {name} in {path}: error {}", r.0)) }
    }

    pub fn exists(places: &Places, sub: &str) -> bool {
        let mut key = HKEY::default();
        // SAFETY: opens a key for reading and closes it.
        unsafe {
            if RegOpenKeyExW(HKEY_CURRENT_USER, &full(places, sub), None, KEY_READ, &mut key).is_ok() {
                let _ = RegCloseKey(key);
                return true;
            }
        }
        false
    }

    /// The default value of `sub`.
    pub fn read(places: &Places, sub: &str) -> Option<String> {
        read_at(&format!("{}\\{sub}", places.classes), "")
    }

    /// [`read`] for a value (`""` = the default one) of a whole path under HKCU.
    pub fn read_at(path: &str, name: &str) -> Option<String> {
        let mut buf = vec![0u16; 2048];
        let mut len = (buf.len() * 2) as u32;
        // SAFETY: reads a string value into a buffer whose size is passed along.
        let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, &HSTRING::from(path), &HSTRING::from(name), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut len)) };
        if r.is_err() {
            return None;
        }
        let n = (len as usize / 2).saturating_sub(1).min(buf.len());
        Some(String::from_utf16_lossy(&buf[..n]))
    }

    /// Tell Explorer that file associations changed (icons, open commands).
    pub fn assoc_changed() {
        use windows::Win32::UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify};
        // SAFETY: a notification with no item pointers.
        unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
    }

    /// Run `f` with COM initialised on this thread.
    fn with_com<T>(f: impl FnOnce() -> Result<T>) -> Result<T> {
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
        // SAFETY: balanced with CoUninitialize when it succeeded.
        let init = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let r = f();
        if init.is_ok() {
            unsafe { CoUninitialize() };
        }
        r
    }

    pub fn write_link(file: &Path, exe: &Path, args: &str, description: &str) -> Result<()> {
        use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile};
        use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
        use windows::core::Interface;
        with_com(|| {
            // SAFETY: COM calls on a freshly created ShellLink object with valid strings.
            unsafe {
                let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
                link.SetPath(&HSTRING::from(exe.as_os_str()))?;
                link.SetArguments(&HSTRING::from(args))?;
                link.SetDescription(&HSTRING::from(description))?;
                link.SetIconLocation(&HSTRING::from(exe.as_os_str()), 0)?;
                if let Some(dir) = exe.parent() {
                    link.SetWorkingDirectory(&HSTRING::from(dir.as_os_str()))?;
                }
                link.cast::<IPersistFile>()?.Save(&HSTRING::from(file.as_os_str()), true)?;
            }
            Ok(())
        })
        .with_context(|| format!("writing {}", file.display()))
    }

    pub fn link_target(file: &Path) -> Option<PathBuf> {
        use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile, STGM_READ};
        use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
        use windows::core::Interface;
        with_com(|| {
            // SAFETY: COM calls on a freshly created ShellLink object; the path buffer's
            // length is the slice's.
            unsafe {
                let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
                link.cast::<IPersistFile>()?.Load(&HSTRING::from(file.as_os_str()), STGM_READ)?;
                let mut buf = [0u16; 1024];
                link.GetPath(&mut buf, std::ptr::null_mut(), 0)?;
                let n = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
                Ok(PathBuf::from(String::from_utf16_lossy(&buf[..n])))
            }
        })
        .ok()
    }
}

/// Whether `which` is on.
pub fn is_on(which: Integration, places: &Places) -> bool {
    #[cfg(windows)]
    {
        match which {
            Integration::ContextMenu => [UPLOAD_KEY, OLD_UPLOAD_KEY].iter().any(|k| imp::exists(places, &format!("{k}\\command"))),
            Integration::SendTo => places.send_to.join(LINK_NAME).is_file(),
            Integration::Sxcu => imp::read(places, SXCU_EXT).as_deref() == Some(SXCU_CLASS) && imp::exists(places, &format!("{SXCU_CLASS}\\shell\\open\\command")),
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (which, places);
        false
    }
}

/// The program `which` starts, when it is on.
pub fn program(which: Integration, places: &Places) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        match which {
            Integration::ContextMenu => [UPLOAD_KEY, OLD_UPLOAD_KEY].iter().find_map(|k| imp::read(places, &format!("{k}\\command"))).and_then(|c| program_of(&c)),
            Integration::SendTo => imp::link_target(&places.send_to.join(LINK_NAME)),
            Integration::Sxcu => imp::read(places, &format!("{SXCU_CLASS}\\shell\\open\\command")).and_then(|c| program_of(&c)),
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (which, places);
        None
    }
}

/// Switch `which` on (pointing at `exe`) or off.
pub fn set(which: Integration, on: bool, exe: &Path, labels: &Labels, places: &Places) -> Result<()> {
    #[cfg(windows)]
    {
        log::debug!("Explorer integration: switching {which:?} {} for {}", if on { "on" } else { "off" }, exe.display());
        let icon = format!("{},0", quoted(exe));
        match (which, on) {
            (Integration::ContextMenu, true) => {
                imp::write(places, UPLOAD_KEY, &[("", &labels.upload), ("Icon", &icon)])?;
                imp::write(places, &format!("{UPLOAD_KEY}\\command"), &[("", &upload_command(exe))])?;
                imp::write(places, FOLDER_KEY, &[("", &labels.upload), ("Icon", &icon)])?;
                imp::write(places, &format!("{FOLDER_KEY}\\command"), &[("", &upload_command(exe))])?;
                imp::write(places, EDIT_KEY, &[("", &labels.edit), ("Icon", &icon)])?;
                imp::write(places, &format!("{EDIT_KEY}\\command"), &[("", &edit_command(exe))])?;
                imp::delete(places, OLD_UPLOAD_KEY)?;
            }
            (Integration::ContextMenu, false) => {
                imp::delete(places, UPLOAD_KEY)?;
                imp::delete(places, OLD_UPLOAD_KEY)?;
                imp::delete(places, FOLDER_KEY)?;
                imp::delete(places, EDIT_KEY)?;
            }
            (Integration::SendTo, true) => {
                std::fs::create_dir_all(&places.send_to)?;
                imp::write_link(&places.send_to.join(LINK_NAME), exe, "upload", &labels.upload)?;
            }
            (Integration::SendTo, false) => match std::fs::remove_file(places.send_to.join(LINK_NAME)) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            },
            (Integration::Sxcu, true) => {
                imp::write(places, SXCU_EXT, &[("", SXCU_CLASS)])?;
                imp::write(places, SXCU_CLASS, &[("", &labels.sxcu_type)])?;
                imp::write(places, &format!("{SXCU_CLASS}\\DefaultIcon"), &[("", &icon)])?;
                imp::write(places, &format!("{SXCU_CLASS}\\shell\\open\\command"), &[("", &sxcu_command(exe))])?;
                imp::assoc_changed();
            }
            (Integration::Sxcu, false) => {
                // Leave `.sxcu` alone when another program (ShareX) owns it now.
                if imp::read(places, SXCU_EXT).as_deref() == Some(SXCU_CLASS) {
                    imp::delete(places, SXCU_EXT)?;
                } else {
                    log::debug!("Explorer integration: .sxcu files belong to another program: left alone");
                }
                imp::delete(places, SXCU_CLASS)?;
                imp::assoc_changed();
            }
        }
        log::info!("Explorer integration: {which:?} is {}", if on { "on" } else { "off" });
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (which, on, exe, labels, places);
        anyhow::bail!("shell integration is only for Windows")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_quote_the_program() {
        let exe = Path::new(r"C:\Program Files\Captare\captare.exe");
        assert_eq!(upload_command(exe), r#""C:\Program Files\Captare\captare.exe" upload "%1""#);
        assert_eq!(program_of(&sxcu_command(exe)).as_deref(), Some(exe));
        assert_eq!(program_of("captare.exe %1"), None);
    }

    #[cfg(windows)]
    #[test]
    fn uninstalling_takes_away_only_its_own_entries() {
        let dir = std::env::temp_dir().join(format!("captare-remove-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (exe, other) = (dir.join("captare.exe"), dir.join("other.exe"));
        std::fs::write(&exe, b"").unwrap();
        std::fs::write(&other, b"").unwrap();
        let root = format!("Software\\CaptareTest{}Remove", std::process::id());
        let places = Places { classes: format!("{root}\\Classes"), send_to: dir.clone() };
        let startup = Startup { run: format!("{root}\\Run"), link: dir.join("Startup.lnk") };
        let labels = Labels { upload: "Upload with Captare".into(), edit: "Edit with Captare".into(), sxcu_type: "ShareX Custom Uploader".into() };
        let all = [Integration::ContextMenu, Integration::SendTo, Integration::Sxcu];
        for (owner, left) in [(&exe, false), (&other, true)] {
            for which in all {
                set(which, true, owner, &labels, &places).unwrap();
            }
            set_start_at_sign_in(Some(&format!("\"{}\" --background", owner.display())), &startup).unwrap();
            remove_all(&exe, &places, &startup).unwrap();
            for which in all {
                assert_eq!(is_on(which, &places), left, "{which:?}");
            }
            assert_eq!(starts_at_sign_in(&startup), Some(left));
        }
        // SAFETY: removes the scratch key.
        unsafe {
            let _ = windows::Win32::System::Registry::RegDeleteTreeW(windows::Win32::System::Registry::HKEY_CURRENT_USER, &windows::core::HSTRING::from(root));
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(windows)]
    #[test]
    fn starting_with_windows_in_a_scratch_key() {
        let dir = std::env::temp_dir().join(format!("captare-startup-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let root = format!("Software\\CaptareTest{}Startup", std::process::id());
        let s = Startup { run: format!("{root}\\Run"), link: dir.join("Captare.lnk") };
        assert_eq!(starts_at_sign_in(&s), Some(false));
        set_start_at_sign_in(None, &s).unwrap();
        // The installer's shortcut counts, and goes whichever way the switch is set.
        for command in [None, Some("\"C:\\Captare Test\\captare.exe\" --background")] {
            std::fs::write(&s.link, b"").unwrap();
            assert_eq!(starts_at_sign_in(&s), Some(true));
            set_start_at_sign_in(command, &s).unwrap();
            assert!(!s.link.exists());
            assert_eq!(starts_at_sign_in(&s), Some(command.is_some()));
        }
        set_start_at_sign_in(None, &s).unwrap();
        assert_eq!(starts_at_sign_in(&s), Some(false));
        // SAFETY: removes the scratch key.
        unsafe {
            let _ = windows::Win32::System::Registry::RegDeleteTreeW(windows::Win32::System::Registry::HKEY_CURRENT_USER, &windows::core::HSTRING::from(root));
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(windows)]
    #[test]
    fn switches_on_and_off_in_a_scratch_key() {
        let dir = std::env::temp_dir().join(format!("captare-shell-test-{}", std::process::id()));
        let places = Places { classes: format!("Software\\CaptareTest{}\\Classes", std::process::id()), send_to: dir.join("SendTo") };
        let labels = Labels { upload: "Upload with Captare".into(), edit: "Edit with Captare".into(), sxcu_type: "ShareX custom uploader".into() };
        let exe = Path::new(r"C:\Captare Test\captare.exe");
        for which in [Integration::ContextMenu, Integration::SendTo, Integration::Sxcu] {
            assert!(!is_on(which, &places));
            set(which, true, exe, &labels, &places).unwrap();
            assert!(is_on(which, &places), "{which:?}");
            assert_eq!(program(which, &places).as_deref(), Some(exe), "{which:?}");
            if which == Integration::ContextMenu {
                assert!(imp::exists(&places, &format!("{FOLDER_KEY}\\command")));
            }
            set(which, false, exe, &labels, &places).unwrap();
            assert!(!is_on(which, &places), "{which:?}");
        }
        assert!(!imp::exists(&places, FOLDER_KEY));
        // The entry the installers used to write: shown as on, replaced, and removed.
        for on in [false, true] {
            imp::write(&places, &format!("{OLD_UPLOAD_KEY}\\command"), &[("", &upload_command(exe))]).unwrap();
            assert!(is_on(Integration::ContextMenu, &places));
            set(Integration::ContextMenu, on, exe, &labels, &places).unwrap();
            assert!(!imp::exists(&places, OLD_UPLOAD_KEY));
            assert_eq!(is_on(Integration::ContextMenu, &places), on);
        }
        let root = Places { classes: format!("Software\\CaptareTest{}", std::process::id()), send_to: dir.clone() };
        imp::delete(&root, "Classes").unwrap();
        // SAFETY: removes the now-empty scratch parent key.
        unsafe {
            let _ = windows::Win32::System::Registry::RegDeleteTreeW(
                windows::Win32::System::Registry::HKEY_CURRENT_USER,
                &windows::core::HSTRING::from(format!("Software\\CaptareTest{}", std::process::id())),
            );
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
