//! Finding the helper programs Captare runs (its media helper, tesseract, …).
//!
//! One search for every crate, so the recorder and the video tools never disagree about
//! whether a program is there.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Captare's media helper, `captare-media`, which records, converts and decodes video in
/// place of ffmpeg. Only Captare's own copy is used, never one found on `PATH`: beside the
/// program (where every package puts it), in a development build its target folder (tests
/// run from `deps/`, or `build/<package>/<hash>/out/` since cargo 1.100), or what
/// `CAPTARE_MEDIA` names (tests).
pub fn media() -> Result<PathBuf, String> {
    let found = media_candidates().into_iter().find(|p| is_executable(p));
    note(" (Captare's own)", "captare-media", found.as_deref());
    found.ok_or_else(|| {
        // No package has it there yet, so installing again wouldn't help.
        if cfg!(target_os = "macos") { "Recording and video tools aren't available on macOS yet." } else { "Captare's media helper (captare-media) is missing. Reinstall Captare." }.into()
    })
}

fn media_candidates() -> Vec<PathBuf> {
    let name = if cfg!(windows) { "captare-media.exe" } else { "captare-media" };
    let mut v = Vec::new();
    if let Some(p) = std::env::var_os("CAPTARE_MEDIA").map(PathBuf::from).filter(|p| p.is_absolute()) {
        v.push(p);
    }
    if let Ok(exe) = current_exe() {
        if let Some(d) = package_dir(&exe) {
            v.push(d.join(name));
        }
        if let Some(d) = exe.parent() {
            v.push(d.join(name));
            if d.file_name().is_some_and(|n| n == "deps") {
                v.extend(d.parent().map(|p| p.join(name)));
            }
            // cargo 1.100 and later: library tests run from build/<package>/<hash>/out/
            if let Some(build) = d.ancestors().nth(3).filter(|b| d.file_name().is_some_and(|n| n == "out") && b.file_name().is_some_and(|n| n == "build")) {
                v.extend(build.parent().map(|p| p.join(name)));
            }
        }
    }
    v
}

