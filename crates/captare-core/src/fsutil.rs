//! Filesystem helpers that are careful about permissions, atomicity and path safety.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

/// Apply Unix permission bits and `O_NOFOLLOW` where supported. On Windows files inherit
/// the ACL of the user's profile directory, which is already private to the user.
fn secure_open(opts: &mut OpenOptions, mode: u32) -> &mut OpenOptions {
    #[cfg(unix)]
    {
        opts.mode(mode).custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    #[cfg(not(unix))]
    let _ = mode;
    opts
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> Result<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).map_err(|e| Error::io(path, e))
}

use crate::{Error, Result};

/// Create a directory (and parents). `mode` is applied at creation time to every newly
/// created directory and is still narrowed by the umask (a strict umask such as 077 is
/// never widened by a later chmod). Existing directories are left untouched.
pub fn ensure_dir(path: &Path, mode: u32) -> Result<()> {
    if path.is_dir() {
        return Ok(());
    }
    let mut b = fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(mode);
    }
    #[cfg(not(unix))]
    let _ = mode;
    b.create(path).map_err(|e| Error::io(path, e))
}

/// Ensure a private (0700) directory exists and is owned by us. Used for runtime and
/// config directories that may hold secrets.
pub fn ensure_private_dir(path: &Path) -> Result<()> {
    ensure_dir(path, 0o700)?;
    let mut meta = fs::symlink_metadata(path).map_err(|e| Error::io(path, e))?;
    // A link the user made (dotfiles kept elsewhere, e.g. with stow) is followed; the
    // checks below then apply to the folder it points to.
    let real = if meta.file_type().is_symlink() {
        let real = own_link_target(path, &meta)?;
        meta = fs::metadata(&real).map_err(|e| Error::io(&real, e))?;
        if !meta.is_dir() {
            return Err(Error::UnsafePath(format!("{} is not a folder", real.display())));
        }
        real
    } else {
        path.to_path_buf()
    };
    #[cfg(unix)]
    {
        let path = real.as_path();
        // SAFETY: getuid has no preconditions.
        let uid = unsafe { libc::getuid() };
        use std::os::unix::fs::MetadataExt;
        if meta.uid() != uid {
            return Err(Error::UnsafePath(format!("{} is not owned by the current user", path.display())));
        }
        if meta.permissions().mode() & 0o077 != 0 {
            set_mode(path, 0o700)?;
        }
    }
    #[cfg(not(unix))]
    let _ = (real, meta);
    Ok(())
}

/// Where a symlink at `path` (its `meta`) leads, when this user made it. A link someone
/// else planted (in a shared folder) is refused.
fn own_link_target(path: &Path, meta: &fs::Metadata) -> Result<PathBuf> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: getuid has no preconditions.
        if meta.uid() != unsafe { libc::getuid() } {
            return Err(Error::UnsafePath(format!("{} is a symlink of another user", path.display())));
        }
    }
    #[cfg(not(unix))]
    let _ = meta;
    fs::canonicalize(path).map_err(|e| Error::io(path, e))
}

/// Atomically write `data` to `path` via a temporary file in the same directory and a
/// rename. `mode` is applied to the new file before any data is written, so secrets are
/// never readable by other users even briefly. A symlink the user made at `path` stays: the
/// file it points to is replaced (a rename would put a plain file in the link's place).
pub fn atomic_write(path: &Path, data: &[u8], mode: u32) -> Result<()> {
    let target = fs::symlink_metadata(path)
        .ok()
        .filter(|m| m.file_type().is_symlink())
        .and_then(|m| own_link_target(path, &m).ok())
        .filter(|t| t.is_file());
    let path = target.as_deref().unwrap_or(path);
    let dir = path.parent().ok_or_else(|| Error::UnsafePath(path.display().to_string()))?;
    let name = path
        .file_name()
        .ok_or_else(|| Error::UnsafePath(path.display().to_string()))?
        .to_string_lossy();
    let tmp = dir.join(format!(".{name}.{}.tmp", uuid::Uuid::new_v4().simple()));
    let mut f = secure_open(OpenOptions::new().write(true).create_new(true), mode)
        .open(&tmp)
        .map_err(|e| Error::io(&tmp, e))?;
    let res = (|| {
        f.write_all(data)?;
        f.sync_all()
    })();
    if let Err(e) = res {
        let _ = fs::remove_file(&tmp);
        return Err(Error::io(&tmp, e));
    }
    drop(f);
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        Error::io(path, e)
    })?;
    // Persist the rename itself so a crash cannot lose config/secrets.
    #[cfg(unix)]
    if let Ok(d) = fs::File::open(dir) {
        let _ = d.sync_all();
    }
    log::debug!("{} written ({} bytes)", path.display(), data.len());
    Ok(())
}

