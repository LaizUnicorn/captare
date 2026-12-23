//! Deleting files so that they can be brought back: the Recycle Bin on Windows, the
//! desktop's trash elsewhere. A file that can't be kept there is left where it is, never
//! deleted for good.

use std::path::Path;

use anyhow::Result;

/// The place deleted files go to keeps none from there (a network drive, a file too big for
/// the Recycle Bin): the file was not touched.
#[derive(Debug, thiserror::Error)]
#[error("{0} can't be kept in the trash: {1}")]
pub struct NotKept(pub String, pub String);

/// Move `path` to the Recycle Bin or trash. On an error it is still where it was.
pub fn trash(path: &Path) -> Result<()> {
    imp::trash(path)?;
    // Whatever the system said, only a file that is gone was moved.
    anyhow::ensure!(std::fs::symlink_metadata(path).is_err(), "{} is still there", path.display());
    log::info!("{} moved to the trash", path.display());
    Ok(())
}

#[cfg(windows)]
mod imp {
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use anyhow::{Context as _, Result};
    use windows::Win32::Foundation::E_ABORT;
    use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize};
    use windows::Win32::UI::Shell::{
        FOF_ALLOWUNDO, FOF_NO_CONNECTED_ELEMENTS, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOFX_EARLYFAILURE, FOFX_RECYCLEONDELETE, FileOperation, IFileOperation, IFileOperationProgressSink,
        IFileOperationProgressSink_Impl, IShellItem, SHCreateItemFromParsingName, TSF_DELETE_RECYCLE_IF_POSSIBLE,
    };
    use windows::core::{HRESULT, PCWSTR, Ref, implement};

    pub fn trash(path: &Path) -> Result<()> {
        // The shell takes neither the \\?\ form nor forward slashes.
        let full = std::path::absolute(path)?;
        let text = full.to_str().with_context(|| format!("{} has a name Windows can't pass on", full.display()))?;
        let text = match text.strip_prefix(r"\\?\UNC\") {
            Some(share) => format!(r"\\{share}"),
            None => text.strip_prefix(r"\\?\").unwrap_or(text).to_string(),
        };
        // A thread of its own: the shell wants a single-threaded apartment and runs its
        // messages while it works, which must not reach into Captare's windows.
        std::thread::scope(|s| s.spawn(|| on_this_thread(&text)).join().map_err(|_| anyhow::anyhow!("moving {text} to the Recycle Bin crashed"))?)
    }

    fn on_this_thread(path: &str) -> Result<()> {
        // SAFETY: COM is started and ended on this thread, around everything that uses it.
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()? };
        let r = recycle(path);
        // SAFETY: balances the CoInitializeEx above.
        unsafe { CoUninitialize() };
        r
    }

    fn recycle(path: &str) -> Result<()> {
        let refused = Arc::new(AtomicBool::new(false));
        let sink: IFileOperationProgressSink = Sink { refused: refused.clone() }.into();
        let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
        // SAFETY: COM runs on this thread; the string is NUL-terminated and outlives the calls.
        let done = unsafe {
            let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
            op.SetOperationFlags(FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT | FOF_NO_CONNECTED_ELEMENTS | FOFX_RECYCLEONDELETE | FOFX_EARLYFAILURE)?;
            let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None)?;
            op.DeleteItem(&item, &sink)?;
            op.PerformOperations().and_then(|()| op.GetAnyOperationsAborted())
        };
        if refused.load(Ordering::SeqCst) {
            return Err(super::NotKept(path.into(), "its drive has no Recycle Bin, or the file is too big for it".into()).into());
        }
        anyhow::ensure!(!done.with_context(|| format!("moving {path} to the Recycle Bin"))?.as_bool(), "moving {path} to the Recycle Bin was stopped");
        Ok(())
    }

    /// Watches the deletion: Windows deletes for good, without a word, what the Recycle Bin
    /// can't take. It says so just before, and stops when told to.
    #[implement(IFileOperationProgressSink)]
    struct Sink {
        refused: Arc<AtomicBool>,
    }

    type Item<'a> = Ref<'a, IShellItem>;
    type Outcome = windows::core::Result<()>;

    impl IFileOperationProgressSink_Impl for Sink_Impl {
        fn PreDeleteItem(&self, flags: u32, _: Item) -> Outcome {
            if flags & TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32 == 0 {
                self.refused.store(true, Ordering::SeqCst);
                return Err(E_ABORT.into());
            }
            Ok(())
        }
        fn StartOperations(&self) -> Outcome {
            Ok(())
        }
        fn FinishOperations(&self, _: HRESULT) -> Outcome {
            Ok(())
        }
        fn PreRenameItem(&self, _: u32, _: Item, _: &PCWSTR) -> Outcome {
            Ok(())
        }
        fn PostRenameItem(&self, _: u32, _: Item, _: &PCWSTR, _: HRESULT, _: Item) -> Outcome {
            Ok(())
        }
        fn PreMoveItem(&self, _: u32, _: Item, _: Item, _: &PCWSTR) -> Outcome {
            Ok(())
        }
        fn PostMoveItem(&self, _: u32, _: Item, _: Item, _: &PCWSTR, _: HRESULT, _: Item) -> Outcome {
            Ok(())
        }
        fn PreCopyItem(&self, _: u32, _: Item, _: Item, _: &PCWSTR) -> Outcome {
            Ok(())
        }
        fn PostCopyItem(&self, _: u32, _: Item, _: Item, _: &PCWSTR, _: HRESULT, _: Item) -> Outcome {
            Ok(())
        }
        fn PostDeleteItem(&self, _: u32, _: Item, _: HRESULT, _: Item) -> Outcome {
            Ok(())
        }
        fn PreNewItem(&self, _: u32, _: Item, _: &PCWSTR) -> Outcome {
            Ok(())
        }
        fn PostNewItem(&self, _: u32, _: Item, _: &PCWSTR, _: &PCWSTR, _: u32, _: HRESULT, _: Item) -> Outcome {
            Ok(())
        }
        fn UpdateProgress(&self, _: u32, _: u32) -> Outcome {
            Ok(())
        }
        fn ResetTimer(&self) -> Outcome {
            Ok(())
        }
        fn PauseTimer(&self) -> Outcome {
            Ok(())
        }
        fn ResumeTimer(&self) -> Outcome {
            Ok(())
        }
    }
}