/// Log where a program was found, only when that changed: some are looked up all the time.
fn note(what: &'static str, name: &str, found: Option<&Path>) {
    static LAST: Mutex<BTreeMap<(&'static str, String), Option<PathBuf>>> = Mutex::new(BTreeMap::new());
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let key = (what, name.to_string());
    if last.get(&key).is_some_and(|l| l.as_deref() == found) {
        return;
    }
    match found {
        Some(p) => log::debug!("{name}{what}: {}", p.display()),
        None => log::debug!("{name}{what}: not found"),
    }
    last.insert(key, found.map(Path::to_path_buf));
}

/// This program's file, also after an update has replaced it: Linux then adds "(deleted)"
/// to its name.
pub fn current_exe() -> std::io::Result<PathBuf> {
    std::env::current_exe().map(without_deleted)
}

fn without_deleted(exe: PathBuf) -> PathBuf {
    match exe.to_str().and_then(|e| e.strip_suffix(" (deleted)")) {
        Some(e) if !exe.exists() => e.into(),
        _ => exe,
    }
}

/// The AppImage this program runs from. `APPIMAGE` alone doesn't tell: every program started
/// from another AppImage (an editor's terminal) has that one's.
pub fn appimage() -> Option<PathBuf> {
    let var = |v: &str| std::env::var_os(v).map(PathBuf::from);
    appimage_of(&current_exe().ok()?, var("APPIMAGE")?, &var("APPDIR")?)
}

fn appimage_of(exe: &Path, image: PathBuf, mounted: &Path) -> Option<PathBuf> {
    let inside = |d: &Path| d.is_absolute() && d.parent().is_some() && exe.starts_with(d);
    (image.is_file() && (inside(mounted) || mounted.canonicalize().is_ok_and(|d| inside(&d)))).then_some(image)
}

/// Locate the program `name` (a bare name, without `.exe`), in this order:
///
/// 1. Captare's own folder: where its packages put the programs they bring along.
/// 2. `PATH`. Relative entries (`""`, `.`) are ignored, so a program in the current
///    directory is never picked up.
/// 3. Windows: the `PATH` saved in the registry. A running app keeps the `PATH` it was
///    started with, which lacks whatever was installed since (or everything, when its
///    starter passed on a shortened one).
/// 4. The usual install folders ([`install_dirs`]).
pub fn find(name: &str) -> Option<PathBuf> {
    if name.is_empty() || name.contains(['/', '\\', '\0']) {
        return None;
    }
    let found = search(name, own_dirs().into_iter().chain(dirs()));
    note("", name, found.as_deref());
    found
}

fn search(name: &str, dirs: impl Iterator<Item = PathBuf>) -> Option<PathBuf> {
    dirs.filter(|d| d.is_absolute()).flat_map(|d| candidates(&d.join(name))).find(|p| is_executable(p))
}

fn dirs() -> impl Iterator<Item = PathBuf> {
    let default = if cfg!(windows) { "" } else { "/usr/local/bin:/usr/bin:/bin" };
    let path = std::env::var_os("PATH").unwrap_or_else(|| default.into());
    let path: Vec<PathBuf> = std::env::split_paths(&path).collect();
    path.into_iter().chain(std::iter::once_with(saved_path).flatten()).chain(std::iter::once_with(install_dirs).flatten())
}

/// Where the packages put the programs they bring along, for the Captare in `exe`: beside it
/// on Windows, in `lib/captare` next to its `bin` folder elsewhere (`/usr/lib/captare`, and the
/// same inside an AppImage or Flatpak), where they don't get in the way of the system's.
fn package_dir(exe: &Path) -> Option<PathBuf> {
    let dir = exe.parent()?;
    if cfg!(windows) {
        return Some(dir.to_path_buf());
    }
    (dir.file_name()? == "bin").then(|| dir.with_file_name("lib").join("captare"))
}

/// Where Captare's own programs are: [`package_dir`].
fn own_dirs() -> Vec<PathBuf> {
    std::env::current_exe().ok().and_then(|e| package_dir(&e)).into_iter().collect()
}

/// Install folders searched after `PATH`, for programs whose installers don't add
/// themselves to it.
fn install_dirs() -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        let mut v = Vec::new();
        for var in ["ProgramFiles", "ProgramFiles(x86)"] {
            if let Some(pf) = std::env::var_os(var) {
                let pf = PathBuf::from(pf);
                v.push(pf.join("Tesseract-OCR"));
            }
        }
        v.push(PathBuf::from(r"C:\Program Files\Tesseract-OCR"));
        v
    }
    #[cfg(target_os = "macos")]
    {
        vec![PathBuf::from("/opt/homebrew/bin"), PathBuf::from("/usr/local/bin"), PathBuf::from("/opt/local/bin")]
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        vec![PathBuf::from("/usr/local/bin"), PathBuf::from("/usr/bin")]
    }
}