/// [`atomic_write`] over a file of the user's, which keeps its permissions (a private one
/// isn't readable by others afterwards); a new file gets the usual ones.
pub fn replace(path: &Path, data: &[u8]) -> Result<()> {
    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path).map_or(0o644, |m| m.permissions().mode() & 0o777)
    };
    #[cfg(not(unix))]
    let mode = 0o644;
    atomic_write(path, data, mode)
}

/// Create (truncating any stale leftover) a private 0600 scratch file such as a
/// download's `.part` sibling, refusing to follow a symlink planted at that path.
pub fn create_private_file(path: &Path) -> std::io::Result<fs::File> {
    match fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    create_new_private_file(path)
}

/// Create a new private file without removing or following anything already at `path`.
/// Callers that need a fresh temporary name use a UUID and this operation, so another
/// process cannot make us delete or truncate its file.
pub fn create_new_private_file(path: &Path) -> std::io::Result<fs::File> {
    secure_open(OpenOptions::new().write(true).create_new(true), 0o600).open(path)
}

/// Everything written to `f` onto the disk: a full disk or a network folder that drops out
/// says so here. Some network folders can't do that at all: no error.
pub fn to_disk(f: &fs::File) -> std::io::Result<()> {
    use std::io::ErrorKind::{InvalidInput, Unsupported};
    match f.sync_all() {
        // Windows: "Incorrect function", "The request is not supported".
        Err(e) if matches!(e.kind(), Unsupported | InvalidInput) || (cfg!(windows) && matches!(e.raw_os_error(), Some(1 | 50))) => {
            log::debug!("this folder can't write a file through to the disk: {e}");
            Ok(())
        }
        r => r,
    }
}

fn sync_parent(path: &Path) {
    #[cfg(unix)]
    if let Some(d) = path.parent().and_then(|d| fs::File::open(d).ok()) {
        let _ = d.sync_all();
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// Rename a finished file to its place (replacing what is there), and the renaming onto the
/// disk too.
pub fn move_into_place(from: &Path, to: &Path) -> std::io::Result<()> {
    fs::rename(from, to)?;
    sync_parent(to);
    Ok(())
}

/// Move `from` to `to` without replacing an existing directory entry. On Unix a hard link
/// is the atomic no-replace operation; on Windows `MoveFileExW` without the replace flag
/// provides the same guarantee.
#[cfg(unix)]
fn move_into_place_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    fs::hard_link(from, to)?;
    // The destination is complete already. A leftover temporary name is harmless and is
    // cleaned up by the owner's `Drop`; failing the commit after a successful link could
    // make a caller upload a second copy.
    if let Err(e) = fs::remove_file(from) {
        log::warn!("cannot remove the unfinished file {}: {e}", from.display());
    }
    sync_parent(to);
    Ok(())
}

#[cfg(windows)]
fn move_into_place_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS};
    use windows::Win32::Storage::FileSystem::{MoveFileExW, MOVE_FILE_FLAGS};

    let from_wide: Vec<u16> = from.as_os_str().encode_wide().chain(Some(0)).collect();
    let to_wide: Vec<u16> = to.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: both paths are NUL-terminated and live through the call. Flags zero means
    // that an existing destination is an error rather than something to replace.
    if let Err(e) = unsafe { MoveFileExW(PCWSTR(from_wide.as_ptr()), PCWSTR(to_wide.as_ptr()), MOVE_FILE_FLAGS(0)) } {
        let code = e.code();
        if code == ERROR_ALREADY_EXISTS.to_hresult() || code == ERROR_FILE_EXISTS.to_hresult() || fs::symlink_metadata(to).is_ok() {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("{} already exists", to.display())));
        }
        return Err(io::Error::other(e));
    }
    sync_parent(to);
    Ok(())
}

#[cfg(not(any(unix, windows)))]
fn move_into_place_no_replace(_from: &Path, _to: &Path) -> io::Result<()> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "atomic no-replace moves are unsupported on this platform"))
}