/// The FreeDesktop trash specification (KDE, GNOME and the others share it).
#[cfg(target_os = "linux")]
mod imp {
    use std::io::Write as _;
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _};
    use std::path::{Path, PathBuf};

    use anyhow::{Context as _, Result};

    pub fn trash(path: &Path) -> Result<()> {
        // The file itself, also when it is a link; its folder without links.
        let full = std::path::absolute(path)?;
        let name = full.file_name().with_context(|| format!("{} has no name", full.display()))?;
        let full = full.parent().unwrap_or(Path::new("/")).canonicalize()?.join(name);
        if Path::new("/.flatpak-info").exists() {
            return through_portal(&full);
        }
        // SAFETY: only reads the user's number.
        let uid = unsafe { libc::getuid() };
        let data = data_home();
        let dev = std::fs::symlink_metadata(&full)?.dev();
        std::fs::create_dir_all(&data)?;
        if std::fs::metadata(&data)?.dev() == dev {
            return into_folder(&full, &data.join("Trash"), None);
        }
        // Another drive has a trash of its own, at its top.
        let top = full.ancestors().skip(1).take_while(|a| std::fs::metadata(a).is_ok_and(|m| m.dev() == dev)).last().unwrap_or(Path::new("/")).to_path_buf();
        let shared = top.join(".Trash");
        let sticky = std::fs::symlink_metadata(&shared).is_ok_and(|m| m.is_dir() && m.mode() & 0o1000 != 0);
        if sticky && into_folder(&full, &shared.join(uid.to_string()), Some(&top)).is_ok() {
            return Ok(());
        }
        into_folder(&full, &top.join(format!(".Trash-{uid}")), Some(&top)).map_err(|e| super::NotKept(full.display().to_string(), format!("{e:#}")).into())
    }

    /// Move `file` into the trash folder `trash`; `top`: the drive its place is told from.
    pub(super) fn into_folder(file: &Path, trash: &Path, top: Option<&Path>) -> Result<()> {
        let (files, info) = (trash.join("files"), trash.join("info"));
        for d in [&files, &info] {
            std::fs::DirBuilder::new().recursive(true).mode(0o700).create(d).with_context(|| d.display().to_string())?;
        }
        let shown = top.and_then(|t| file.strip_prefix(t).ok()).unwrap_or(file);
        let place: String = shown
            .as_os_str()
            .as_bytes()
            .iter()
            .map(|&b| if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) { char::from(b).to_string() } else { format!("%{b:02X}") })
            .collect();
        let text = format!("[Trash Info]\nPath={place}\nDeletionDate={}\n", captare_core::naming::expand("%y-%mo-%dT%h:%mi:%s", &Default::default()));
        let name = file.file_name().unwrap_or_default();
        // The note first: making it takes the name, so two files never share one.
        let (note, kept) = (0u32..10_000)
            .find_map(|n| {
                let as_name = if n == 0 { name.to_os_string() } else { numbered(name, n) };
                let mut note = as_name.clone();
                note.push(".trashinfo");
                let (note, kept) = (info.join(note), files.join(as_name));
                if std::fs::symlink_metadata(&kept).is_ok() {
                    return None;
                }
                match std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&note) {
                    Ok(mut f) => Some(f.write_all(text.as_bytes()).map(|()| (note, kept)).map_err(anyhow::Error::from)),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => None,
                    Err(e) => Some(Err(e.into())),
                }
            })
            .context("no free name in the trash")??;
        std::fs::rename(file, &kept).map_err(|e| {
            let _ = std::fs::remove_file(&note);
            anyhow::Error::from(e).context(format!("moving {} to the trash", file.display()))
        })
    }

    fn data_home() -> PathBuf {
        // A test copy has a trash of its own.
        let set = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).filter(|p| p.is_absolute() && !captare_core::paths::is_test_copy());
        set.unwrap_or_else(|| if captare_core::paths::is_test_copy() { captare_core::paths::data_dir() } else { captare_core::paths::home().join(".local/share") })
    }

    /// "shot.png" as "shot.2.png".
    fn numbered(name: &std::ffi::OsStr, n: u32) -> std::ffi::OsString {
        let p = PathBuf::from(name);
        let mut out = p.file_stem().unwrap_or(name).to_os_string();
        out.push(format!(".{n}"));
        if let Some(e) = p.extension() {
            out.push(".");
            out.push(e);
        }
        out
    }

    /// In a Flatpak the desktop does it: the trash is outside the sandbox.
    fn through_portal(file: &Path) -> Result<()> {
        // Opened for writing, which is how the portal knows the app may delete it.
        let f = std::fs::OpenOptions::new().read(true).write(true).open(file)?;
        let bus = crate::services::session_bus().context("no session bus")?;
        let reply = bus.call_method(Some("org.freedesktop.portal.Desktop"), "/org/freedesktop/portal/desktop", Some("org.freedesktop.portal.Trash"), "TrashFile", &(zbus::zvariant::Fd::from(&f),))?;
        let ok: u32 = reply.body().deserialize()?;
        if ok != 1 {
            return Err(super::NotKept(file.display().to_string(), "the desktop's trash refused it".into()).into());
        }
        Ok(())
    }
}