/// The `PATH` new programs get: the system's, then the user's.
#[cfg(windows)]
fn saved_path() -> Vec<PathBuf> {
    use windows::Win32::System::Registry::{HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegGetValueW};
    use windows::core::{PCWSTR, w};

    fn read(root: HKEY, key: PCWSTR) -> Option<String> {
        // Without RRF_NOEXPAND, Windows fills in `%SystemRoot%` and the like.
        let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ;
        let mut buf = vec![0u16; 32 * 1024];
        let mut size = (buf.len() * 2) as u32;
        // SAFETY: `size` is the buffer's size in bytes; Windows writes at most that much.
        let r = unsafe { RegGetValueW(root, key, w!("Path"), flags, None, Some(buf.as_mut_ptr().cast()), Some(&mut size)) };
        r.is_ok().then(|| String::from_utf16_lossy(&buf[..(size as usize / 2).min(buf.len())]).trim_end_matches('\0').to_string())
    }

    [(HKEY_LOCAL_MACHINE, w!(r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment")), (HKEY_CURRENT_USER, w!("Environment"))]
        .into_iter()
        .filter_map(|(root, key)| read(root, key))
        .flat_map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .collect()
}

#[cfg(not(windows))]
fn saved_path() -> Vec<PathBuf> {
    Vec::new()
}

/// Whether `p` is a file that can be run.
pub fn is_executable(p: &Path) -> bool {
    let Ok(m) = std::fs::metadata(p) else { return false };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        m.is_file() && m.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        m.is_file()
    }
}

/// Candidate file names for `base` (on Windows, every `PATHEXT` extension).
pub fn candidates(base: &Path) -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        if base.extension().is_some() {
            return vec![base.to_path_buf()];
        }
        let exts = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
        exts.split(';')
            .filter(|e| !e.is_empty())
            .map(|e| {
                let mut s = base.as_os_str().to_owned();
                s.push(e);
                PathBuf::from(s)
            })
            .collect()
    }
    #[cfg(not(windows))]
    {
        vec![base.to_path_buf()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_folder_wins_and_relative_ones_are_skipped() {
        let t = tempfile::tempdir().unwrap();
        let (a, b) = (t.path().join("a"), t.path().join("b"));
        let file = if cfg!(windows) { "captare-tool.exe" } else { "captare-tool" };
        for d in [&a, &b] {
            std::fs::create_dir(d).unwrap();
            std::fs::write(d.join(file), b"x").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(d.join(file), std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        let found = |v: Vec<PathBuf>| search("captare-tool", v.into_iter()).map(|p| p.parent().unwrap().to_path_buf());
        assert_eq!(found(vec![t.path().join("none"), b.clone(), a.clone()]), Some(b));
        assert_eq!(found(vec![PathBuf::from("."), PathBuf::new()]), None);
        assert_eq!(find(""), None);
        assert_eq!(find("../captare-tool"), None);
    }

    #[test]
    fn packages_bring_their_programs_to_a_folder_of_captares() {
        if cfg!(windows) {
            assert_eq!(package_dir(Path::new(r"C:\Apps\Captare\captare.exe")), Some(r"C:\Apps\Captare".into()));
        } else {
            assert_eq!(package_dir(Path::new("/usr/bin/captare")), Some("/usr/lib/captare".into()));
            assert_eq!(package_dir(Path::new("/app/bin/captare")), Some("/app/lib/captare".into()));
            // Not installed: a build in its target folder.
            assert_eq!(package_dir(Path::new("/src/target/release/captare")), None);
        }
    }

    #[test]
    fn the_media_helper_is_captares_own() {
        // Never one from `PATH`: only beside the program (or its target folder, for tests).
        for p in media_candidates() {
            assert!(p.is_absolute());
            assert!(p.file_name().unwrap().to_string_lossy().starts_with("captare-media"), "{}", p.display());
        }
    }

    #[test]
    fn a_replaced_program_keeps_its_name() {
        assert_eq!(without_deleted("/usr/bin/captare (deleted)".into()), PathBuf::from("/usr/bin/captare"));
        assert_eq!(without_deleted("/usr/bin/captare".into()), PathBuf::from("/usr/bin/captare"));
    }

    #[test]
    fn another_programs_appimage_is_not_captares() {
        let t = tempfile::tempdir().unwrap();
        let (image, mounted) = (t.path().join("Some.AppImage"), t.path().join("mount"));
        std::fs::write(&image, b"x").unwrap();
        let of = |exe: &Path, mounted: &Path| appimage_of(exe, image.clone(), mounted);
        assert_eq!(of(&mounted.join("usr/bin/captare"), &mounted), Some(image.clone()));
        assert_eq!(of(&t.path().join("usr/bin/captare"), &mounted), None);
        assert_eq!(of(&t.path().join("usr/bin/captare"), Path::new("")), None);
        assert_eq!(appimage_of(&mounted.join("captare"), t.path().join("gone"), &mounted), None);
    }

    /// A helper program's failure on a PC that had it: the app's `PATH` lacked its folder.
    #[cfg(windows)]
    #[test]
    fn the_saved_path_is_read_and_expanded() {
        let dirs = saved_path();
        let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
        let same = |d: &PathBuf| d.to_string_lossy().trim_end_matches('\\').eq_ignore_ascii_case(&system.to_string_lossy());
        assert!(dirs.iter().any(same), "{dirs:?}");
    }
}