fn unique_candidate(path: &Path, i: u32) -> PathBuf {
    if i == 0 {
        return path.to_path_buf();
    }
    let stem = path.file_stem().map(|s| s.to_string_lossy()).unwrap_or_default();
    let ext = path.extension().map(|s| s.to_string_lossy());
    let mut name = format!("{stem} ({i})");
    if let Some(ext) = ext {
        name.push('.');
        name.push_str(&ext);
    }
    path.parent().unwrap_or(Path::new(".")).join(name)
}

/// Move a finished file to the first free name at or beside `path`, without ever replacing
/// a file another process may have created in the meantime.
pub fn move_into_place_unique(from: &Path, path: &Path) -> io::Result<PathBuf> {
    for i in 0..10_000u32 {
        let candidate = unique_candidate(path, i);
        match move_into_place_no_replace(from, &candidate) {
            Ok(()) => return Ok(candidate),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("could not find a free file name for {}", path.display())))
}

/// Create a new file without following symlinks and without clobbering an existing file.
/// If `path` exists, ` (1)`, ` (2)`, … is appended to the stem until a free name is found.
pub fn create_unique(path: &Path) -> Result<(PathBuf, fs::File)> {
    create_unique_except(path, |_| false)
}

/// [`create_unique`], also passing over the names that are `taken`.
pub fn create_unique_except(path: &Path, taken: impl Fn(&Path) -> bool) -> Result<(PathBuf, fs::File)> {
    for i in 0..10_000u32 {
        let candidate = unique_candidate(path, i);
        if taken(&candidate) {
            continue;
        }
        match secure_open(OpenOptions::new().write(true).create_new(true), 0o644).open(&candidate)
        {
            Ok(f) => {
                if i > 0 {
                    log::debug!("{} is taken; using {}", path.display(), candidate.display());
                }
                return Ok((candidate, f));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(Error::io(&candidate, e)),
        }
    }
    Err(Error::Other(format!("could not find a free file name for {}", path.display())))
}

/// Write bytes to a new unique file (see [`create_unique`]) and return the final path.
pub fn write_unique(path: &Path, data: &[u8]) -> Result<PathBuf> {
    if let Some(parent) = path.parent() {
        ensure_dir(parent, 0o755)?;
    }
    let (p, mut f) = create_unique(path)?;
    // To the disk before it counts as saved: a full disk or a network folder that drops
    // out says so here, not later with a cut-off file.
    if let Err(e) = f.write_all(data).and_then(|_| f.sync_all()) {
        drop(f);
        // No half-written file left behind, nor a taken name for the next try.
        let _ = fs::remove_file(&p);
        return Err(Error::io(&p, e));
    }
    log::debug!("{} written ({} bytes)", p.display(), data.len());
    Ok(p)
}

/// Unicode bidi/format controls that make a name display differently from what it is
/// (e.g. `U+202E` turning `gnp.exe` into `exe.png`).
pub fn is_bidi_control(c: char) -> bool {
    matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// Turn an arbitrary string into a safe single path component: no separators, no NULs,
/// no control characters, no leading dots, bounded length (a long name keeps its extension).
pub fn sanitize_file_name(name: &str) -> String {
    let mut out: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' | '\0' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() || is_bidi_control(c) => '_',
            c => c,
        })
        .collect();
    let trimmed = out.trim_start_matches(['.', ' ']).trim_end().to_string();
    out = if trimmed.is_empty() { "capture".to_string() } else { trimmed };
    // Keep names within common filesystem limits (255 bytes), respecting char boundaries.
    const MAX: usize = 200;
    if out.len() > MAX {
        let is_ext = |e: &str| (2..=12).contains(&e.len()) && e.bytes().skip(1).all(|b| b.is_ascii_alphanumeric());
        let ext = out.rfind('.').map(|i| out.split_off(i)).unwrap_or_default();
        let ext = if is_ext(&ext) {
            ext
        } else {
            out.push_str(&ext);
            String::new()
        };
        while out.len() > MAX - ext.len() {
            out.pop();
        }
        out.push_str(&ext);
    }
    // Windows drops a trailing dot (the file would get another name than the one kept),
    // and `CON`, `NUL`, `COM1`… (with any extension) name devices, not files.
    #[cfg(windows)]
    {
        out.truncate(out.trim_end_matches(['.', ' ']).len());
        if out.is_empty() {
            out = "capture".to_string();
        }
        let stem = out.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
        let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
            || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.as_bytes()[3].is_ascii_digit());
        if device {
            out.insert(0, '_');
        }
    }
    out
}

