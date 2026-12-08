//! Finding the helper programs Captare runs (ffmpeg, tesseract, …).
//!
//! One search for every crate, so the recorder and the video tools never disagree about
//! whether ffmpeg is there.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

type Fetch = fn() -> Result<PathBuf, String>;
static FETCH_FFMPEG: OnceLock<Fetch> = OnceLock::new();

/// What [`ffmpeg`] does when there is none to use: get one, or say why not.
pub fn on_missing_ffmpeg(fetch: Fetch) {
    let _ = FETCH_FFMPEG.set(fetch);
}

/// ffmpeg for a recording, a preview or a video tool: Captare's own copy, which every package
/// brings along. When it is missing (a copy of the program alone, a build from source) it is
/// fetched first, if [`on_missing_ffmpeg`] is set. That may take minutes: never on the UI
/// thread. Another one (the system's, `PATH`) is used only when Captare's can't be had.
pub fn ffmpeg() -> Result<PathBuf, String> {
    // Not tried again until the next start: every use would wait for it.
    static FAILED: AtomicBool = AtomicBool::new(false);
    if let Some(p) = own_ffmpeg() {
        return Ok(p);
    }
    let error = match FETCH_FFMPEG.get() {
        Some(fetch) if !(FAILED.load(Ordering::Relaxed) && find("ffmpeg").is_some()) => match fetch() {
            Ok(p) => {
                log::debug!("ffmpeg: using the fetched {}", p.display());
                return Ok(p);
            }
            Err(e) => {
                log::warn!("ffmpeg couldn't be fetched: {e}");
                FAILED.store(true, Ordering::Relaxed);
                e
            }
        },
        _ if cfg!(windows) => "FFmpeg is missing. Reinstall Captare with its installer, which includes it.".into(),
        _ => "FFmpeg is missing. Install your system's ffmpeg package.".into(),
    };
    let other = find("ffmpeg");
    if let Some(p) = &other {
        log::warn!("ffmpeg: Captare's own copy isn't there; using {}", p.display());
    }
    other.ok_or(error)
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

/// Captare's own copy of ffmpeg. Never fetches one.
pub fn own_ffmpeg() -> Option<PathBuf> {
    let found = search("ffmpeg", own_dirs().into_iter());
    note(" (Captare's own)", "ffmpeg", found.as_deref());
    found
}

/// Where a downloaded ffmpeg goes: a folder of its own in Captare's data folder.
pub fn downloads_dir() -> PathBuf {
    crate::paths::data_dir().join("ffmpeg")
}

/// The FFmpeg version the packages bring along (scripts/fetch-ffmpeg.sh and
/// packaging/windows/fetch-ffmpeg.ps1 get it).
pub const BUNDLED_FFMPEG: &str = "9.1";

/// The file in [`downloads_dir`] that says which version is there.
pub const FFMPEG_VERSION_FILE: &str = "FFmpeg-VERSION.txt";

fn downloaded_version() -> Option<String> {
    version_note(&downloads_dir())
}

fn version_note(dir: &Path) -> Option<String> {
    let v = std::fs::read_to_string(dir.join(FFMPEG_VERSION_FILE)).ok()?;
    Some(v.trim().to_string()).filter(|v| !v.is_empty())
}

/// The downloaded ffmpeg, when it isn't used any more: the package has one that is as new.
pub fn unused_download() -> Option<PathBuf> {
    unused_in(&package_dir(&current_exe().ok()?)?, &downloads_dir())
}

fn unused_in(package: &Path, downloads: &Path) -> Option<PathBuf> {
    let ffmpeg_in = |d: &Path| search("ffmpeg", std::iter::once(d.to_path_buf()));
    let newer = version_note(downloads).is_some_and(|v| crate::version::is_newer(&v, BUNDLED_FFMPEG));
    if newer || package == downloads || ffmpeg_in(package).is_none() {
        return None;
    }
    ffmpeg_in(downloads)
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

/// The version of Captare's own copy ([`own_ffmpeg`]).
pub fn own_ffmpeg_version() -> Option<String> {
    let used = own_ffmpeg()?;
    let dir = used.parent()?;
    if dir == downloads_dir() {
        // Without the file: a copy whose installation was cut short.
        return Some(downloaded_version().unwrap_or_else(|| "0".into()));
    }
    own_dirs().iter().any(|d| d == dir).then(|| BUNDLED_FFMPEG.to_string())
}

/// Locate the program `name` (a bare name, without `.exe`), in this order:
///
/// 1. Captare's own folders: where its packages put the programs they bring along, then
///    [`downloads_dir`] (the other way round once that has a newer ffmpeg).
/// 2. ffmpeg only: the system's program folders ([`system_ffmpeg_dirs`]).
/// 3. `PATH`. Relative entries (`""`, `.`) are ignored, so a program in the current
///    directory is never picked up.
/// 4. Windows: the `PATH` saved in the registry. A running app keeps the `PATH` it was
///    started with, which lacks whatever was installed since (or everything, when its
///    starter passed on a shortened one).
/// 5. The usual install folders ([`install_dirs`]).
pub fn find(name: &str) -> Option<PathBuf> {
    if name.is_empty() || name.contains(['/', '\\', '\0']) {
        return None;
    }
    let system = if name == "ffmpeg" { system_ffmpeg_dirs() } else { vec![] };
    let found = search(name, own_dirs().into_iter().chain(system).chain(dirs()));
    note("", name, found.as_deref());
    found
}

/// Where ffmpeg is when it was installed for the whole system. Only folders that need an
/// administrator to write to: no `C:\ffmpeg\bin`, since any local user may create folders
/// in `C:\`, and a program planted there would run as whoever starts Captare.
fn system_ffmpeg_dirs() -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        let var = |v: &str| std::env::var_os(v).filter(|v| !v.is_empty()).map(PathBuf::from);
        let mut dirs = Vec::new();
        // `ProgramW6432` is the 64-bit folder whatever started Captare.
        for pf in ["ProgramW6432", "ProgramFiles", "ProgramFiles(x86)"].into_iter().filter_map(var) {
            dirs.extend([pf.join("ffmpeg").join("bin"), pf.join("ffmpeg"), pf.join("WinGet").join("Links")]);
        }
        // The program itself, not Chocolatey's stand-in for it.
        dirs.extend(var("ProgramData").map(|d| d.join(r"chocolatey\lib\ffmpeg\tools\ffmpeg\bin")));
        if let Some(root) = var("SystemRoot") {
            dirs.extend([root.join("System32"), root]);
        }
        dirs
    }
    #[cfg(target_os = "macos")]
    {
        ["/opt/homebrew/bin", "/usr/local/bin", "/opt/local/bin"].map(PathBuf::from).to_vec()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        // The last one is NixOS's.
        ["/usr/local/bin", "/usr/bin", "/bin", "/run/current-system/sw/bin"].map(PathBuf::from).to_vec()
    }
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

/// Where Captare's own programs are: [`package_dir`] and [`downloads_dir`].
fn own_dirs() -> Vec<PathBuf> {
    let installed = std::env::current_exe().ok().and_then(|e| package_dir(&e));
    let mut dirs: Vec<PathBuf> = installed.into_iter().chain([downloads_dir()]).collect();
    if downloaded_version().is_some_and(|v| crate::version::is_newer(&v, BUNDLED_FFMPEG)) {
        dirs.reverse();
    }
    dirs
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
                // ShareX brings its own ffmpeg.
                v.push(pf.join("ShareX"));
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
    if !m.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        m.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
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
    fn ffmpeg_is_captares_own_then_the_systems() {
        let (system, own) = (system_ffmpeg_dirs(), own_dirs());
        assert!(system.iter().chain(&own).all(|d| d.is_absolute()), "{system:?} {own:?}");
        let expected = if cfg!(windows) { PathBuf::from(std::env::var_os("ProgramFiles").unwrap()).join("ffmpeg").join("bin") } else { "/usr/local/bin".into() };
        assert!(system.contains(&expected), "{system:?}");
        assert!(own.contains(&downloads_dir()));
        // Whatever is installed here: the full search finds Captare's own first.
        if let Some(p) = own_ffmpeg() {
            assert_eq!(find("ffmpeg"), Some(p));
        }
    }

    #[test]
    fn packages_bring_ffmpeg_to_a_folder_of_captares() {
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

    #[test]
    fn a_download_goes_once_the_package_is_as_new() {
        let t = tempfile::tempdir().unwrap();
        let (package, downloads) = (t.path().join("package"), t.path().join("downloads"));
        let file = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };
        let put = |d: &Path| {
            std::fs::create_dir_all(d).unwrap();
            std::fs::write(d.join(file), b"x").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(d.join(file), std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        };
        let note = |v: &str| std::fs::write(downloads.join(FFMPEG_VERSION_FILE), v).unwrap();
        let found = || unused_in(&package, &downloads).map(|p| p.parent().unwrap().to_path_buf());
        put(&downloads);
        note(BUNDLED_FFMPEG);
        assert_eq!(found(), None, "the package has none");
        put(&package);
        assert_eq!(found(), Some(downloads.clone()));
        note("999.1");
        assert_eq!(found(), None, "the download is newer");
        std::fs::remove_dir_all(&downloads).unwrap();
        assert_eq!(found(), None);
    }

    /// The recorder's failure on a PC that had ffmpeg: the app's `PATH` lacked its folder.
    #[cfg(windows)]
    #[test]
    fn the_saved_path_is_read_and_expanded() {
        let dirs = saved_path();
        let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
        let same = |d: &PathBuf| d.to_string_lossy().trim_end_matches('\\').eq_ignore_ascii_case(&system.to_string_lossy());
        assert!(dirs.iter().any(same), "{dirs:?}");
    }
}
