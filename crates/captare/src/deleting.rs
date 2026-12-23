//! Deleting the user's files: to the Recycle Bin (the desktop's trash on Linux) unless
//! Settings says for good.

use std::path::{Path, PathBuf};

use anyhow::anyhow;
use captare_core::paths;

use crate::i18n::tr;

/// Delete `path`. `Ok(false)`: it was gone already. On an error the file is still there:
/// one the Recycle Bin can't take is never deleted for good instead.
pub fn delete(path: &Path, to_trash: bool) -> anyhow::Result<bool> {
    let failed = |e: anyhow::Error| anyhow!("{}: {e:#}", path.display());
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(failed(e.into())),
        Ok(_) => {}
    }
    // Captare's own working copies are not the user's files.
    if !to_trash || path.starts_with(paths::runtime_dir()) {
        return match std::fs::remove_file(path) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(failed(e.into())),
        };
    }
    match captare_capture::trash::trash(path) {
        Ok(()) => Ok(true),
        Err(e) if e.downcast_ref::<captare_capture::trash::NotKept>().is_some() => {
            log::warn!("not deleted: {e:#}");
            Err(anyhow!("{}: {}", path.display(), not_kept()))
        }
        Err(e) => Err(failed(e)),
    }
}

/// [`delete`] each of `files`; what went wrong, a line for each.
pub fn delete_all(files: &[PathBuf], to_trash: bool) -> Vec<String> {
    files.iter().filter_map(|p| delete(p, to_trash).err()).map(|e| format!("{e:#}")).collect()
}

fn not_kept() -> &'static str {
    if cfg!(windows) {
        tr("The Recycle Bin can't take it (a network drive or a very large file), so it was not deleted. To delete such files for good, turn off Move Deleted Files to the Recycle Bin in Settings.")
    } else {
        tr("The trash can't take it, so it was not deleted. To delete such files for good, turn off Move Deleted Files to the Trash in Settings.")
    }
}

/// What the question before deleting says happens to the files.
pub fn consequence(to_trash: bool) -> &'static str {
    match (to_trash, cfg!(windows)) {
        (false, _) => tr("This cannot be undone."),
        (true, true) => tr("You can restore it from the Recycle Bin."),
        (true, false) => tr("You can restore it from the trash."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_that_is_gone_is_no_error() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("shot.png");
        for to_trash in [true, false] {
            assert!(!delete(&file, to_trash).unwrap());
        }
        std::fs::write(&file, "x").unwrap();
        assert!(delete(&file, false).unwrap() && !file.exists());
        // Something that can't be deleted like a file is said, and stays.
        assert_eq!(delete_all(&[dir.path().to_path_buf(), file], false).len(), 1);
        assert!(dir.path().exists());
    }
}