/// Join a user/template supplied relative path (which may contain `/` sub-directories)
/// onto `base`, rejecting absolute paths and `..` traversal.
pub fn safe_join(base: &Path, relative: &str) -> Result<PathBuf> {
    let rel = Path::new(relative);
    let mut out = base.to_path_buf();
    for comp in rel.components() {
        match comp {
            Component::Normal(part) => out.push(sanitize_file_name(&part.to_string_lossy())),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(Error::UnsafePath(relative.to_string()));
            }
        }
    }
    if out == base {
        return Err(Error::UnsafePath(relative.to_string()));
    }
    Ok(out)
}

/// Expand a leading `~/` (also `~\` on Windows, as Captare shows such paths) to the home
/// directory.
pub fn expand_home(p: &str) -> PathBuf {
    #[cfg(windows)]
    let rest = p.strip_prefix("~/").or_else(|| p.strip_prefix("~\\"));
    #[cfg(not(windows))]
    let rest = p.strip_prefix("~/");
    if let Some(rest) = rest {
        crate::paths::home().join(rest)
    } else if p == "~" {
        crate::paths::home()
    } else {
        PathBuf::from(p)
    }
}

/// Bytes this user can still write on the disk holding folder `dir`; `None` when the system
/// doesn't tell.
pub fn free_space(dir: &Path) -> Option<u64> {
    #[cfg(windows)]
    {
        use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        let mut free = 0u64;
        let dir = windows::core::HSTRING::from(dir.as_os_str());
        // SAFETY: a NUL-terminated path and an out pointer that lives for the call.
        unsafe { GetDiskFreeSpaceExW(&dir, Some(&mut free), None, None) }.inspect_err(|e| log::debug!("the free space of {dir} is unknown: {e}")).ok()?;
        Some(free)
    }
    #[cfg(unix)]
    #[allow(clippy::unnecessary_cast)] // The field types differ between systems.
    {
        use std::os::unix::ffi::OsStrExt;
        let dir = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
        // SAFETY: statvfs is plain data; a NUL-terminated path and a valid out pointer.
        unsafe {
            let mut s: libc::statvfs = std::mem::zeroed();
            (libc::statvfs(dir.as_ptr(), &mut s) == 0).then(|| (s.f_bavail as u64).saturating_mul(s.f_frsize as u64))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_strips_separators() {
        assert_eq!(sanitize_file_name("../etc/passwd"), "_etc_passwd");
        assert_eq!(sanitize_file_name("..."), "capture");
        assert_eq!(sanitize_file_name("a\0b\nc"), "a_b_c");
        assert_eq!(sanitize_file_name("shot\u{202e}gnp.exe"), "shot_gnp.exe");
    }

    #[cfg(windows)]
    #[test]
    fn windows_device_names_and_trailing_dots() {
        assert_eq!(sanitize_file_name("CON"), "_CON");
        assert_eq!(sanitize_file_name("nul.png"), "_nul.png");
        assert_eq!(sanitize_file_name("Com1 .tar.zst"), "_Com1 .tar.zst");
        assert_eq!(sanitize_file_name("LPT9"), "_LPT9");
        assert_eq!(sanitize_file_name("console.png"), "console.png");
        assert_eq!(sanitize_file_name("COM10.png"), "COM10.png");
        assert_eq!(sanitize_file_name("shot. ."), "shot");
        assert_eq!(expand_home("~\\Pictures"), crate::paths::home().join("Pictures"));
    }

    #[test]
    fn long_names_keep_their_extension() {
        let n = sanitize_file_name(&format!("{}.png", "a".repeat(236)));
        assert!(n.len() == 200 && n.ends_with("aaa.png"), "{n}");
        let n = sanitize_file_name(&format!("{}.png", "\u{5199}".repeat(80)));
        assert!(n.len() <= 200 && n.ends_with(".png"), "{n}");
        // A dot somewhere in a long title is no extension.
        assert_eq!(sanitize_file_name(&format!("a.{}", "b".repeat(240))).len(), 200);
        assert_eq!(sanitize_file_name(&format!("{}. end", "b".repeat(240))), "b".repeat(200));
        assert_eq!(sanitize_file_name(&"c".repeat(240)), "c".repeat(200));
    }

    #[cfg(unix)]
    #[test]
    fn private_file_does_not_follow_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let victim = dir.path().join("victim");
        fs::write(&victim, b"keep").unwrap();
        let part = dir.path().join(".x.part");
        std::os::unix::fs::symlink(&victim, &part).unwrap();
        let mut f = create_private_file(&part).unwrap();
        f.write_all(b"new").unwrap();
        assert_eq!(fs::read(&victim).unwrap(), b"keep");
        assert!(!fs::symlink_metadata(&part).unwrap().file_type().is_symlink());
        assert_eq!(fs::metadata(&part).unwrap().permissions().mode() & 0o777, 0o600);
    }

    #[test]
    fn safe_join_rejects_traversal() {
        let base = Path::new("/tmp/base");
        assert!(safe_join(base, "../x").is_err());
        assert!(safe_join(base, "/abs").is_err());
        assert_eq!(safe_join(base, "2026/11/shot.png").unwrap(), Path::new("/tmp/base/2026/11/shot.png"));
    }

    #[test]
    fn free_space_of_a_folder() {
        let dir = tempfile::tempdir().unwrap();
        assert!(free_space(dir.path()).unwrap() > 0);
        assert_eq!(free_space(&dir.path().join("missing")), None);
    }

    #[test]
    fn unique_names() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.png");
        let a = write_unique(&p, b"1").unwrap();
        let b = write_unique(&p, b"2").unwrap();
        assert_eq!(a, p);
        assert_eq!(b, dir.path().join("a (1).png"));
    }

    #[test]
    fn unique_move_never_replaces_an_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("a.png");
        let tmp = dir.path().join("finished.tmp");
        fs::write(&dest, b"old").unwrap();
        fs::write(&tmp, b"new").unwrap();
        let moved = move_into_place_unique(&tmp, &dest).unwrap();
        assert_eq!(moved, dir.path().join("a (1).png"));
        assert_eq!(fs::read(&dest).unwrap(), b"old");
        assert_eq!(fs::read(&moved).unwrap(), b"new");
        assert!(!tmp.exists());
    }

    #[test]
    fn concurrent_unique_moves_keep_every_file() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("a.png");
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let mut workers = Vec::new();
        for byte in *b"AB" {
            let tmp = dir.path().join(format!("{byte}.tmp"));
            fs::write(&tmp, [byte]).unwrap();
            let barrier = barrier.clone();
            let dest = dest.clone();
            workers.push(std::thread::spawn(move || {
                barrier.wait();
                move_into_place_unique(&tmp, &dest).map(|path| (path, byte))
            }));
        }
        let mut moved = Vec::new();
        for worker in workers {
            moved.push(worker.join().unwrap().unwrap());
        }
        assert_eq!(moved.len(), 2);
        assert_ne!(moved[0].0, moved[1].0, "one destination must not replace the other");
        for (path, byte) in moved {
            assert_eq!(fs::read(path).unwrap(), [byte]);
        }
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_settings_are_followed() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("dotfiles");
        fs::create_dir(&real).unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o755)).unwrap();
        let link = dir.path().join("captare");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        ensure_private_dir(&link).unwrap();
        // The link stays; the folder it points to is made private.
        assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        assert_eq!(fs::metadata(&real).unwrap().permissions().mode() & 0o777, 0o700);
        // A file link stays a link and its target gets the data.
        let file = real.join("config.real.toml");
        fs::write(&file, b"old").unwrap();
        let file_link = link.join("config.toml");
        std::os::unix::fs::symlink(&file, &file_link).unwrap();
        atomic_write(&file_link, b"new", 0o600).unwrap();
        assert!(fs::symlink_metadata(&file_link).unwrap().file_type().is_symlink());
        assert_eq!(fs::read(&file).unwrap(), b"new");
        assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        // A link to a file elsewhere that isn't a folder is refused.
        let not_dir = dir.path().join("not-a-dir");
        std::os::unix::fs::symlink(&file, &not_dir).unwrap();
        assert!(ensure_private_dir(&not_dir).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn atomic_write_mode() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("secret.toml");
        atomic_write(&p, b"k=1", 0o600).unwrap();
        assert_eq!(fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::read(&p).unwrap(), b"k=1");
        // Replaced by a save: still private.
        replace(&p, b"k=2").unwrap();
        assert_eq!(fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::read(&p).unwrap(), b"k=2");
    }
}