#[cfg(target_os = "macos")]
mod imp {
    pub fn trash(path: &std::path::Path) -> anyhow::Result<()> {
        Err(super::NotKept(path.display().to_string(), "not supported on macOS yet".into()).into())
    }
}

#[cfg(test)]
mod tests {
    /// The file comes back whole from where the note says it was, and a second one of the
    /// same name doesn't replace the first.
    #[cfg(target_os = "linux")]
    #[test]
    fn trashed_files_are_kept_with_where_they_were() {
        let dir = std::env::temp_dir().join(format!("captare-trash-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("a b")).unwrap();
        let (file, trash) = (dir.join("a b/shot.png"), dir.join("Trash"));
        for (n, text) in ["one", "two"].into_iter().enumerate() {
            std::fs::write(&file, text).unwrap();
            super::imp::into_folder(&file, &trash, Some(&dir)).unwrap();
            assert!(!file.exists());
            let name = ["shot.png", "shot.1.png"][n];
            assert_eq!(std::fs::read_to_string(trash.join("files").join(name)).unwrap(), text);
            let note = std::fs::read_to_string(trash.join("info").join(format!("{name}.trashinfo"))).unwrap();
            assert!(note.starts_with("[Trash Info]\nPath=a%20b/shot.png\nDeletionDate=20"), "{note}");
        }
        // Nothing to move: no note stays behind.
        assert!(super::imp::into_folder(&file, &trash, Some(&dir)).is_err());
        assert_eq!(std::fs::read_dir(trash.join("info")).unwrap().count(), 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A file on a drive without a Recycle Bin (here: this PC's own share) stays.
    #[cfg(windows)]
    #[test]
    fn a_file_the_recycle_bin_cannot_take_stays() {
        let dir = std::env::temp_dir().join(format!("captare-trash-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("shot.png");
        std::fs::write(&file, "x").unwrap();
        // The same file through the network: Windows has no Recycle Bin there.
        let text = std::path::absolute(&file).unwrap().display().to_string();
        let share = std::path::PathBuf::from(format!(r"\\localhost\{}$\{}", &text[..1], &text[3..]));
        if share.exists() {
            let e = super::trash(&share).unwrap_err();
            assert!(e.downcast_ref::<super::NotKept>().is_some(), "{e:#}");
            assert_eq!(std::fs::read_to_string(&file).unwrap(), "x");
        }
        assert!(super::trash(&dir.join("none.png")).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Leaves its small file in the Recycle Bin, so it only runs when asked to.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn a_file_goes_to_the_recycle_bin() {
        let file = std::env::temp_dir().join("captare-recycle-test.txt");
        std::fs::write(&file, "test").unwrap();
        super::trash(&file).unwrap();
        assert!(!file.exists());
    }
}
